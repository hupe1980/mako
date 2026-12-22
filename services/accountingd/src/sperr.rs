//! Payment-default notices and LF orders under EnWG §§ 41f–41g.
//! Delivery receipts start the customer notice periods. Makod owns the addressed
//! market exchange and distinguishes cancellation from physical restoration.

use mako_fristen::{self as fristen, HolidayCalendar};
use mako_markt::makod_client::{ForwardCommand, MakodClient};
use sqlx::PgPool;

use crate::config::AccountingdConfig;
use crate::pg;

/// Per-run counters for observability.
#[derive(Debug, Default, Clone, Copy)]
pub struct SperrSummary {
    pub androhungen: u64,
    pub ankuendigungen: u64,
    pub sperrauftraege: u64,
    pub entsperrauftraege: u64,
}

/// § 41f Abs. 4 EnWG — the no-extra-cost avoidance options the Androhung must
/// name, in Textform. The statute lists them; the ERP renders them.
const VERMEIDUNGSMOEGLICHKEITEN: &[&str] = &[
    "Hilfsangebote der Kommune und der Sozialleistungsträger",
    "Vorauszahlungssystem",
    "Energieberatung",
    "Ratenzahlungsplan oder Stundung (Abwendungsvereinbarung)",
    "Sozialleistungen und die zuständige Behörde",
    "Schuldnerberatung",
];

/// Advance eligible household notices, market orders and stand-downs for this tenant.
pub async fn run_sperr_sequence(
    pool: &PgPool,
    makod: &MakodClient,
    cfg: &AccountingdConfig,
) -> anyhow::Result<SperrSummary> {
    let tenant = &cfg.tenant;
    let threshold = cfg.sperrung_threshold_ct.unwrap_or(10_000);
    let androhung_frist = cfg.sperrandrohung_frist_days.unwrap_or(28);
    let ankuendigung_wt = u32::try_from(cfg.sperrankuendigung_frist_werktage.unwrap_or(8))?;
    // § 41f Abs. 6 — both notices must state the expected costs. § 41f Abs. 7 S. 2
    // allows them to be a Pauschale, which is what an operator configures here.
    let mut summary = SperrSummary::default();

    // The Androhung and the Ankündigung are **legal acts** — letters the ERP has
    // to send, delivered off the emitted CloudEvent. Without a webhook there is
    // no dispatch path, so no case may be advanced toward disconnection: marking
    // the step here would let it reach the Sperrauftrag on schedule while the
    // customer never received the notice the statute requires.
    if let (Some(_), Some(sperrkosten), Some(entsperrkosten), Some(customer_contact)) = (
        &cfg.erp_webhook_url,
        cfg.sperrkosten_ct,
        cfg.entsperrkosten_ct,
        cfg.disconnection_customer_contact
            .as_deref()
            .filter(|s| !s.trim().is_empty()),
    ) {
        // ── Phase 1: Sperrandrohung (§41f Abs. 1) ───────────────────────────
        for (case_id, malo_id, lf_mp_id, verzug_ct) in
            pg::list_androhung_candidates(pool, tenant, threshold).await?
        {
            let mut tx = pool.begin().await?;
            let Some(notice_id) = pg::mark_sperrandrohung(&mut *tx, case_id, tenant).await? else {
                continue;
            };
            let ce = mako_service::CloudEvent::typed(
                mako_service::source("accountingd", tenant),
                &malo_id,
                &crate::events::SuspensionWarning {
                    case_id: case_id.to_string(),
                    notice_id: notice_id.to_string(),
                    malo_id: malo_id.clone(),
                    lf_mp_id,
                    amount_due_ct: verzug_ct,
                    rechtsgrundlage: "§41f Abs. 1 EnWG".into(),
                    ankuendigung_frist_wochen: 4,
                    mitteilung_unverhaeltnismaessigkeit: crate::events::ContactMethod {
                        form: "Textform".into(),
                        kontakt: customer_contact.into(),
                    },
                    grund: "Zahlungsverzug trotz Mahnung (§41f Abs. 1 S. 1 EnWG)".into(),
                    abwendungsvereinbarung_verlangbar: true,
                    vermeidungsmoeglichkeiten: VERMEIDUNGSMOEGLICHKEITEN
                        .iter()
                        .map(|&item| item.to_owned())
                        .collect(),
                    voraussichtliche_kosten_ct: crate::events::ExpectedCosts {
                        unterbrechung: sperrkosten,
                        wiederherstellung: entsperrkosten,
                    },
                },
            )?;
            mako_service::outbox::enqueue(&mut tx, &ce).await?;
            tx.commit().await?;
            summary.androhungen += 1;
            tracing::info!(%malo_id, verzug_ct, "accountingd: Sperrandrohung issued (§41f Abs. 1 EnWG)");
        }

        // ── Phase 2: Sperrankündigung (§41f Abs. 5) ─────────────────────────
        // The announced disconnection date is today + 8 Werktage.
        let today = mako_fristen::heute();
        for (case_id, malo_id, lf_mp_id, verzug_ct) in
            pg::list_ankuendigung_candidates(pool, tenant, androhung_frist, threshold).await?
        {
            let mut tx = pool.begin().await?;
            // Reserve the observed postal transit on a reissued announcement.
            let transit: i32 = sqlx::query_scalar("SELECT COALESCE(MAX((delivered_at AT TIME ZONE 'Europe/Berlin')::date - (queued_at AT TIME ZONE 'Europe/Berlin')::date),0) FROM dunning_notices WHERE tenant=$1 AND case_id=$2 AND channel='post'")
                .bind(tenant).bind(case_id).fetch_one(&mut *tx).await?;
            let delivery = today
                .checked_add(time::Duration::days(i64::from(transit)))
                .ok_or_else(|| anyhow::anyhow!("postal delivery date out of range"))?;
            let geplantes_sperrdatum =
                fristen::checked_add_werktage(delivery, ankuendigung_wt, HolidayCalendar::BdewMaKo)
                    .ok_or_else(|| anyhow::anyhow!("announced date out of range"))?;
            let Some(notice_id) =
                pg::mark_sperrankuendigung(&mut *tx, case_id, tenant, geplantes_sperrdatum).await?
            else {
                continue;
            };
            let ce = mako_service::CloudEvent::typed(
                mako_service::source("accountingd", tenant),
                &malo_id,
                &crate::events::SuspensionAnnounced {
                    case_id: case_id.to_string(),
                    notice_id: notice_id.to_string(),
                    malo_id: malo_id.clone(),
                    lf_mp_id,
                    amount_due_ct: verzug_ct,
                    rechtsgrundlage: "§41f Abs. 5 EnWG".into(),
                    geplantes_sperrdatum: geplantes_sperrdatum.to_string(),
                    zustellung: "brieflich".into(),
                    grund: "Zahlungsverzug trotz Mahnung und Sperrandrohung (§41f Abs. 1 EnWG)"
                        .into(),
                    abwendungsvereinbarung: crate::events::InstallmentTerms::for_arrears(verzug_ct),
                    voraussichtliche_kosten_ct: crate::events::ExpectedCosts {
                        unterbrechung: sperrkosten,
                        wiederherstellung: entsperrkosten,
                    },
                },
            )?;
            mako_service::outbox::enqueue(&mut tx, &ce).await?;
            tx.commit().await?;
            summary.ankuendigungen += 1;
            tracing::info!(%malo_id, %geplantes_sperrdatum, "accountingd: Sperrankündigung issued (§41f Abs. 5 EnWG, 8 Werktage)");
        }
    } else {
        tracing::warn!(
            erp_webhook_url = cfg.erp_webhook_url.is_some(),
            sperrkosten_ct = cfg.sperrkosten_ct.is_some(),
            entsperrkosten_ct = cfg.entsperrkosten_ct.is_some(),
            disconnection_customer_contact = cfg
                .disconnection_customer_contact
                .as_deref()
                .is_some_and(|v| !v.trim().is_empty()),
            "disconnection notices require a delivery channel, both costs and the customer's contact"
        );
    }

    summary.sperrauftraege = dispatch_suspensions(pool, makod, cfg, threshold).await?;
    summary.entsperrauftraege = stand_down(pool, makod, cfg, threshold).await?;
    Ok(summary)
}

async fn dispatch_suspensions(
    pool: &PgPool,
    makod: &MakodClient,
    cfg: &AccountingdConfig,
    threshold: i64,
) -> anyhow::Result<u64> {
    let tenant = &cfg.tenant;
    let mut dispatched = 0;
    for (case_id, _, _, _) in pg::list_sperrauftrag_candidates(pool, tenant, threshold).await? {
        let mut tx = pool.begin().await?;
        let Some(review) = pg::lock_suspension(
            &mut tx,
            tenant,
            threshold,
            case_id,
            &cfg.suspension_reviewers,
        )
        .await?
        else {
            continue;
        };
        let date = review.geplantes_sperrdatum;
        let delivered = review.delivered_at;
        let intent = review.suspension_request;
        let malo = review.malo_id;
        let lf = review.mp_id;
        let cal = HolidayCalendar::BdewMaKo;
        let timely = fristen::checked_add_werktage(fristen::berlin_date(delivered), 8, cal)
            .is_some_and(|minimum| date >= minimum)
            && fristen::vorlauf::vorlauf("gpke.sperrauftrag").is_some_and(|rule| {
                rule.shape.check(fristen::heute(), date, cal)
                    == fristen::vorlauf::VorlaufVerdict::Ok
            });
        if !timely {
            if intent.is_none() {
                sqlx::query("UPDATE dunning_cases SET sperrankuendigung_at=NULL, geplantes_sperrdatum=NULL WHERE tenant=$1 AND id=$2")
                    .bind(tenant).bind(case_id).execute(&mut *tx).await?;
            } else {
                // A lost ACK can conceal an order already on the market.
                sqlx::query("UPDATE dunning_cases SET stand_down_at=COALESCE(stand_down_at,now()) WHERE tenant=$1 AND id=$2")
                    .bind(tenant).bind(case_id).execute(&mut *tx).await?;
            }
            tx.commit().await?;
            tracing::warn!(%case_id, evidence="timely_postal_announcement", "customer or market lead time unavailable");
            continue;
        }
        if !review.approved || lf != cfg.lf_mp_id {
            continue;
        }
        let payload = if let Some(value) = intent {
            value
        } else {
            let Some(contact) = &cfg.disconnection_contact else {
                tracing::warn!(%case_id, evidence="disconnection_contact", "suspension pending");
                continue;
            };
            let earliest = fristen::berlin_midnight(date)
                .format(&time::format_description::well_known::Rfc3339)?;
            let value = serde_json::json!({
                "order_id": case_id, "lf_mp_id": lf, "contact": contact.wire(),
                "earliest_start": earliest,
            });
            sqlx::query("UPDATE dunning_cases SET suspension_request=$3 WHERE tenant=$1 AND id=$2")
                .bind(tenant)
                .bind(case_id)
                .bind(&value)
                .execute(&mut *tx)
                .await?;
            value
        };
        tx.commit().await?;

        // Freeze the addressed order before I/O, then recheck the account and hold
        // its lock until the exact remote receipt and local announcement commit.
        let mut tx = pool.begin().await?;
        let Some(current) = pg::lock_suspension(
            &mut tx,
            tenant,
            threshold,
            case_id,
            &cfg.suspension_reviewers,
        )
        .await?
        else {
            continue;
        };
        if !current.approved
            || current.notice_id != review.notice_id
            || current.malo_id != malo
            || current.mp_id != lf
            || current.geplantes_sperrdatum != date
            || current.verzug_ct != review.verzug_ct
            || current.suspension_request.as_ref() != Some(&payload)
        {
            continue;
        }
        let verzug = current.verzug_ct;
        let cmd = command(
            mako_markt::commands::GPKE_SPERRUNG_BEAUFTRAGEN,
            &malo,
            payload,
        );
        match makod
            .resume_command(&format!("accountingd-sperrauftrag-{case_id}"), &cmd, None)
            .await
        {
            Ok(ack) => {
                let reference = ack.process_id.to_string();
                pg::mark_sperrauftrag_dispatched(&mut *tx, case_id, tenant, &reference).await?;
                let ce = mako_service::CloudEvent::typed(
                    mako_service::source("accountingd", tenant),
                    &malo,
                    &crate::events::SuspensionOrdered {
                        malo_id: malo.to_string(),
                        lf_mp_id: lf.to_string(),
                        amount_due_ct: verzug,
                        amount_eur: crate::handlers::format_ct_as_eur(verzug),
                        rechtsgrundlage: "§41f EnWG".into(),
                        pid: 17115,
                        process_id: reference,
                    },
                )?;
                mako_service::outbox::enqueue(&mut tx, &ce).await?;
                tx.commit().await?;
                dispatched += 1;
            }
            Err(error) => {
                tracing::warn!(%case_id,%error,"suspension awaits an exact market receipt")
            }
        }
    }

    Ok(dispatched)
}

async fn stand_down(
    pool: &PgPool,
    makod: &MakodClient,
    cfg: &AccountingdConfig,
    threshold: i64,
) -> anyhow::Result<u64> {
    let tenant = &cfg.tenant;
    let mut dispatched = 0;
    for (case_id, malo, lf, _) in
        pg::list_entsperrauftrag_candidates(pool, tenant, threshold).await?
    {
        // Once the grounds lapse, retries must continue even if the balance changes again.
        sqlx::query("UPDATE dunning_cases SET stand_down_at=COALESCE(stand_down_at,now()) WHERE tenant=$1 AND id=$2")
            .bind(tenant).bind(case_id).execute(pool).await?;
        let mut tx = pool.begin().await?;
        let row: Option<(Option<String>,bool,bool)> = sqlx::query_as(
            "SELECT sperrauftrag_ce_id,cancellation_requested_at IS NOT NULL,execution_confirmed_at IS NOT NULL
             FROM dunning_cases WHERE tenant=$1 AND id=$2 AND entsperrauftrag_ce_id IS NULL
             AND suspension_not_executed_at IS NULL FOR UPDATE")
            .bind(tenant).bind(case_id).fetch_optional(&mut *tx).await?;
        let Some((process, requested, confirmed)) = row else {
            continue;
        };
        if confirmed {
            tx.commit().await?;
            dispatched += restore(pool, makod, cfg, case_id, &malo, &lf).await?;
            continue;
        }
        let mut body = serde_json::json!({"order_id":case_id,"lf_mp_id":lf});
        if let Some(id) = &process {
            body["process_id"] = serde_json::Value::String(id.clone());
        }
        let cmd = command(mako_markt::commands::GPKE_SPERRUNG_STORNIEREN, &malo, body);
        let suffix = if requested { "outcome" } else { "cancel" };
        match makod
            .resume_command(
                &format!("accountingd-suspension-{suffix}-{case_id}"),
                &cmd,
                None,
            )
            .await
        {
            Ok(ack) => {
                if process
                    .as_ref()
                    .is_some_and(|id| id != &ack.process_id.to_string())
                {
                    tracing::error!(%case_id,"cancellation receipt belongs to a different process");
                    continue;
                }
                sqlx::query("UPDATE dunning_cases SET cancellation_requested_at=COALESCE(cancellation_requested_at,now()), sperrauftrag_ce_id=COALESCE(sperrauftrag_ce_id,$3) WHERE tenant=$1 AND id=$2")
                    .bind(tenant).bind(case_id).bind(ack.process_id.to_string()).execute(&mut *tx).await?;
            }
            Err(mako_markt::error::MdmError::MakodConflict { kind, .. })
                if kind == "suspension_not_executed" =>
            {
                sqlx::query("UPDATE dunning_cases SET suspension_not_executed_at=now() WHERE tenant=$1 AND id=$2")
                    .bind(tenant).bind(case_id).execute(&mut *tx).await?;
            }
            Err(mako_markt::error::MdmError::MakodConflict { kind, .. })
                if kind == "suspension_executed" =>
            {
                sqlx::query("UPDATE dunning_cases SET execution_confirmed_at=COALESCE(execution_confirmed_at,now()) WHERE tenant=$1 AND id=$2")
                    .bind(tenant).bind(case_id).execute(&mut *tx).await?;
                tx.commit().await?;
                dispatched += restore(pool, makod, cfg, case_id, &malo, &lf).await?;
                continue;
            }
            Err(error) => {
                tracing::warn!(%case_id,%error,evidence="addressed_suspension_outcome","awaiting the NB outcome")
            }
        }
        tx.commit().await?;
    }
    Ok(dispatched)
}

async fn restore(
    pool: &PgPool,
    makod: &MakodClient,
    cfg: &AccountingdConfig,
    case_id: uuid::Uuid,
    malo: &str,
    lf: &str,
) -> anyhow::Result<u64> {
    let tenant = &cfg.tenant;
    let mut tx = pool.begin().await?;
    let pending: Option<Option<serde_json::Value>> = sqlx::query_scalar(
        "SELECT restoration_request FROM dunning_cases
         WHERE tenant=$1 AND id=$2 AND execution_confirmed_at IS NOT NULL
           AND entsperrauftrag_ce_id IS NULL FOR UPDATE",
    )
    .bind(tenant)
    .bind(case_id)
    .fetch_optional(&mut *tx)
    .await?;
    let Some(frozen) = pending else { return Ok(0) };
    let payload = if let Some(value) = frozen {
        value
    } else {
        let Some(contact) = &cfg.disconnection_contact else {
            tracing::warn!(%case_id,evidence="disconnection_contact","restoration pending");
            return Ok(0);
        };
        let Some(hours) = cfg.restoration_hours else {
            tracing::warn!(%case_id,evidence="restoration_hours","restoration pending");
            return Ok(0);
        };
        let value = serde_json::json!({
            "order_id": uuid::Uuid::new_v4(), "lf_mp_id": lf,
            "contact": contact.wire(), "restoration_hours": hours,
        });
        sqlx::query("UPDATE dunning_cases SET restoration_request=$3 WHERE tenant=$1 AND id=$2")
            .bind(tenant)
            .bind(case_id)
            .bind(&value)
            .execute(&mut *tx)
            .await?;
        value
    };
    tx.commit().await?;
    tx = pool.begin().await?;
    let live = sqlx::query_scalar::<_, uuid::Uuid>(
        "SELECT id FROM dunning_cases
         WHERE tenant=$1 AND id=$2 AND entsperrauftrag_ce_id IS NULL FOR UPDATE",
    )
    .bind(tenant)
    .bind(case_id)
    .fetch_optional(&mut *tx)
    .await?;
    if live.is_none() {
        return Ok(0);
    }
    let cmd = command(
        mako_markt::commands::GPKE_ENTSPERRUNG_BEAUFTRAGEN,
        malo,
        payload,
    );
    match makod
        .resume_command(
            &format!("accountingd-entsperrauftrag-{case_id}"),
            &cmd,
            None,
        )
        .await
    {
        Ok(ack) => {
            let reference = ack.process_id.to_string();
            pg::mark_entsperrauftrag_dispatched(&mut *tx, case_id, tenant, &reference).await?;
            let ce = mako_service::CloudEvent::typed(
                mako_service::source("accountingd", tenant),
                malo,
                &crate::events::RestorationOrdered {
                    malo_id: malo.to_owned(),
                    lf_mp_id: lf.to_owned(),
                    rechtsgrundlage: "§41f Abs. 7 EnWG".into(),
                    pid: 17117,
                    process_id: reference,
                },
            )?;
            mako_service::outbox::enqueue(&mut tx, &ce).await?;
            tx.commit().await?;
            return Ok(1);
        }
        Err(error) => {
            tracing::warn!(%case_id,%error,"restoration awaits an exact market receipt")
        }
    }
    Ok(0)
}

fn command(name: &str, malo: &str, payload: serde_json::Value) -> ForwardCommand {
    ForwardCommand {
        command: name.to_owned(),
        marktrolle: Some("LF".to_owned()),
        malo_id: Some(malo.to_owned()),
        melo_id: None,
        payload,
    }
}
