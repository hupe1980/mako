//! Persistence of the Feldauftrag. Every write reads the order under a row
//! lock and commits with the event that announces it.

use anyhow::Context as _;
use metering::time::holiday::Bundesland;
use sqlx::{PgConnection, PgPool, Row as _, postgres::PgRow};
use time::{Date, OffsetDateTime};
use uuid::Uuid;

use crate::feld::ergebnis::Ergebnis;
use crate::feld::events::{Anlass, melden};
use crate::feld::model::{
    Art, Einsatzort, Feldauftrag, Feldschritt, Feldzeitraum, Fenster, Meldung, Produkt, Rolle,
    Sparte, Status, Termin,
};

/// The outbox key, and makod's idempotency key, of an order's report.
const MELDUNG_PRAEFIX: &str = "processd-feld-ergebnis-";

/// The next step of the order `a`, whose report stands on `o`.
const SCHRITT: &str = "(CASE WHEN a.status = 'angelegt' THEN 'planen' \
     WHEN a.abgeschlossen_at IS NULL \
          AND COALESCE(a.termin_bis < now(), a.spaetestens_am < heute(), FALSE) THEN 'melden' \
     WHEN a.abgeschlossen_at IS NULL THEN 'besuch' \
     WHEN a.gemeldet_at IS NULL AND o.dead_lettered_at IS NOT NULL THEN 'klaeren' END)";

/// The columns [`lesen`] reads beside [`SCHRITT`].
const SPALTEN: &str = "a.id, a.art, a.rolle, a.sparte, a.status, a.malo_id, a.melo_id, \
     a.geraetenummer, a.strasse, a.plz, a.ort, a.bundesland, a.zugang, a.fruehestens_am, \
     a.spaetestens_am, a.fenster_quelle, a.beschreibung, a.produkte, a.external_ref, \
     a.termin_von, a.termin_bis, a.process_id, a.partner_mp_id, a.auftragsreferenz, \
     a.ergebnis, a.besuch_am, a.gemeldet_at, a.storno_grund, a.ergebnis_nach_storno, \
     a.created_at, a.abgeschlossen_at, o.id IS NOT NULL AS meldung_vorhanden, \
     o.dead_lettered_at IS NOT NULL AS meldung_abgewiesen, o.last_error AS meldung_fehler";

/// The report's delivery track, off the command that carries it.
const MELDUNG_JOIN: &str = "LEFT JOIN event_outbox o ON o.kind = 'command' \
     AND o.event_id = 'processd-feld-ergebnis-' || a.id::TEXT";

/// An order to open.
#[derive(Debug, Clone)]
pub struct Neu {
    pub art: Art,
    pub rolle: Rolle,
    pub sparte: Sparte,
    pub einsatzort: Einsatzort,
    pub zeitraum: Feldzeitraum,
    pub beschreibung: Option<String>,
    pub external_ref: Option<String>,
    /// The market order behind it; `None` for one opened by hand.
    pub markt: Option<Markt>,
}

/// The market order a visit is owed on.
#[derive(Debug, Clone)]
pub struct Markt {
    pub process_id: Uuid,
    pub partner_mp_id: String,
    pub auftragsreferenz: String,
    pub produkte: Vec<String>,
}

/// Why a write was refused.
#[derive(Debug, thiserror::Error)]
pub enum Abgelehnt {
    #[error("no such order")]
    Unbekannt,
    /// The order is closed.
    #[error("the order is closed")]
    Geschlossen(Box<Feldauftrag>),
    /// The day lies outside the window.
    #[error("the day lies outside the order's window")]
    AusserhalbFenster(Box<Fenster>),
    /// The visit was made before the first day the market was promised.
    #[error("the visit lies before the order's window")]
    BesuchVorFenster(Box<Fenster>),
    /// Another order carries the `external_ref`.
    #[error("another order already carries this external_ref")]
    ReferenzVergeben,
    /// The market ordered it; only its result ends it.
    #[error("a market partner ordered this work")]
    VomMarkt,
    #[error(transparent)]
    Datenbank(#[from] anyhow::Error),
}

fn db(kontext: &'static str) -> impl FnOnce(sqlx::Error) -> Abgelehnt {
    move |e| {
        if e.as_database_error()
            .and_then(sqlx::error::DatabaseError::constraint)
            == Some("feldauftraege_external_ref")
        {
            Abgelehnt::ReferenzVergeben
        } else {
            Abgelehnt::Datenbank(anyhow::Error::new(e).context(kontext))
        }
    }
}

fn lesen(r: &PgRow) -> anyhow::Result<Feldauftrag> {
    let status: Status = r.try_get("status")?;
    let process_id: Option<Uuid> = r.try_get("process_id")?;
    let zugestellt = r
        .try_get::<Option<OffsetDateTime>, _>("gemeldet_at")?
        .is_some();
    let meldung = match process_id {
        None => Meldung::Keine,
        Some(_) if status.offen() => Meldung::Offen,
        // An order closed at makod directly carries no command of ours.
        Some(_) if zugestellt || !r.try_get::<bool, _>("meldung_vorhanden")? => Meldung::Zugestellt,
        Some(_) if r.try_get("meldung_abgewiesen")? => Meldung::Abgewiesen,
        Some(_) => Meldung::Unterwegs,
    };
    let bundesland = r
        .try_get::<Option<String>, _>("bundesland")?
        .map(|l| l.parse::<Bundesland>())
        .transpose()
        .context("read the Bundesland")?;
    let termin = match (r.try_get("termin_von")?, r.try_get("termin_bis")?) {
        (Some(von), Some(bis)) => Some(Termin { von, bis }),
        _ => None,
    };
    let fenster = Fenster::new(
        Feldzeitraum {
            fruehestens_am: r.try_get("fruehestens_am")?,
            spaetestens_am: r.try_get("spaetestens_am")?,
            quelle: r.try_get("fenster_quelle")?,
        },
        bundesland,
    );
    let schritt: Option<Feldschritt> = r.try_get("schritt")?;
    let schritt_faellig_at = match (schritt, termin) {
        (None | Some(Feldschritt::Klaeren), _) => None,
        (Some(_), Some(Termin { bis, .. })) => Some(bis),
        (Some(_), None) => fenster
            .letzter_arbeitstag
            .or(fenster.spaetestens_am)
            .map(mako_fristen::end_of_day_berlin),
    };
    Ok(Feldauftrag {
        id: r.try_get("id")?,
        art: r.try_get("art")?,
        rolle: r.try_get("rolle")?,
        sparte: r.try_get("sparte")?,
        status,
        schritt,
        schritt_faellig_at,
        fenster,
        einsatzort: Einsatzort {
            malo_id: r.try_get("malo_id")?,
            melo_id: r.try_get("melo_id")?,
            geraetenummer: r.try_get("geraetenummer")?,
            strasse: r.try_get("strasse")?,
            plz: r.try_get("plz")?,
            ort: r.try_get("ort")?,
            bundesland,
            zugang: r.try_get("zugang")?,
        },
        beschreibung: r.try_get("beschreibung")?,
        produkte: r
            .try_get::<Vec<String>, _>("produkte")?
            .into_iter()
            .map(Produkt::new)
            .collect(),
        external_ref: r.try_get("external_ref")?,
        termin,
        process_id,
        partner_mp_id: r.try_get("partner_mp_id")?,
        auftragsreferenz: r.try_get("auftragsreferenz")?,
        ergebnis: r.try_get("ergebnis")?,
        besuch_am: r.try_get("besuch_am")?,
        meldung,
        meldung_fehler: if meldung == Meldung::Abgewiesen {
            r.try_get("meldung_fehler")?
        } else {
            None
        },
        storno_grund: r.try_get("storno_grund")?,
        ergebnis_nach_storno: r.try_get("ergebnis_nach_storno")?,
        created_at: r.try_get("created_at")?,
        abgeschlossen_at: r.try_get("abgeschlossen_at")?,
    })
}

async fn stand(conn: &mut PgConnection, tenant: &str, id: Uuid) -> anyhow::Result<Feldauftrag> {
    let row = sqlx::query(mako_service::sql::dynamic(format!(
        "SELECT {SPALTEN}, {SCHRITT} AS schritt FROM feldauftraege a {MELDUNG_JOIN} WHERE a.tenant = $1 AND a.id = $2"
    )))
    .bind(tenant)
    .bind(id)
    .fetch_one(conn)
    .await
    .context("read the Feldauftrag")?;
    lesen(&row)
}

/// Open an order. A market order already open for its process is the same
/// order again: `None`.
///
/// # Errors
///
/// [`Abgelehnt::ReferenzVergeben`], or a database error.
pub async fn anlegen(
    pool: &PgPool,
    tenant: &str,
    neu: &Neu,
) -> Result<Option<Feldauftrag>, Abgelehnt> {
    let mut tx = pool.begin().await.map_err(db("open a transaction"))?;
    let status = if neu.external_ref.is_some() {
        Status::Vergeben
    } else {
        Status::Angelegt
    };
    let ort = &neu.einsatzort;
    let markt = neu.markt.as_ref();
    let id: Option<Uuid> = sqlx::query_scalar(
        r"INSERT INTO feldauftraege
              (tenant, art, rolle, sparte, status, malo_id, melo_id, geraetenummer, strasse, plz,
               ort, bundesland, zugang, fruehestens_am, spaetestens_am, fenster_quelle,
               beschreibung, external_ref, process_id, partner_mp_id, auftragsreferenz, produkte)
          VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12, $13, $14, $15, $16, $17,
                  $18, $19, $20, $21, $22)
          ON CONFLICT (tenant, process_id) DO NOTHING
          RETURNING id",
    )
    .bind(tenant)
    .bind(neu.art)
    .bind(neu.rolle)
    .bind(neu.sparte)
    .bind(status)
    .bind(&ort.malo_id)
    .bind(&ort.melo_id)
    .bind(&ort.geraetenummer)
    .bind(&ort.strasse)
    .bind(&ort.plz)
    .bind(&ort.ort)
    .bind(ort.bundesland.map(Bundesland::as_str))
    .bind(&ort.zugang)
    .bind(neu.zeitraum.fruehestens_am)
    .bind(neu.zeitraum.spaetestens_am)
    .bind(&neu.zeitraum.quelle)
    .bind(&neu.beschreibung)
    .bind(&neu.external_ref)
    .bind(markt.map(|m| m.process_id))
    .bind(markt.map(|m| &m.partner_mp_id))
    .bind(markt.map(|m| &m.auftragsreferenz))
    .bind(markt.map_or(&[][..], |m| &m.produkte))
    .fetch_optional(&mut *tx)
    .await
    .map_err(db("insert the Feldauftrag"))?;
    let Some(id) = id else { return Ok(None) };
    let auftrag = abschliessen(tx, tenant, id, Anlass::Angelegt).await?;
    Ok(Some(auftrag))
}

/// Read the order back, announce it and commit.
async fn abschliessen(
    mut tx: sqlx::Transaction<'_, sqlx::Postgres>,
    tenant: &str,
    id: Uuid,
    anlass: Anlass,
) -> Result<Feldauftrag, Abgelehnt> {
    let auftrag = stand(&mut tx, tenant, id).await?;
    melden(&mut tx, tenant, anlass, auftrag.clone()).await?;
    tx.commit().await.map_err(db("commit the Feldauftrag"))?;
    Ok(auftrag)
}

/// What a read asks for; an absent field does not narrow it.
#[derive(Debug, Default)]
pub struct Auswahl<'a> {
    pub offen: Option<bool>,
    pub schritt: Option<Feldschritt>,
    /// Only orders that wait for a person here: every step but the visit.
    pub zu_tun: bool,
    pub art: Option<Art>,
    pub external_ref: Option<&'a str>,
    /// A MaLo-ID or MeLo-ID.
    pub lokation: Option<&'a str>,
}

/// The orders of `rollen`, the first due on top and closed ones last; the flag
/// says more match than `limit`.
///
/// # Errors
///
/// Propagates database errors.
pub async fn liste(
    pool: &PgPool,
    tenant: &str,
    rollen: &[Rolle],
    auswahl: &Auswahl<'_>,
    limit: i64,
) -> anyhow::Result<(Vec<Feldauftrag>, bool)> {
    let rows = sqlx::query(mako_service::sql::dynamic(format!(
        "SELECT {SPALTEN}, {SCHRITT} AS schritt FROM feldauftraege a {MELDUNG_JOIN}
          WHERE a.tenant = $1 AND a.rolle = ANY($2)
            AND ($3::bool IS NULL OR (a.abgeschlossen_at IS NULL) = $3)
            AND ($4::text IS NULL OR a.art = $4)
            AND ($5::text IS NULL OR a.external_ref = $5)
            AND ($6::text IS NULL OR a.malo_id = $6 OR a.melo_id = $6)
            AND ($7::text IS NULL OR {SCHRITT} = $7)
            AND (NOT $8 OR {SCHRITT} IN ('planen', 'melden', 'klaeren'))
          ORDER BY {SCHRITT} IS NULL, {SCHRITT} IS DISTINCT FROM 'klaeren',
                   CASE WHEN a.abgeschlossen_at IS NULL THEN COALESCE(a.termin_bis,
                        (a.spaetestens_am + 1)::timestamp AT TIME ZONE 'Europe/Berlin') END
                        NULLS LAST,
                   a.abgeschlossen_at DESC, a.created_at, a.id
          LIMIT $9"
    )))
    .bind(tenant)
    .bind(rollen.to_vec())
    .bind(auswahl.offen)
    .bind(auswahl.art)
    .bind(auswahl.external_ref)
    .bind(auswahl.lokation)
    .bind(auswahl.schritt)
    .bind(auswahl.zu_tun)
    .bind(limit + 1)
    .fetch_all(pool)
    .await
    .context("list the Feldaufträge")?;
    let limit = usize::try_from(limit).unwrap_or(usize::MAX);
    let saturated = rows.len() > limit;
    let auftraege = rows
        .iter()
        .take(limit)
        .map(lesen)
        .collect::<anyhow::Result<_>>()?;
    Ok((auftraege, saturated))
}

/// One order of `rollen`.
///
/// # Errors
///
/// Propagates database errors.
pub async fn einer(
    pool: &PgPool,
    tenant: &str,
    rollen: &[Rolle],
    id: Uuid,
) -> anyhow::Result<Option<Feldauftrag>> {
    let row = sqlx::query(mako_service::sql::dynamic(format!(
        "SELECT {SPALTEN}, {SCHRITT} AS schritt FROM feldauftraege a {MELDUNG_JOIN}
          WHERE a.tenant = $1 AND a.id = $2 AND a.rolle = ANY($3)"
    )))
    .bind(tenant)
    .bind(id)
    .bind(rollen.to_vec())
    .fetch_optional(pool)
    .await
    .context("read the Feldauftrag")?;
    row.as_ref().map(lesen).transpose()
}

/// Lock the order and read it as it stands.
async fn sperren(
    tx: &mut PgConnection,
    tenant: &str,
    rollen: &[Rolle],
    id: Uuid,
) -> Result<Feldauftrag, Abgelehnt> {
    let da: Option<Uuid> = sqlx::query_scalar(
        "SELECT id FROM feldauftraege WHERE tenant = $1 AND id = $2 AND rolle = ANY($3) FOR UPDATE",
    )
    .bind(tenant)
    .bind(id)
    .bind(rollen.to_vec())
    .fetch_optional(&mut *tx)
    .await
    .map_err(db("lock the Feldauftrag"))?;
    if da.is_none() {
        return Err(Abgelehnt::Unbekannt);
    }
    Ok(stand(tx, tenant, id).await?)
}

/// Set the tool's reference and the appointment; what is absent is taken back.
/// A plan the order already has changes and announces nothing.
///
/// # Errors
///
/// [`Abgelehnt`].
pub async fn planen(
    pool: &PgPool,
    tenant: &str,
    rollen: &[Rolle],
    id: Uuid,
    external_ref: Option<&str>,
    termin: Option<Termin>,
) -> Result<Feldauftrag, Abgelehnt> {
    let mut tx = pool.begin().await.map_err(db("open a transaction"))?;
    let auftrag = sperren(&mut tx, tenant, rollen, id).await?;
    if !auftrag.status.offen() {
        return Err(Abgelehnt::Geschlossen(Box::new(auftrag)));
    }
    if let Some(t) = termin
        && !(auftrag.fenster.umfasst(mako_fristen::berlin_date(t.von))
            && auftrag.fenster.umfasst(mako_fristen::berlin_date(t.bis)))
    {
        return Err(Abgelehnt::AusserhalbFenster(Box::new(auftrag.fenster)));
    }
    if auftrag.external_ref.as_deref() == external_ref
        && auftrag.termin.map(|t| (t.von, t.bis)) == termin.map(|t| (t.von, t.bis))
    {
        return Ok(auftrag);
    }
    let status = match (external_ref, termin) {
        (_, Some(_)) => Status::Terminiert,
        (Some(_), None) => Status::Vergeben,
        (None, None) => Status::Angelegt,
    };
    sqlx::query(
        "UPDATE feldauftraege SET external_ref = $3, termin_von = $4, termin_bis = $5, \
         status = $6, updated_at = now() WHERE tenant = $1 AND id = $2",
    )
    .bind(tenant)
    .bind(id)
    .bind(external_ref)
    .bind(termin.map(|t| t.von))
    .bind(termin.map(|t| t.bis))
    .bind(status)
    .execute(&mut *tx)
    .await
    .map_err(db("plan the Feldauftrag"))?;
    abschliessen(tx, tenant, id, Anlass::Geaendert).await
}

/// Withdraw an order opened by hand. One a market partner ordered stays owed
/// until its result is in. Withdrawing it again changes nothing.
///
/// # Errors
///
/// [`Abgelehnt`].
pub async fn stornieren(
    pool: &PgPool,
    tenant: &str,
    rollen: &[Rolle],
    id: Uuid,
    grund: &str,
) -> Result<Feldauftrag, Abgelehnt> {
    let mut tx = pool.begin().await.map_err(db("open a transaction"))?;
    let auftrag = sperren(&mut tx, tenant, rollen, id).await?;
    match auftrag.status {
        Status::Storniert => return Ok(auftrag),
        s if !s.offen() => return Err(Abgelehnt::Geschlossen(Box::new(auftrag))),
        _ if auftrag.process_id.is_some() => return Err(Abgelehnt::VomMarkt),
        _ => {}
    }
    sqlx::query(
        "UPDATE feldauftraege SET status = 'storniert', storno_grund = $3, \
         abgeschlossen_at = now(), updated_at = now() WHERE tenant = $1 AND id = $2",
    )
    .bind(tenant)
    .bind(id)
    .bind(grund)
    .execute(&mut *tx)
    .await
    .map_err(db("withdraw the Feldauftrag"))?;
    abschliessen(tx, tenant, id, Anlass::Storniert).await
}

/// Record what came of the visit, and owe makod the report where the market
/// waits for it — in one transaction.
///
/// The same result sent again is answered with the order as it stands. One for
/// a withdrawn order is kept beside the withdrawal and announced for a person;
/// it reaches neither another order nor a process.
///
/// # Errors
///
/// [`Abgelehnt`].
pub async fn berichten(
    pool: &PgPool,
    tenant: &str,
    rollen: &[Rolle],
    id: Uuid,
    ergebnis: &Ergebnis,
) -> Result<Feldauftrag, Abgelehnt> {
    let mut tx = pool.begin().await.map_err(db("open a transaction"))?;
    let auftrag = sperren(&mut tx, tenant, rollen, id).await?;
    if [&auftrag.ergebnis, &auftrag.ergebnis_nach_storno]
        .into_iter()
        .any(|da| da.as_ref() == Some(&ergebnis.body))
    {
        return Ok(auftrag);
    }
    if auftrag.status == Status::Storniert && auftrag.ergebnis_nach_storno.is_none() {
        sqlx::query(
            "UPDATE feldauftraege SET ergebnis_nach_storno = $3, updated_at = now() \
             WHERE tenant = $1 AND id = $2",
        )
        .bind(tenant)
        .bind(id)
        .bind(&ergebnis.body)
        .execute(&mut *tx)
        .await
        .map_err(db("keep a result after withdrawal"))?;
        return abschliessen(tx, tenant, id, Anlass::ErgebnisNachStorno).await;
    }
    if !auftrag.status.offen() {
        return Err(Abgelehnt::Geschlossen(Box::new(auftrag)));
    }
    // makod takes a visit from the first day the 19005 confirmed on. A later
    // one than the last counts with its real day: only the report has a Frist
    // (WiM Strom Teil 1 Kap. 3.3.1.2 Nr. 5, S. 54; AWH Änderung der Technik
    // V1.1 Kap. 2.1.2 Nr. 6, S. 10).
    if auftrag.process_id.is_some()
        && auftrag
            .fenster
            .fruehestens_am
            .is_some_and(|erster| ergebnis.besuch_am < erster)
    {
        return Err(Abgelehnt::BesuchVorFenster(Box::new(auftrag.fenster)));
    }
    if let Some(command) = meldung(&auftrag, ergebnis)? {
        mako_service::outbox::enqueue_command(&mut tx, &command)
            .await
            .context("enqueue the report to makod")?;
    }
    let (status, anlass) = match ergebnis.grund {
        None => (Status::Erledigt, Anlass::Erledigt),
        Some(_) => (Status::Gescheitert, Anlass::Gescheitert),
    };
    sqlx::query(
        "UPDATE feldauftraege SET status = $3, ergebnis = $4, besuch_am = $5, \
         abgeschlossen_at = now(), updated_at = now() WHERE tenant = $1 AND id = $2",
    )
    .bind(tenant)
    .bind(id)
    .bind(status)
    .bind(&ergebnis.body)
    .bind(ergebnis.besuch_am)
    .execute(&mut *tx)
    .await
    .map_err(db("record the result"))?;
    abschliessen(tx, tenant, id, anlass).await
}

/// The report to the process a market order runs in.
fn meldung(
    auftrag: &Feldauftrag,
    ergebnis: &Ergebnis,
) -> anyhow::Result<Option<mako_service::outbox::Command>> {
    let (Some(_), Some(partner), Some(referenz)) = (
        auftrag.process_id,
        &auftrag.partner_mp_id,
        &auftrag.auftragsreferenz,
    ) else {
        return Ok(None);
    };
    let payload = mako_markt::commands::TechnikAusfuehrungMelden {
        absender_mp_id: partner.clone(),
        dokumentennummer: referenz.clone(),
        field_report: ergebnis.bericht.clone(),
        visit_on: ergebnis.besuch_am,
        outcome: ergebnis
            .grund
            .map_or("ERFOLGREICH", crate::feld::ergebnis::Grund::makod)
            .to_owned(),
        detail: ergebnis.bemerkung.clone(),
    };
    let name = mako_markt::commands::WIM_TECHNIK_AUSFUEHRUNG_MELDEN;
    let body = mako_markt::makod_client::ForwardCommand {
        command: name.to_owned(),
        marktrolle: Some("MSB".to_owned()),
        malo_id: None,
        // Merged into the payload, which names the Auftrag and no Lokation.
        melo_id: None,
        payload: serde_json::to_value(payload).context("encode the report")?,
    };
    Ok(Some(mako_service::outbox::Command {
        upstream: crate::MAKOD_UPSTREAM.to_owned(),
        label: name.to_owned(),
        method: mako_service::outbox::CommandMethod::Post,
        path: "/api/v1/commands".to_owned(),
        body: serde_json::to_value(body).context("encode the report command")?,
        key: format!("{MELDUNG_PRAEFIX}{}", auftrag.id),
        settled_statuses: Vec::new(),
    }))
}

/// Stamp the order whose report makod took, in the transaction that marks the
/// command delivered.
///
/// # Errors
///
/// Propagates database errors; the command is then sent again.
pub async fn meldung_zugestellt(
    conn: &mut PgConnection,
    delivered: &mako_service::outbox::Delivered,
) -> Result<(), sqlx::Error> {
    let Some(id) = delivered
        .subject
        .as_deref()
        .and_then(|k| k.strip_prefix(MELDUNG_PRAEFIX))
        .and_then(|s| s.parse::<Uuid>().ok())
    else {
        return Ok(());
    };
    sqlx::query("UPDATE feldauftraege SET gemeldet_at = now() WHERE id = $1")
        .bind(id)
        .execute(conn)
        .await
        .map(|_| ())
}

/// What [`ausgang_vom_markt`] found.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Vermerkt {
    Neu,
    /// The order already says so.
    Bekannt,
    KeinAuftrag,
}

/// Close the order of `process_id` on an outcome reported at makod directly.
///
/// # Errors
///
/// Propagates database errors.
pub async fn ausgang_vom_markt(
    pool: &PgPool,
    tenant: &str,
    process_id: Uuid,
    erledigt: bool,
    besuch_am: Option<Date>,
) -> anyhow::Result<Vermerkt> {
    let mut tx = pool.begin().await?;
    let row: Option<(Uuid, Status)> = sqlx::query_as(
        "SELECT id, status FROM feldauftraege WHERE tenant = $1 AND process_id = $2 FOR UPDATE",
    )
    .bind(tenant)
    .bind(process_id)
    .fetch_optional(&mut *tx)
    .await
    .context("look for the order of a process")?;
    let Some((id, status)) = row else {
        return Ok(Vermerkt::KeinAuftrag);
    };
    if !status.offen() {
        // makod has an outcome: also where it refused ours and a person
        // reported there.
        sqlx::query(
            "UPDATE feldauftraege SET gemeldet_at = COALESCE(gemeldet_at, now()) \
             WHERE tenant = $1 AND id = $2",
        )
        .bind(tenant)
        .bind(id)
        .execute(&mut *tx)
        .await
        .context("note that makod has the outcome")?;
        tx.commit().await?;
        return Ok(Vermerkt::Bekannt);
    }
    let (status, anlass) = if erledigt {
        (Status::Erledigt, Anlass::Erledigt)
    } else {
        (Status::Gescheitert, Anlass::Gescheitert)
    };
    sqlx::query(
        "UPDATE feldauftraege SET status = $3, besuch_am = $4, gemeldet_at = now(), \
         abgeschlossen_at = now(), updated_at = now() WHERE tenant = $1 AND id = $2",
    )
    .bind(tenant)
    .bind(id)
    .bind(status)
    .bind(besuch_am)
    .execute(&mut *tx)
    .await
    .context("close the Feldauftrag")?;
    match abschliessen(tx, tenant, id, anlass).await {
        Ok(_) => Ok(Vermerkt::Neu),
        Err(Abgelehnt::Datenbank(e)) => Err(e),
        Err(e) => Err(e.into()),
    }
}
