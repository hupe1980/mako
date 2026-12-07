//! The one path that settles a plant for a month.
//!
//! A settlement creates a payment obligation to the Anlagenbetreiber, so which
//! entry point triggered it must not change the amount. The REST endpoint, the
//! batch endpoint, the MCP `trigger_settle` tool and the auto-settle worker all
//! call [`settle_plant`] and differ only in what they choose to override.

use std::sync::Arc;

use rust_decimal::Decimal;
use sqlx::PgPool;

use crate::config::EinsdConfig;
use crate::pg::{AnlageRow, Korrektur, SettleResult};

/// The legal basis a Beihilfevorbehalt refusal or position names.
pub const BEIHILFEVORBEHALT_GRUNDLAGE: &str = "Beihilfevorbehalt: EEG-2023-Genehmigung befristet bis \
     31.12.2026; § 104 EEG 2027 (Entwurf, BT-Drs. 21/7867)";

/// A Teil-3 payment for a supply period no recorded state-aid approval covers,
/// refused under `[policy] beihilfe_politik = "verweigern"`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BeihilfevorbehaltOffen {
    /// The plant.
    pub tr_id: String,
    /// The first day of the supply period.
    pub periodenbeginn: Option<time::Date>,
    /// The reading the refusal was decided under.
    pub policy: mako_service::policy::PolicyTriple,
}

impl std::fmt::Display for BeihilfevorbehaltOffen {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "Anlage {}: keine beihilferechtliche Genehmigung deckt den Zeitraum ab {} — \
             Zahlung nicht angewandt ({BEIHILFEVORBEHALT_GRUNDLAGE}; {}). Eine Genehmigung \
             wird unter [beihilfevorbehalt] genehmigungen erfasst.",
            self.tr_id,
            self.periodenbeginn
                .map_or_else(|| "unbekannt".to_owned(), |d| d.to_string()),
            self.policy
        )
    }
}

impl std::error::Error for BeihilfevorbehaltOffen {}

/// What the Beihilfevorbehalt makes of one plant's month.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub enum Beihilfeentscheidung {
    /// An approval covers the period, or the plant is outside the
    /// reservation: settle and pay as usual. No policy was consulted.
    #[default]
    Gedeckt,
    /// Uncovered, `unter_vorbehalt`: settle and pay, stating `hinweis` on the
    /// receipt and the Gutschrift.
    UnterVorbehalt {
        /// The receipt position's text.
        hinweis: String,
        /// The reading the payment was made under.
        policy: mako_service::policy::PolicyTriple,
    },
    /// Uncovered, `halten`: settle without paying — receipt `gehalten`, no
    /// Gutschrift number, no payout event.
    Halten {
        /// The reading the payment was held under.
        policy: mako_service::policy::PolicyTriple,
    },
}

impl Beihilfeentscheidung {
    /// The reading the result was decided under, if a policy was consulted.
    #[must_use]
    pub fn policy(&self) -> Option<&mako_service::policy::PolicyTriple> {
        match self {
            Self::Gedeckt => None,
            Self::UnterVorbehalt { policy, .. } | Self::Halten { policy } => Some(policy),
        }
    }
}

/// The first day of the supply month, or `None` for a month that is no month.
#[must_use]
pub fn periodenbeginn(year: i16, month: i16) -> Option<time::Date> {
    u8::try_from(month)
        .ok()
        .and_then(|m| time::Month::try_from(m).ok())
        .and_then(|m| time::Date::from_calendar_date(i32::from(year), m, 1).ok())
}

/// Whether a recorded approval covers the supply month.
#[must_use]
pub fn genehmigung_deckt(cfg: &EinsdConfig, year: i16, month: i16) -> bool {
    eeg_billing::beihilfevorbehalt(
        periodenbeginn(year, month),
        &cfg.beihilfevorbehalt.genehmigungen,
    )
    .anwendbar()
}

/// Consult the Beihilfevorbehalt for one plant and month.
///
/// A KWKG plant is outside it: the Zuschlag is paid under the KWKG, not under
/// Teil 3 of the EEG.
///
/// # Errors
///
/// [`BeihilfevorbehaltOffen`] under `[policy] beihilfe_politik = "verweigern"`.
pub fn beihilfevorbehalt_pruefen(
    cfg: &EinsdConfig,
    anlage: &AnlageRow,
    year: i16,
    month: i16,
) -> Result<Beihilfeentscheidung, BeihilfevorbehaltOffen> {
    if anlage.settlement_model == crate::models::KWKG_ZUSCHLAG
        || genehmigung_deckt(cfg, year, month)
    {
        return Ok(Beihilfeentscheidung::Gedeckt);
    }
    let periodenbeginn = periodenbeginn(year, month);
    let politik = &cfg.policy.beihilfe_politik;
    let policy = politik.triple();
    match politik.get() {
        crate::config::BeihilfePolitik::Verweigern => Err(BeihilfevorbehaltOffen {
            tr_id: anlage.tr_id.clone(),
            periodenbeginn,
            policy,
        }),
        crate::config::BeihilfePolitik::UnterVorbehalt => {
            Ok(Beihilfeentscheidung::UnterVorbehalt {
                hinweis: format!(
                    "Zahlung unter Beihilfevorbehalt — keine beihilferechtliche Genehmigung \
                     für den Zeitraum ab {} erfasst ({policy})",
                    periodenbeginn.map_or_else(|| "unbekannt".to_owned(), |d| d.to_string())
                ),
                policy,
            })
        }
        crate::config::BeihilfePolitik::Halten => Ok(Beihilfeentscheidung::Halten { policy }),
    }
}

/// A plant claiming the MiSpeL Pauschaloption (§ 19 Abs. 3c EEG), refused
/// while the Commission's state-aid approval is outstanding.
///
/// BNetzA, MiSpeL (Az. 618-25-02), Tenorziffer 9 b): „Die Tenorziffern 2 und 4
/// sind frühestens für Netzeinspeisung ab dem ersten Kalendertag des
/// Kalendermonats anwendbar, der auf die beihilferechtliche Genehmigung der
/// Europäischen Kommission zu § 19 Abs. 3c EEG im Sinne des
/// beihilferechtlichen Vorbehalts nach § 101 Abs. 1 EEG folgt." No such
/// approval exists, so there is no period the option applies to.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PauschaloptionNichtAnwendbar {
    /// The plant.
    pub tr_id: String,
}

impl std::fmt::Display for PauschaloptionNichtAnwendbar {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "Anlage {}: speicher_option PAUSCHAL — die Pauschaloption (§ 19 Abs. 3c EEG) ist \
             nach MiSpeL Tz. 9 b) (BNetzA, Az. 618-25-02) erst ab dem Monat nach der \
             beihilferechtlichen Genehmigung der Europäischen Kommission anwendbar, und \
             diese liegt nicht vor",
            self.tr_id
        )
    }
}

impl std::error::Error for PauschaloptionNichtAnwendbar {}

/// Refuse a plant on the MiSpeL Pauschaloption.
///
/// # Errors
///
/// [`PauschaloptionNichtAnwendbar`] for `speicher_option = 'PAUSCHAL'`.
pub fn pauschaloption_pruefen(anlage: &AnlageRow) -> Result<(), PauschaloptionNichtAnwendbar> {
    if anlage.speicher_option == "PAUSCHAL" {
        return Err(PauschaloptionNichtAnwendbar {
            tr_id: anlage.tr_id.clone(),
        });
    }
    Ok(())
}

/// A period einsd refuses to settle because an input it needs is missing or
/// does not hold one value over the period — the plant's or the period's
/// state, named in the message, never a substituted figure.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Verweigert(pub String);

impl std::fmt::Display for Verweigert {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for Verweigert {}

/// Whether a settlement failure is a refusal — a Beihilfevorbehalt,
/// Pauschaloption or [`Verweigert`] refusal, the plant's or the period's state
/// rather than a server fault.
#[must_use]
pub fn is_refusal(e: &anyhow::Error) -> bool {
    e.downcast_ref::<BeihilfevorbehaltOffen>().is_some()
        || e.downcast_ref::<PauschaloptionNichtAnwendbar>().is_some()
        || e.chain().any(|c| c.is::<Verweigert>())
}

/// A settlement failure as the HTTP answer: `422` naming the refusal for
/// [`is_refusal`], a `500` with an `error_id` for everything else.
#[must_use]
pub fn settle_error(e: anyhow::Error) -> mako_service::error::ApiError {
    if is_refusal(&e) {
        mako_service::error::ApiError::unprocessable(format!("{e:#}"))
    } else {
        mako_service::error::ApiError::internal(e)
    }
}

/// What a caller may override for one settlement run.
///
/// Every field left `None` is resolved from the plant, the market-data store or
/// `edmd` — which is the normal case. An explicit value always wins, because a
/// caller that supplies one has a reason the service cannot see.
#[derive(Debug, Default)]
pub struct SettleRequest {
    /// Einspeisemenge kWh. `None` → fetched from `edmd`.
    pub einspeisemenge_kwh: Option<Decimal>,
    /// Market reference ct/kWh. `None` → the stored monthly EPEX average, which
    /// `run_settlement` may still supersede with a Anlage 1 Marktwert.
    pub epex_avg_ct_kwh: Option<Decimal>,
    /// §13a EnWG curtailed kWh for the period.
    pub einspeisemanagement_kwh: Option<Decimal>,
    /// §51 feed-in during qualifying negative-price intervals. `None` **and**
    /// `negative_price_quarter_hours` `None` → derived from `edmd` × the spot store.
    pub kwh_during_negative_epex: Option<Decimal>,
    /// §51a qualifying quarter-hours.
    pub negative_price_quarter_hours: Option<u64>,
    /// § 147 AO / GoBD — set when this run supersedes an earlier receipt.
    pub correction: Option<Korrektur>,
}

/// Settle one plant for one month and commit the receipt with its CloudEvent.
///
/// Resolves everything the caller did not supply, runs the settlement and the
/// ERP event enqueue in a single transaction, and commits. A failure anywhere
/// rolls the whole thing back: a receipt without its payout event, or an event
/// without its receipt, are both worse than no settlement.
///
/// # Errors
/// Propagates resolution, settlement, enqueue and commit failures.
pub async fn settle_plant(
    pool: &PgPool,
    cfg: &EinsdConfig,
    http: &reqwest::Client,
    anlage: &AnlageRow,
    year: i16,
    month: i16,
    req: SettleRequest,
) -> anyhow::Result<SettleResult> {
    // ── State-aid gates — before anything is fetched or written ──────────────
    pauschaloption_pruefen(anlage)?;
    let beihilfe = beihilfevorbehalt_pruefen(cfg, anlage, year, month)?;

    // ── Einspeisemenge ───────────────────────────────────────────────────────
    let period = crate::pg::abrechnungsmonat(year, month)?;
    let active_biogas = crate::pg::biogas_slot_pricing(
        &anlage.settlement_model,
        &anlage.erzeugungsart,
        anlage.is_biogas_sect51b,
        anlage.gebotstermin,
        period,
    )?;
    let (einspeisemenge_kwh, sect51b_low_price_kwh) = if active_biogas {
        let (metered, low) = crate::handlers::biogas_feed_in(cfg, http, pool, &anlage.malo_id, year, month)
            .await.map_err(|error| {
                tracing::warn!(%error, "Cannot establish § 51b delivery evidence");
                Verweigert("§ 51b requires complete billable feed-in and a spot price for every delivery quarter".into())
            })?;
        if req.einspeisemenge_kwh.is_some_and(|total| total != metered) {
            return Err(
                Verweigert("§ 51b metered feed-in differs from einspeisemenge_kwh".into()).into(),
            );
        }
        (Some(metered), Some(low))
    } else {
        let total = match req.einspeisemenge_kwh {
            Some(kwh) => Some(kwh),
            None => {
                crate::handlers::fetch_einspeisemenge_from_edmd(
                    cfg,
                    http,
                    &anlage.malo_id,
                    year,
                    month,
                )
                .await
            }
        };
        (total, None)
    };

    // ── Market reference price ───────────────────────────────────────────────
    let epex_avg_ct_kwh = match req.epex_avg_ct_kwh {
        Some(p) => Some(p),
        None => crate::pg::fetch_epex_price(pool, year, month).await?,
    };

    // ── §51 / §51a ───────────────────────────────────────────────────────────
    // Derived only when the caller supplied neither figure: half a §51 input is
    // an instruction, not a gap to fill.
    let (kwh_during_negative_epex, negative_price_quarter_hours) = if active_biogas {
        (None, None)
    } else if req.kwh_during_negative_epex.is_none() && req.negative_price_quarter_hours.is_none() {
        let bid_date = crate::pg::settlement_bid_date(
            &anlage.settlement_model,
            anlage.ausschreibungs_zuschlag_id.as_deref(),
            anlage.zuschlag_datum,
            anlage.zuschlagswert_ct,
            anlage.gebotstermin,
        )?;
        let regime = eeg_billing::NegativpreisRegime::fuer_periode(
            anlage.inbetriebnahme,
            bid_date,
            anlage.sect51_optin_erklaert_am.and_then(|date| {
                eeg_billing::negativpreis::optin_wirksam_ab(date, anlage.imesys_rollout_datum)
            }),
            Some(period.0),
        );
        crate::handlers::derive_negativpreis_from_edmd(
            cfg,
            http,
            pool,
            &anlage.malo_id,
            regime,
            year,
            month,
        )
        .await
        .into_overrides()
    } else {
        (
            req.kwh_during_negative_epex,
            req.negative_price_quarter_hours,
        )
    };

    // ── §51 Abs. 3 EEG — the Ausfallvergütung reporting duty ─────────────────
    // An operator on the Ausfallvergütung must report what it fed in while the
    // Spotmarktpreis was continuously negative. Where that quantity could not be
    // established at all, the claim falls 5 % per calendar day such a period
    // touched. A derived figure counts as established — it comes from the NB's
    // own metering, which is what the report would have supplied.
    let sect51_abs3_unreported_days = if anlage.settlement_model == crate::models::AUSFALLVERGUETUNG
        && kwh_during_negative_epex.is_none()
    {
        match crate::handlers::billing_month_range(year, month) {
            Some((from, to)) => crate::pg::negative_price_calendar_days(pool, from, to).await?,
            None => 0,
        }
    } else {
        0
    };

    let mut tx = pool.begin().await?;
    let einspeiser = crate::pg_einspeiser::settlement_operator(&mut tx, &cfg.tenant, anlage)
        .await?
        .ok_or_else(|| {
            Verweigert(format!(
                "Plant {} or its supply point or payee changed during settlement; reload the plant",
                anlage.tr_id
            ))
        })?;

    // ── §21 Abs. 1 Satz 1 Nr. 3 — how long the Ausfallvergütung has run ──────
    // Read inside the transaction so the count and the receipt it produces are
    // taken from the same snapshot.
    let ausfallverguetung = if anlage.settlement_model == crate::models::AUSFALLVERGUETUNG {
        crate::pg::ausfallverguetung_nutzung(&mut tx, &anlage.tr_id, &cfg.tenant, year, month)
            .await?
    } else {
        crate::sect52::AusfallverguetungNutzung::default()
    };

    let input = crate::pg::build_settle_input(
        &cfg.tenant,
        anlage,
        &einspeiser,
        year,
        month,
        crate::pg::SettleOverrides {
            einspeisemenge_kwh,
            sect51b_low_price_kwh,
            epex_avg_ct_kwh,
            einspeisemanagement_kwh: req.einspeisemanagement_kwh,
            kwh_during_negative_epex,
            negative_price_quarter_hours,
            correction: req.correction,
            jahresmarktwert_ct_kwh: None,
            sect51_abs3_unreported_days,
            ausfallverguetung,
            beihilfe,
            beihilfegenehmigungen: cfg.beihilfevorbehalt.genehmigungen.clone(),
            sect52_aufrechnen: matches!(
                cfg.policy.sect52_aufrechnung.get(),
                crate::config::Sect52Aufrechnung::Aufrechnen
            ),
        },
    )?;

    let result = crate::pg::run_settlement(&mut tx, input).await?;
    crate::handlers::enqueue_settlement_ce(&mut tx, cfg, anlage, &einspeiser, &result, year, month)
        .await?;
    tx.commit().await?;
    Ok(result)
}

/// Settle one plant looked up by `tr_id`.
///
/// Returns `Ok(None)` when the plant does not exist in the tenant.
///
/// # Errors
/// Propagates lookup and settlement failures.
pub async fn settle_by_tr_id(
    pool: &PgPool,
    cfg: &Arc<EinsdConfig>,
    http: &reqwest::Client,
    tr_id: &str,
    year: i16,
    month: i16,
    req: SettleRequest,
) -> anyhow::Result<Option<SettleResult>> {
    let Some(anlage) = crate::pg::fetch_anlage(pool, &cfg.tenant, tr_id).await? else {
        return Ok(None);
    };
    settle_plant(pool, cfg, http, &anlage, year, month, req)
        .await
        .map(Some)
}
