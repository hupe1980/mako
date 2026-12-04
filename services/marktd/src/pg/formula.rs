//! Dated NB formula obligations (WiM Strom Teil 2 Kap. 2.3.2 Nr. 1, p. 18).
use sqlx::PgConnection;
use time::{Date, OffsetDateTime};
use uuid::Uuid;

pub(crate) async fn lock(conn: &mut PgConnection, tenant: &str) -> Result<(), sqlx::Error> {
    sqlx::query("SELECT pg_advisory_xact_lock(hashtextextended('formula-roster:' || $1, 0))")
        .bind(tenant)
        .execute(conn)
        .await?;
    Ok(())
}

pub(crate) struct Origin<'a> {
    pub id: Uuid,
    pub location: &'a str,
    pub known_at: OffsetDateTime,
    pub roster_date: Date,
    pub kind: &'static str,
    pub assigned_msb: Option<&'a str>,
}

/// Freeze every formula and recipient in the connected, dated bundle in the originating transaction.
pub(crate) async fn record(
    conn: &mut PgConnection,
    tenant: &str,
    origin: Origin<'_>,
) -> Result<(), sqlx::Error> {
    let bundle: Vec<String> = sqlx::query_scalar(
        "WITH RECURSIVE bundle(id) AS (
            VALUES ($2::text) UNION
            SELECT CASE WHEN e.von_id=b.id THEN e.nach_id ELSE e.von_id END
              FROM bundle b JOIN lokationszuordnungen e ON b.id IN (e.von_id,e.nach_id)
             WHERE e.tenant=$1 AND (e.valid_from IS NULL OR e.valid_from <= $3)
               AND (e.valid_to IS NULL OR $3 < e.valid_to)
         ) SELECT id FROM bundle ORDER BY id",
    )
    .bind(tenant)
    .bind(origin.location)
    .bind(origin.roster_date)
    .fetch_all(&mut *conn)
    .await?;
    let recipients = match origin.assigned_msb {
        Some(msb) => vec![msb.to_owned()],
        None => sqlx::query_scalar::<_, String>(
            "SELECT DISTINCT msb_mp_id FROM melo_msb_zuordnungen WHERE tenant=$1 AND melo_id=ANY($2)
               AND valid_from <= $3 AND (valid_to IS NULL OR $3 < valid_to) ORDER BY msb_mp_id"
        ).bind(tenant).bind(&bundle).bind(origin.roster_date).fetch_all(&mut *conn).await?,
    };
    let inserted = sqlx::query(
        "INSERT INTO formula_origins(tenant,origin_id,origin,location_id,known_at,roster_date,assigned_msb,bundle,recipients)
         VALUES ($1,$2,$3,$4,$5,$6,$7,$8,$9) ON CONFLICT(tenant,origin_id) DO NOTHING"
    ).bind(tenant).bind(origin.id).bind(origin.kind).bind(origin.location).bind(origin.known_at).bind(origin.roster_date)
        .bind(origin.assigned_msb).bind(bundle).bind(recipients).execute(&mut *conn).await?;
    if inserted.rows_affected() == 0 {
        return Ok(());
    }
    // A revision can arrive after a later assignment. Its old knowledge date and the
    // assignment's frozen roster determine whether the assignment owed this revision.
    let ids:Vec<Uuid>=sqlx::query_scalar(
        "INSERT INTO formula_obligations(tenant,origin_id,revision_id,msb_mp_id)
         SELECT o.tenant,o.origin_id,r.revision_id,recipient FROM formula_origins o
         CROSS JOIN LATERAL unnest(o.bundle) AS location
         CROSS JOIN LATERAL unnest(o.recipients) AS recipient
         CROSS JOIN LATERAL (
            SELECT revision_id,valid_to FROM formula_revisions r
             WHERE r.tenant=o.tenant AND r.location_id=location AND r.known_at<=o.known_at
             ORDER BY r.known_at DESC,r.revision_id DESC LIMIT 1
         ) r
         WHERE o.tenant=$1 AND (o.origin_id=$2 OR ($3='formula_change' AND location=$4 AND o.known_at >= $5))
           AND (r.valid_to IS NULL OR o.roster_date<=r.valid_to OR (o.origin='formula_change' AND o.origin_id=r.revision_id))
         ON CONFLICT(tenant,origin_id,revision_id,msb_mp_id) DO NOTHING RETURNING id"
    ).bind(tenant).bind(origin.id).bind(origin.kind).bind(origin.location).bind(origin.known_at).fetch_all(&mut *conn).await?;
    for id in ids {
        let name = mako_markt::commands::GPKE_BERECHNUNGSFORMEL_ERFASSEN;
        mako_service::outbox::enqueue_command(&mut *conn, &mako_service::outbox::Command {
            upstream: crate::consent_lifecycle::MAKOD_UPSTREAM.into(), label: name.into(),
            method: mako_service::outbox::CommandMethod::Post, path: "/api/v1/commands".into(),
            body: serde_json::json!({"command":name,"marktrolle":"NB","payload":{"obligation_id":id}}),
            key: format!("formula-obligation:{id}"), settled_statuses:vec![],
        }).await?;
    }
    Ok(())
}

/// Each component of a split needs its own recipients. A joined component is recorded once.
pub(crate) async fn topology_changed(
    conn: &mut PgConnection,
    tenant: &str,
    roots: &[&str],
    roster_date: Date,
) -> Result<(), sqlx::Error> {
    let known_at = OffsetDateTime::now_utc();
    let mut recorded = Vec::<String>::new();
    for root in roots {
        if recorded.iter().any(|id| id == root) {
            continue;
        }
        let id = Uuid::new_v4();
        record(
            conn,
            tenant,
            Origin {
                id,
                kind: "bundle_change",
                location: root,
                known_at,
                roster_date,
                assigned_msb: None,
            },
        )
        .await?;
        let bundle: Vec<String> = sqlx::query_scalar(
            "SELECT bundle FROM formula_origins WHERE tenant=$1 AND origin_id=$2",
        )
        .bind(tenant)
        .bind(id)
        .fetch_one(&mut *conn)
        .await?;
        recorded.extend(bundle);
    }
    Ok(())
}
