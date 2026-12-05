//! PostgreSQL storage: [`PgEinwilligungRepository`] — the ESA consent
//! registry (§49 Abs. 2 Nr. 9 MsbG).

use mako_markt::{
    error::MdmError,
    repository::{
        ConsentCode, ConsentDecision, ConsentPerspective, EinwilligungRecord,
        EsaFrameworkAgreement, EsaMessproduktAngebot, EsaMessproduktPreis,
    },
};
use sqlx::{PgPool, Row, postgres::PgRow};
use uuid::Uuid;

/// PostgreSQL-backed ESA consent + framework-agreement repository.
#[derive(Clone, Debug)]
pub struct PgEinwilligungRepository {
    pool: PgPool,
}

impl PgEinwilligungRepository {
    #[must_use]
    pub fn new(pool: PgPool) -> Self {
        Self { pool }
    }

    /// The ids of this tenant's consents whose validity window has closed and
    /// that are still open.
    ///
    /// Candidates only: nothing is written here, and an id that another sweep
    /// or an operator's Widerruf closes in the meantime simply comes back empty
    /// from [`Self::claim_expired`]. The closing happens one row at a time,
    /// inside the transaction that also writes the consent's
    /// `einwilligung.widerrufen` event.
    ///
    /// # Errors
    ///
    /// Returns [`MdmError::Internal`] when the query fails.
    pub async fn expired_candidates(
        &self,
        now: time::Date,
        tenant: &str,
    ) -> Result<Vec<Uuid>, MdmError> {
        // `valid_to` is the last day the consent is good for — the gate reads it
        // as `valid_to >= heute()` — so a row expires the day *after* it, and
        // `< $1` is that boundary.
        sqlx::query_scalar(
            "SELECT id FROM esa_einwilligungen \
             WHERE tenant = $2 AND revoked_at IS NULL AND valid_to IS NOT NULL \
               AND valid_to < $1 \
             ORDER BY valid_to",
        )
        .bind(now)
        .bind(tenant)
        .fetch_all(&self.pool)
        .await
        .map_err(|e| MdmError::Internal(e.to_string()))
    }

    /// Close one lapsed consent **on the caller's transaction**, returning the
    /// record when this call is the one that closed it.
    ///
    /// # Why the caller owns the transaction
    ///
    /// `revoked_at` is the only thing that makes a consent expire-able: once it
    /// is set, no later sweep can ever see the row again. So a revocation that
    /// commits without its `einwilligung.widerrufen` event ends the sweep's
    /// ability to retry and leaves the ESA receiving Typ-2 Messwerte with no
    /// lawful basis (Art. 6 Abs. 1 lit. a DSGVO), with nothing left in the
    /// system that would notice. The revocation and the event therefore commit
    /// together: the caller opens the transaction, calls this, enqueues the
    /// event on the same transaction and commits. Any failure rolls the row
    /// back to open, and the next sweep picks it up again.
    ///
    /// # Why `FOR UPDATE SKIP LOCKED`
    ///
    /// The claim is the shape the subscription fan-out uses on `event_outbox`. A row
    /// another transaction already holds — a second replica's sweep, or a
    /// customer's Widerruf arriving at the same instant — is left to that
    /// transaction rather than waited on, because the wait would now last for
    /// an event INSERT and a commit, and the whole sweep queues behind it. The
    /// skipped row is still expired on the next pass.
    ///
    /// # Errors
    ///
    /// Returns [`MdmError::Internal`] when the claim or the update fails.
    pub async fn claim_expired(
        conn: &mut sqlx::PgConnection,
        id: Uuid,
        now: time::Date,
        tenant: &str,
    ) -> Result<Option<EinwilligungRecord>, MdmError> {
        let claimed: Option<Uuid> = sqlx::query_scalar(
            "SELECT id FROM esa_einwilligungen \
             WHERE id = $1 AND tenant = $3 AND revoked_at IS NULL \
               AND valid_to IS NOT NULL AND valid_to < $2 \
             FOR UPDATE SKIP LOCKED",
        )
        .bind(id)
        .bind(now)
        .bind(tenant)
        .fetch_optional(&mut *conn)
        .await
        .map_err(|e| MdmError::Internal(e.to_string()))?;
        let Some(id) = claimed else {
            return Ok(None);
        };

        sqlx::query(
            "UPDATE esa_einwilligungen SET revoked_at = now(), updated_at = now() \
             WHERE id = $1 \
             RETURNING *",
        )
        .bind(id)
        .fetch_optional(&mut *conn)
        .await
        .map_err(|e| MdmError::Internal(e.to_string()))?
        .as_ref()
        .map(map_consent)
        .transpose()
        .map_err(|e| MdmError::Internal(e.to_string()))
    }
}

fn map_consent(row: &PgRow) -> Result<EinwilligungRecord, sqlx::Error> {
    Ok(EinwilligungRecord {
        id: row.try_get("id")?,
        tenant: row.try_get("tenant")?,
        anschlussnutzer_ref: row.try_get("anschlussnutzer_ref")?,
        esa_mp_id: row.try_get("esa_mp_id")?,
        location_ids: row.try_get("location_ids")?,
        scope: row.try_get("scope")?,
        granted_at: row.try_get("granted_at")?,
        valid_from: row.try_get("valid_from")?,
        valid_to: row.try_get("valid_to").unwrap_or(None),
        revoked_at: row.try_get("revoked_at").unwrap_or(None),
        evidence_uri: row.try_get("evidence_uri").unwrap_or(None),
        evidence_hash: row.try_get("evidence_hash").unwrap_or(None),
    })
}

impl PgEinwilligungRepository {
    /// Grant a consent, superseding any active consent for the same
    /// `(tenant, esa, Anschlussnutzer)`. Returns the new consent id.
    ///
    /// One transaction holds the grant, its `einwilligung.erteilt` event and
    /// the end of each consent it replaces: a replaced consent is ended like a
    /// Widerruf ([`crate::consent_lifecycle::end_consent`], `grund`
    /// `einwilligung_ersetzt`), with an Abbestellung for each location the new
    /// consent no longer covers.
    pub async fn grant(&self, rec: EinwilligungRecord) -> Result<Uuid, MdmError> {
        let mut tx = self
            .pool
            .begin()
            .await
            .map_err(|e| MdmError::Internal(e.to_string()))?;

        // A new grant supersedes any active consent for the same triple —
        // revoke the old one first so the partial UNIQUE index stays satisfied.
        let ersetzt = sqlx::query(
            "UPDATE esa_einwilligungen SET revoked_at = now(), updated_at = now() \
             WHERE tenant = $1 AND esa_mp_id = $2 AND anschlussnutzer_ref = $3 \
               AND revoked_at IS NULL \
             RETURNING *",
        )
        .bind(&rec.tenant)
        .bind(&rec.esa_mp_id)
        .bind(&rec.anschlussnutzer_ref)
        .fetch_all(&mut *tx)
        .await
        .map_err(|e| MdmError::Internal(e.to_string()))?
        .iter()
        .map(map_consent)
        .collect::<Result<Vec<_>, _>>()
        .map_err(|e| MdmError::Internal(e.to_string()))?;
        for old in &ersetzt {
            let nicht_mehr_gedeckt: Vec<String> = old
                .location_ids
                .iter()
                .filter(|l| !rec.location_ids.contains(l))
                .cloned()
                .collect();
            crate::consent_lifecycle::end_consent(
                &mut tx,
                &rec.tenant,
                old,
                crate::consent_lifecycle::GRUND_ERSETZT,
                &nicht_mehr_gedeckt,
            )
            .await
            .map_err(|e| MdmError::Internal(e.to_string()))?;
        }

        let id: Uuid = sqlx::query_scalar(
            "INSERT INTO esa_einwilligungen \
                 (tenant, anschlussnutzer_ref, esa_mp_id, location_ids, scope, \
                  valid_from, valid_to, evidence_uri, evidence_hash) \
             VALUES ($1,$2,$3,$4,$5,$6,$7,$8,$9) RETURNING id",
        )
        .bind(&rec.tenant)
        .bind(&rec.anschlussnutzer_ref)
        .bind(&rec.esa_mp_id)
        .bind(&rec.location_ids)
        .bind(&rec.scope)
        .bind(rec.valid_from)
        .bind(rec.valid_to)
        .bind(&rec.evidence_uri)
        .bind(&rec.evidence_hash)
        .fetch_one(&mut *tx)
        .await
        .map_err(|e| MdmError::Internal(e.to_string()))?;

        let erteilt = crate::events::typed_market_event(
            &rec.tenant,
            id.to_string(),
            &crate::events::records::ConsentGranted {
                einwilligung_id: id.to_string(),
                esa_mp_id: rec.esa_mp_id.clone(),
                anschlussnutzer_ref: rec.anschlussnutzer_ref.clone(),
                location_ids: rec.location_ids.clone(),
            },
            Default::default(),
        )
        .map_err(|error| MdmError::Internal(error.to_string()))?;
        crate::outbox::enqueue(&mut tx, &erteilt)
            .await
            .map_err(|e| MdmError::Internal(e.to_string()))?;

        tx.commit()
            .await
            .map_err(|e| MdmError::Internal(e.to_string()))?;
        Ok(id)
    }

    /// Fetch a consent by id (tenant-scoped).
    pub async fn get(
        &self,
        tenant: &str,
        id: Uuid,
    ) -> Result<Option<EinwilligungRecord>, MdmError> {
        sqlx::query("SELECT * FROM esa_einwilligungen WHERE tenant = $1 AND id = $2")
            .bind(tenant)
            .bind(id)
            .fetch_optional(&self.pool)
            .await
            .map_err(|e| MdmError::Internal(e.to_string()))?
            .as_ref()
            .map(map_consent)
            .transpose()
            .map_err(|e| MdmError::Internal(e.to_string()))
    }

    /// List active (non-revoked) consents for an ESA.
    pub async fn list_for_esa(
        &self,
        tenant: &str,
        esa_mp_id: &str,
    ) -> Result<Vec<EinwilligungRecord>, MdmError> {
        // „Active" is the same predicate the gate uses — a listing that showed
        // expired consents as active would contradict the decision the gate
        // makes on the very same rows.
        let rows = sqlx::query(
            "SELECT * FROM esa_einwilligungen \
             WHERE tenant = $1 AND esa_mp_id = $2 AND revoked_at IS NULL \
               AND valid_from <= heute() \
               AND (valid_to IS NULL OR valid_to >= heute()) \
             ORDER BY granted_at DESC",
        )
        .bind(tenant)
        .bind(esa_mp_id)
        .fetch_all(&self.pool)
        .await
        .map_err(|e| MdmError::Internal(e.to_string()))?;
        rows.iter()
            .map(map_consent)
            .collect::<Result<_, _>>()
            .map_err(|e| MdmError::Internal(e.to_string()))
    }

    /// Revoke a consent (Art. 7(3)). Returns the revoked record when it existed
    /// and was still active.
    ///
    /// `revoked_at`, the `einwilligung.widerrufen` event and one Abbestellung
    /// per covered location commit in one transaction: a `revoked_at` committed
    /// alone answers the customer's retry with 404 while nothing ever stops the
    /// deliveries.
    pub async fn revoke(
        &self,
        tenant: &str,
        id: Uuid,
    ) -> Result<Option<EinwilligungRecord>, MdmError> {
        let mut tx = self
            .pool
            .begin()
            .await
            .map_err(|e| MdmError::Internal(e.to_string()))?;
        // Flip revoked_at only when still active, so the Abbestellung is owed
        // exactly once.
        let Some(rec) = sqlx::query(
            "UPDATE esa_einwilligungen SET revoked_at = now(), updated_at = now() \
             WHERE tenant = $1 AND id = $2 AND revoked_at IS NULL \
             RETURNING *",
        )
        .bind(tenant)
        .bind(id)
        .fetch_optional(&mut *tx)
        .await
        .map_err(|e| MdmError::Internal(e.to_string()))?
        .as_ref()
        .map(map_consent)
        .transpose()
        .map_err(|e| MdmError::Internal(e.to_string()))?
        else {
            return Ok(None);
        };
        crate::consent_lifecycle::end_consent(
            &mut tx,
            tenant,
            &rec,
            crate::consent_lifecycle::GRUND_WIDERRUFEN,
            &rec.location_ids,
        )
        .await
        .map_err(|e| MdmError::Internal(e.to_string()))?;
        tx.commit()
            .await
            .map_err(|e| MdmError::Internal(e.to_string()))?;
        Ok(Some(rec))
    }

    /// Close out every consent whose **`valid_to` has passed**, returning the
    /// records so the caller can stop the deliveries they authorised.
    ///
    /// # Why expiry is not a quieter revocation
    ///
    /// A consent is the ESA's whole legal basis (§ 49 Abs. 2 Nr. 9 MsbG), and
    /// `E_0256` Prüfschritt 8 makes its lapse market-visible: the MSB refuses a
    /// *new* Bestellung with `A08` („widerrufen **oder ihre Gültigkeit ist
    /// abgelaufen**"). But nothing in the protocol stops a delivery that is
    /// already running — the only stop signal is the ORDERS 17008, and it is
    /// the ESA that has to send it.
    ///
    /// Nothing else closes that gap: the gate refuses only *new* orders, the
    /// registry's listing drops the row, and the MSB keeps sending until it is
    /// told to stop.
    ///
    /// Idempotent by construction: it stamps `revoked_at` in the same statement
    /// that selects, so a second sweep returns nothing and the 17008 is sent
    /// once per consent.
    pub async fn revoke_expired(
        &self,
        now: time::Date,
        tenant: &str,
    ) -> Result<Vec<EinwilligungRecord>, MdmError> {
        // Closes the rows and returns them, and that is all it does — no
        // `einwilligung.widerrufen` event rides along. The expiry sweep does
        // **not** take this path (see [`Self::expired_candidates`] /
        // [`Self::claim_expired`]): a committed `revoked_at` is invisible to
        // every later sweep, so closing a batch here and losing the events
        // afterwards would leave the ESA delivering with no lawful basis and no
        // row left to retry from.
        //
        // `valid_to` is the last day the consent is good for — the gate reads
        // it as `valid_to >= heute()` — so a row expires the day *after*
        // it, and `< $1` is that boundary.
        sqlx::query(
            "UPDATE esa_einwilligungen SET revoked_at = now(), updated_at = now() \
             WHERE tenant = $2 AND revoked_at IS NULL AND valid_to IS NOT NULL \
               AND valid_to < $1 \
             RETURNING *",
        )
        .bind(now)
        .bind(tenant)
        .fetch_all(&self.pool)
        .await
        .map_err(|e| MdmError::Internal(e.to_string()))?
        .iter()
        .map(map_consent)
        .collect::<Result<Vec<_>, _>>()
        .map_err(|e| MdmError::Internal(e.to_string()))
    }

    /// Upsert a framework agreement.
    pub async fn upsert_framework(&self, rec: EsaFrameworkAgreement) -> Result<(), MdmError> {
        sqlx::query(
            "INSERT INTO esa_framework_agreements \
                 (tenant, msb_mp_id, esa_mp_id, signed_at, edi_agreement, cert_state) \
             VALUES ($1,$2,$3,$4,$5,$6) \
             ON CONFLICT (tenant, msb_mp_id, esa_mp_id) DO UPDATE \
             SET signed_at = EXCLUDED.signed_at, edi_agreement = EXCLUDED.edi_agreement, \
                 cert_state = EXCLUDED.cert_state, updated_at = now()",
        )
        .bind(&rec.tenant)
        .bind(&rec.msb_mp_id)
        .bind(&rec.esa_mp_id)
        .bind(rec.signed_at)
        .bind(rec.edi_agreement)
        .bind(&rec.cert_state)
        .execute(&self.pool)
        .await
        .map_err(|e| MdmError::Internal(e.to_string()))?;
        Ok(())
    }

    /// Fetch a framework agreement.
    pub async fn get_framework(
        &self,
        tenant: &str,
        msb_mp_id: &str,
        esa_mp_id: &str,
    ) -> Result<Option<EsaFrameworkAgreement>, MdmError> {
        sqlx::query(
            "SELECT * FROM esa_framework_agreements \
             WHERE tenant = $1 AND msb_mp_id = $2 AND esa_mp_id = $3",
        )
        .bind(tenant)
        .bind(msb_mp_id)
        .bind(esa_mp_id)
        .fetch_optional(&self.pool)
        .await
        .map_err(|e| MdmError::Internal(e.to_string()))?
        .map(|row| {
            Ok::<_, sqlx::Error>(EsaFrameworkAgreement {
                tenant: row.try_get("tenant")?,
                msb_mp_id: row.try_get("msb_mp_id")?,
                esa_mp_id: row.try_get("esa_mp_id")?,
                signed_at: row.try_get("signed_at").unwrap_or(None),
                edi_agreement: row.try_get("edi_agreement")?,
                cert_state: row.try_get("cert_state")?,
            })
        })
        .transpose()
        .map_err(|e| MdmError::Internal(e.to_string()))
    }

    /// Record the prices of an accepted Angebot, replacing whatever was on
    /// record for the same subscription and validity start.
    ///
    /// Written when the MSB confirms the Bestellung (ORDRSP 19011): that is the
    /// moment the offer becomes the agreement, and before it there is nothing
    /// an invoice could be checked against.
    pub async fn upsert_esa_preise(&self, preise: &[EsaMessproduktPreis]) -> Result<(), MdmError> {
        if preise.is_empty() {
            return Ok(());
        }
        // One transaction: an offer is accepted as a whole, and half its prices
        // on record is worse than none — the checker would dispute every
        // position whose Artikel-ID did not make it.
        let mut tx = self
            .pool
            .begin()
            .await
            .map_err(|e| MdmError::Internal(e.to_string()))?;
        for p in preise {
            sqlx::query(
                "INSERT INTO esa_messprodukt_preise \
                   (tenant, esa_mp_id, msb_mp_id, lokations_id, messprodukt, artikel_id, \
                    preistyp, betrag, einheit, waehrung, bestellung_ref, valid_from, valid_to) \
                 VALUES ($1,$2,$3,$4,$5,$6,$7,$8,$9,$10,$11,COALESCE($12, heute()),$13) \
                 ON CONFLICT (tenant, esa_mp_id, msb_mp_id, lokations_id, messprodukt, \
                              artikel_id, valid_from) \
                 DO UPDATE SET preistyp       = EXCLUDED.preistyp, \
                               betrag         = EXCLUDED.betrag, \
                               einheit        = EXCLUDED.einheit, \
                               waehrung       = EXCLUDED.waehrung, \
                               bestellung_ref = EXCLUDED.bestellung_ref, \
                               valid_to       = EXCLUDED.valid_to, \
                               updated_at     = now()",
            )
            .bind(&p.tenant)
            .bind(&p.esa_mp_id)
            .bind(&p.msb_mp_id)
            .bind(&p.lokations_id)
            .bind(&p.messprodukt)
            .bind(&p.artikel_id)
            .bind(&p.preistyp)
            .bind(p.betrag)
            .bind(&p.einheit)
            .bind(&p.waehrung)
            .bind(p.bestellung_ref.as_deref())
            .bind(p.valid_from)
            .bind(p.valid_to)
            .execute(&mut *tx)
            .await
            .map_err(|e| MdmError::Internal(e.to_string()))?;
        }
        tx.commit()
            .await
            .map_err(|e| MdmError::Internal(e.to_string()))
    }

    /// The prices in force between an ESA and an MSB on `at`.
    ///
    /// Across **all** of that pair's subscriptions, deliberately: an INVOIC
    /// 31009 bills a Rahmenvertrag rather than a single Meldepunkt, and its
    /// positions name Artikel-IDs without saying which subscription each
    /// belongs to. Narrowing to one would refuse every position of the others.
    /// Whether this MSB serves a Kapitel-4.6 Messprodukt on `at`, and in which
    /// Abo mode.
    ///
    /// `E_0252` Prüfschritt 2 and `E_0256` Prüfschritte 4/5 ask a **commercial**
    /// question the Codeliste cannot answer: which of the *optional* products
    /// this MSB carries. Without a record both walks escalate every optional
    /// order to an operator, which is the single change that moves most of them
    /// to a decision.
    ///
    /// `Ok(None)` means the catalogue holds no entry for that product on that
    /// date — „not carried" for an optional product, and **irrelevant** for a
    /// Pflichtprodukt, which §34 Abs. 2 S. 2 Nr. 10 MsbG obliges the MSB to
    /// serve whatever its catalogue says. The caller applies that rule; this
    /// method reports only what is on file.
    pub async fn esa_messprodukt_angebot(
        &self,
        tenant: &str,
        msb_mp_id: &str,
        messprodukt: &str,
        at: time::Date,
    ) -> Result<Option<EsaMessproduktAngebot>, MdmError> {
        // Half-open `[valid_from, valid_to)`, as every dated table here.
        sqlx::query(
            "SELECT * FROM esa_messprodukt_katalog \
             WHERE tenant = $1 AND msb_mp_id = $2 AND messprodukt = $3 \
               AND valid_from <= $4 AND (valid_to IS NULL OR valid_to > $4) \
             ORDER BY valid_from DESC LIMIT 1",
        )
        .bind(tenant)
        .bind(msb_mp_id)
        .bind(messprodukt)
        .bind(at)
        .fetch_optional(&self.pool)
        .await
        .map_err(|e| MdmError::Internal(e.to_string()))?
        .as_ref()
        .map(|row| {
            Ok::<_, sqlx::Error>(EsaMessproduktAngebot {
                tenant: row.try_get("tenant")?,
                msb_mp_id: row.try_get("msb_mp_id")?,
                messprodukt: row.try_get("messprodukt")?,
                als_abo: row.try_get("als_abo")?,
                als_einmalig: row.try_get("als_einmalig")?,
                valid_from: row.try_get("valid_from").ok(),
                valid_to: row.try_get("valid_to").unwrap_or(None),
            })
        })
        .transpose()
        .map_err(|e| MdmError::Internal(e.to_string()))
    }

    /// Record (or replace) what this MSB serves, for one validity window.
    pub async fn upsert_esa_messprodukt_katalog(
        &self,
        eintraege: &[EsaMessproduktAngebot],
    ) -> Result<(), MdmError> {
        for e in eintraege {
            sqlx::query(
                "INSERT INTO esa_messprodukt_katalog \
                     (tenant, msb_mp_id, messprodukt, als_abo, als_einmalig, \
                      valid_from, valid_to) \
                 VALUES ($1,$2,$3,$4,$5,COALESCE($6, heute()),$7) \
                 ON CONFLICT (tenant, msb_mp_id, messprodukt, valid_from) DO UPDATE \
                 SET als_abo      = EXCLUDED.als_abo, \
                     als_einmalig = EXCLUDED.als_einmalig, \
                     valid_to     = EXCLUDED.valid_to, \
                     updated_at   = now()",
            )
            .bind(&e.tenant)
            .bind(&e.msb_mp_id)
            .bind(&e.messprodukt)
            .bind(e.als_abo)
            .bind(e.als_einmalig)
            .bind(e.valid_from)
            .bind(e.valid_to)
            .execute(&self.pool)
            .await
            .map_err(|err| MdmError::Internal(err.to_string()))?;
        }
        Ok(())
    }

    /// Which **Messprodukt** an ORDERS 17007 Belegnummer subscribed to.
    ///
    /// `esa_messprodukt_preise` is the only place that mapping exists outside
    /// the running `makod` process: `makod` files the accepted Angebot there on
    /// the ORDRSP 19011 with the Bestellung's Belegnummer beside the product.
    ///
    /// `edmd`'s Typ-2 delivery surveillance needs it because the Codeliste
    /// publishes a delivery cadence **per product** — the Rohdaten products say
    /// „unverzüglich, jedoch spätestens bis 9:30 Uhr", the aufbereitete-Daten
    /// ones defer to WiM Teil 2 Kap. 2.5.5 — and an inbound MSCONS 13027 names
    /// only the Belegnummer (`SG1 RFF+AGI`), never the product.
    ///
    /// `Ok(None)` when no accepted offer names that Belegnummer, which is the
    /// ordinary state for a delivery whose sender omitted the Muss.
    pub async fn esa_messprodukt_of_bestellung(
        &self,
        tenant: &str,
        bestellung_ref: &str,
    ) -> Result<Option<String>, MdmError> {
        // One Bestellung is one (Meldepunkt, Messprodukt) subscription, priced
        // over one to three Artikel-IDs — so every row for a Belegnummer names
        // the same product and `DISTINCT` collapses them.
        sqlx::query_scalar(
            "SELECT DISTINCT messprodukt FROM esa_messprodukt_preise \
             WHERE tenant = $1 AND bestellung_ref = $2 LIMIT 1",
        )
        .bind(tenant)
        .bind(bestellung_ref)
        .fetch_optional(&self.pool)
        .await
        .map_err(|e| MdmError::Internal(e.to_string()))
    }

    pub async fn esa_preise_at(
        &self,
        tenant: &str,
        esa_mp_id: &str,
        msb_mp_id: &str,
        at: time::Date,
    ) -> Result<Vec<EsaMessproduktPreis>, MdmError> {
        // Half-open `[valid_from, valid_to)`, as every dated table here.
        sqlx::query(
            "SELECT * FROM esa_messprodukt_preise \
             WHERE tenant = $1 AND esa_mp_id = $2 AND msb_mp_id = $3 \
               AND valid_from <= $4 AND (valid_to IS NULL OR valid_to > $4) \
             ORDER BY artikel_id, valid_from DESC",
        )
        .bind(tenant)
        .bind(esa_mp_id)
        .bind(msb_mp_id)
        .bind(at)
        .fetch_all(&self.pool)
        .await
        .map_err(|e| MdmError::Internal(e.to_string()))?
        .into_iter()
        .map(|row| {
            Ok::<_, sqlx::Error>(EsaMessproduktPreis {
                tenant: row.try_get("tenant")?,
                esa_mp_id: row.try_get("esa_mp_id")?,
                msb_mp_id: row.try_get("msb_mp_id")?,
                lokations_id: row.try_get("lokations_id")?,
                messprodukt: row.try_get("messprodukt")?,
                artikel_id: row.try_get("artikel_id")?,
                preistyp: row.try_get("preistyp")?,
                betrag: row.try_get("betrag")?,
                einheit: row.try_get("einheit")?,
                waehrung: row.try_get("waehrung")?,
                bestellung_ref: row.try_get("bestellung_ref").unwrap_or(None),
                valid_from: row.try_get("valid_from").ok(),
                valid_to: row.try_get("valid_to").unwrap_or(None),
            })
        })
        .collect::<Result<Vec<_>, _>>()
        .map_err(|e| MdmError::Internal(e.to_string()))
    }

    /// Gate an ESA message for `location_id` against the registry.
    ///
    /// A revoked consent or an unestablished framework agreement always blocks.
    /// A *missing* consent record depends on `perspective`: lenient
    /// ([`ConsentPerspective::MsbInbound`]) treats it as self-assertion and
    /// allows; strict ([`ConsentPerspective::EsaOutbound`]) treats it as no
    /// lawful basis and blocks.
    pub async fn consent_check(
        &self,
        tenant: &str,
        esa_mp_id: &str,
        msb_mp_id: &str,
        location_id: &str,
        perspective: ConsentPerspective,
    ) -> Result<ConsentDecision, MdmError> {
        // 1. Framework agreement: only an *explicit* negative signal blocks. An
        //    absent record does not — the operator may simply not have populated
        //    the framework registry, and the ESA's self-assertion still stands.
        if let Some(row) = sqlx::query(
            "SELECT edi_agreement, cert_state FROM esa_framework_agreements \
             WHERE tenant = $1 AND msb_mp_id = $2 AND esa_mp_id = $3",
        )
        .bind(tenant)
        .bind(msb_mp_id)
        .bind(esa_mp_id)
        .fetch_optional(&self.pool)
        .await
        .map_err(|e| MdmError::Internal(e.to_string()))?
        {
            let edi_agreement: bool = row.try_get("edi_agreement").unwrap_or(false);
            let cert_state: String = row.try_get("cert_state").unwrap_or_default();
            let cert_negative = matches!(cert_state.as_str(), "rejected" | "revoked" | "suspended");
            if !edi_agreement || cert_negative {
                return Ok(ConsentDecision::from_code(ConsentCode::FrameworkRejected));
            }
        }

        // 2. Location consents. An active consent delivers; a record that exists
        //    but is no longer in force is the Widerruf clearing case; no record
        //    at all is self-assertion (never a block).
        //
        //    „Active" means non-revoked **and inside its validity window**. A
        //    consent is a time-bounded legal basis: GDPR Art. 7 does not make
        //    one perpetual, `E_0256` Prüfschritt 8 refuses an order whose
        //    Einwilligung „widerrufen [wurde] oder ihre Gültigkeit ist
        //    abgelaufen", and the schema has carried `valid_from`/`valid_to`
        //    all along. Checking only `revoked_at` let an expired consent go on
        //    authorising Werteanfragen indefinitely — the one failure mode this
        //    registry exists to prevent.
        let row = sqlx::query(
            "SELECT bool_or(revoked_at IS NULL \
                            AND valid_from <= heute() \
                            AND (valid_to IS NULL OR valid_to >= heute())) AS has_active, \
                    count(*) AS n \
             FROM esa_einwilligungen \
             WHERE tenant = $1 AND esa_mp_id = $2 AND $3 = ANY(location_ids)",
        )
        .bind(tenant)
        .bind(esa_mp_id)
        .bind(location_id)
        .fetch_one(&self.pool)
        .await
        .map_err(|e| MdmError::Internal(e.to_string()))?;
        let has_active: Option<bool> = row.try_get("has_active").unwrap_or(None);
        let n: i64 = row.try_get("n").unwrap_or(0);

        let code = if has_active == Some(true) {
            ConsentCode::Active
        } else if n > 0 {
            // A record exists but is revoked, expired, or not yet in force.
            ConsentCode::Revoked
        } else {
            // Missing record: self-assertion for the MSB, no lawful basis for
            // the ESA that must originate the request.
            match perspective {
                ConsentPerspective::MsbInbound => ConsentCode::SelfAssertion,
                ConsentPerspective::EsaOutbound => ConsentCode::NoConsent,
            }
        };
        Ok(ConsentDecision::from_code(code))
    }
}
