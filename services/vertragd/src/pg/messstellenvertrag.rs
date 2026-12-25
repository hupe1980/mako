//! Messstellenverträge (§ 9, § 10 MsbG) — the contract a WiM Kündigung ends.
//!
//! `processd` reads this to answer a Kündigung MSB out of `E_0200`; it keeps no
//! copy. The next admissible Kündigungstermin is **derived** here from the
//! notice period rather than stored, so there is one date to keep correct
//! instead of two.

use anyhow::Result;
use serde::{Deserialize, Serialize};
use sqlx::PgPool;
use time::Date;
use uuid::Uuid;

/// The Messstellenbetriebsvertrag at one Messlokation.
#[derive(Debug, Clone, Serialize, Deserialize, sqlx::FromRow)]
pub struct MessstellenvertragRow {
    pub id: Uuid,
    pub tenant: String,
    pub melo_id: String,
    pub msb_mp_id: String,
    pub customer_id: Option<Uuid>,
    pub vertragsbeginn: Date,
    pub kuendigungsfrist_monate: i32,
    /// The day the contract ends at its Tagesbeginn, as the Kündigung's
    /// `DTM+93` states it — one after its last day.
    pub kuendigung_zum: Option<Date>,
    pub kuendigung_eingang: Option<Date>,
    pub frueher_moeglich: Option<Date>,
    pub beendet_am: Option<Date>,
}

/// The contract plus the date a Kündigung received today could take effect.
///
/// `E_0200` `Z12` („Ablehnung Vertragsbindung") must name the nächstmöglicher
/// Kündigungszeitpunkt, so the read model computes it instead of leaving the
/// caller to re-derive the notice period.
#[derive(Debug, Clone, Serialize)]
pub struct MessstellenvertragView {
    #[serde(flatten)]
    pub vertrag: MessstellenvertragRow,
    /// The earliest date a Kündigung given on `stichtag` may take effect.
    ///
    /// `None` once the contract is terminated or ended — there is nothing left
    /// to terminate, and `E_0200` answers `Z34` / `Z29` rather than a date.
    pub naechstmoeglich: Option<Date>,
    /// The notice period `naechstmoeglich` was computed with, in months, after
    /// the § 309 Nr. 9 lit. c BGB cap — what an Ablehnung `Z12` states beside
    /// that date. `None` where `naechstmoeglich` is.
    pub wirksame_kuendigungsfrist_monate: Option<i32>,
    /// The day `naechstmoeglich` was computed against.
    pub stichtag: Date,
}

impl MessstellenvertragRow {
    /// The earliest date a Kündigung given on `stichtag` may take effect.
    ///
    /// § 309 Nr. 9 lit. c BGB caps a consumer's notice period at one month, and
    /// [`crate::domain::zulaessige_kuendigungsfrist_monate`] applies that cap —
    /// a stored three months is not enforced against a Verbraucher because the
    /// clause is void, not the contract. Whether the Anschlussnutzer is a
    /// Haushaltskunde comes from the caller, which holds the Kunde.
    #[must_use]
    pub fn naechstmoeglich(&self, stichtag: Date, haushaltskunde: bool) -> Option<Date> {
        if self.beendet_am.is_some() || self.kuendigung_zum.is_some() {
            return None;
        }
        let monate = crate::domain::zulaessige_kuendigungsfrist_monate(
            haushaltskunde,
            self.kuendigungsfrist_monate,
        );
        Some(crate::domain::add_months(stichtag, monate))
    }

    /// Pair the contract with its computed next admissible date.
    #[must_use]
    pub fn view(self, stichtag: Date, haushaltskunde: bool) -> MessstellenvertragView {
        MessstellenvertragView {
            naechstmoeglich: self.naechstmoeglich(stichtag, haushaltskunde),
            wirksame_kuendigungsfrist_monate: self.naechstmoeglich(stichtag, haushaltskunde).map(
                |_| {
                    crate::domain::zulaessige_kuendigungsfrist_monate(
                        haushaltskunde,
                        self.kuendigungsfrist_monate,
                    )
                },
            ),
            stichtag,
            vertrag: self,
        }
    }
}

/// Fields accepted when creating or replacing a Messstellenvertrag.
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct UpsertMessstellenvertragInput {
    pub vertragsbeginn: Date,
    #[serde(default = "default_frist")]
    pub kuendigungsfrist_monate: i32,
    #[serde(default)]
    pub customer_id: Option<Uuid>,
    #[serde(default)]
    pub kuendigung_zum: Option<Date>,
    #[serde(default)]
    pub kuendigung_eingang: Option<Date>,
    #[serde(default)]
    pub frueher_moeglich: Option<Date>,
    #[serde(default)]
    pub beendet_am: Option<Date>,
}

const fn default_frist() -> i32 {
    1
}

const MSV_COLS: &str = "id, tenant, melo_id, msb_mp_id, customer_id, vertragsbeginn,
     kuendigungsfrist_monate, kuendigung_zum, kuendigung_eingang,
     frueher_moeglich, beendet_am";

/// The contract this MSB held at a Messlokation **as of `at`**, if any.
///
/// `Ok(None)` is „no contract" — the `ZC9` case. A storage failure is an `Err`
/// and must never be read as absence: answering `ZC9` because a lookup failed
/// refuses a lawful Kündigung and keeps the customer bound.
///
/// The same MSB may hold successive contracts at one Messlokation, since an MSB
/// that leaves and returns is an ordinary MSB-Wechsel each way. The one that
/// answers is therefore the latest to have **begun** by `at` — an already ended
/// term included, because `E_0200` tells `Z29` („bereits beendet") apart from
/// `ZC9`. What the bound excludes is a term recorded in advance: without it a
/// contract starting next year outranks the running one the moment it is
/// written.
///
/// # Errors
///
/// Propagates storage errors.
pub async fn find_messstellenvertrag(
    pool: &PgPool,
    tenant: &str,
    melo_id: &str,
    msb_mp_id: &str,
    at: Date,
) -> Result<Option<MessstellenvertragRow>> {
    let sql = format!(
        "SELECT {MSV_COLS} FROM messstellenvertraege
         WHERE tenant = $1 AND melo_id = $2 AND msb_mp_id = $3
           AND vertragsbeginn <= $4
         ORDER BY vertragsbeginn DESC LIMIT 1"
    );
    Ok(
        sqlx::query_as::<_, MessstellenvertragRow>(mako_service::sql::dynamic(sql))
            .bind(tenant)
            .bind(melo_id)
            .bind(msb_mp_id)
            .bind(at)
            .fetch_optional(pool)
            .await?,
    )
}

/// Create or replace the contract instance beginning on `input.vertragsbeginn`.
///
/// A contract instance is identified by its start date, not by the MSB alone:
/// the same MSB may hold successive contracts at one Messlokation, and writing
/// the later one must not overwrite the record of the earlier. `msv_instance`
/// makes the start date the conflict target, so a `PUT` repeating a term it has
/// already written updates it and a `PUT` stating a new term inserts one.
///
/// A new term that *overlaps* a stored one is what `msv_no_overlap` refuses —
/// two simultaneously live contracts would let the `E_0200` answer depend on
/// row order — and the handler turns that into a `409`.
///
/// Returns None for an unavailable customer or a change of owner within a term.
///
/// # Errors
///
/// Propagates storage errors, including the exclusion violation.
#[must_use = "check the contract owner before acknowledging the write"]
pub async fn upsert_messstellenvertrag(
    pool: &PgPool,
    tenant: &str,
    melo_id: &str,
    msb_mp_id: &str,
    input: &UpsertMessstellenvertragInput,
) -> Result<Option<Uuid>> {
    let id = sqlx::query_scalar(
        r"INSERT INTO messstellenvertraege
              (tenant, melo_id, msb_mp_id, customer_id, vertragsbeginn,
               kuendigungsfrist_monate, kuendigung_zum, kuendigung_eingang,
               frueher_moeglich, beendet_am)
          SELECT $1, $2, $3, $4, $5, $6, $7, $8, $9, $10
          WHERE $4::uuid IS NULL OR EXISTS (
              SELECT 1 FROM kunden WHERE tenant=$1 AND id=$4 AND erased_at IS NULL FOR UPDATE
          )
          ON CONFLICT (tenant, melo_id, msb_mp_id, vertragsbeginn) DO UPDATE
          SET customer_id               = EXCLUDED.customer_id,
              kuendigungsfrist_monate = EXCLUDED.kuendigungsfrist_monate,
              kuendigung_zum          = EXCLUDED.kuendigung_zum,
              kuendigung_eingang      = EXCLUDED.kuendigung_eingang,
              frueher_moeglich        = EXCLUDED.frueher_moeglich,
              beendet_am              = EXCLUDED.beendet_am,
              updated_at              = now()
          WHERE messstellenvertraege.customer_id IS NOT DISTINCT FROM EXCLUDED.customer_id
          RETURNING id",
    )
    .bind(tenant)
    .bind(melo_id)
    .bind(msb_mp_id)
    .bind(input.customer_id)
    .bind(input.vertragsbeginn)
    .bind(input.kuendigungsfrist_monate)
    .bind(input.kuendigung_zum)
    .bind(input.kuendigung_eingang)
    .bind(input.frueher_moeglich)
    .bind(input.beendet_am)
    .fetch_optional(pool)
    .await?;
    Ok(id)
}

/// Record that a Kündigung has taken effect.
///
/// Called after the MSBA confirms one, so the next Kündigung on the same
/// Messlokation resolves through the Kap. 2.2.3 table (`Z34` / `Z29`) instead
/// of being confirmed a second time.
///
/// # Errors
///
/// Propagates storage errors.
pub async fn record_kuendigung(
    pool: &PgPool,
    tenant: &str,
    melo_id: &str,
    msb_mp_id: &str,
    eingang: Date,
    zum: Date,
) -> Result<bool> {
    // The Kündigung lands on the contract running when it arrived. Scoping to
    // the MSB alone would carry it across every term the pair has ever had,
    // rewriting a concluded contract's end date from an event that postdates it.
    let n = sqlx::query(
        r"UPDATE messstellenvertraege
          SET kuendigung_zum = $4, kuendigung_eingang = $5, updated_at = now()
          WHERE id = (
              SELECT id FROM messstellenvertraege
              WHERE tenant = $1 AND melo_id = $2 AND msb_mp_id = $3
                AND beendet_am IS NULL
                AND vertragsbeginn <= $5
              ORDER BY vertragsbeginn DESC
              LIMIT 1)",
    )
    .bind(tenant)
    .bind(melo_id)
    .bind(msb_mp_id)
    .bind(zum)
    .bind(eingang)
    .execute(pool)
    .await?
    .rows_affected();
    Ok(n > 0)
}

#[cfg(test)]
mod tests {
    use super::*;
    use time::Month;

    fn row(frist: i32, gekuendigt: Option<Date>, beendet: Option<Date>) -> MessstellenvertragRow {
        MessstellenvertragRow {
            id: Uuid::nil(),
            tenant: "9900357000004".to_owned(),
            melo_id: "DE000…1".to_owned(),
            msb_mp_id: "9900000000003".to_owned(),
            customer_id: None,
            vertragsbeginn: Date::from_calendar_date(2024, Month::January, 1).unwrap(),
            kuendigungsfrist_monate: frist,
            kuendigung_zum: gekuendigt,
            kuendigung_eingang: None,
            frueher_moeglich: None,
            beendet_am: beendet,
        }
    }

    #[test]
    fn the_next_admissible_date_is_the_notice_period_from_the_stichtag() {
        let d = |y, m, day| Date::from_calendar_date(y, m, day).unwrap();
        assert_eq!(
            row(3, None, None).naechstmoeglich(d(2026, Month::March, 15), false),
            Some(d(2026, Month::June, 15)),
            "a business customer keeps the contractual three months"
        );
    }

    /// § 309 Nr. 9 lit. c BGB caps a consumer's notice at one month. The clause
    /// is void, not the contract, so the stored period is capped rather than
    /// rejected.
    #[test]
    fn a_consumers_notice_period_is_capped_at_one_month() {
        let d = |y, m, day| Date::from_calendar_date(y, m, day).unwrap();
        assert_eq!(
            row(3, None, None).naechstmoeglich(d(2026, Month::March, 15), true),
            Some(d(2026, Month::April, 15))
        );
    }

    /// A contract already terminated or ended has no next admissible date:
    /// `E_0200` answers `Z34` / `Z29`, which name the existing Vertragsende.
    #[test]
    fn a_terminated_contract_has_no_next_date() {
        let d = |y, m, day| Date::from_calendar_date(y, m, day).unwrap();
        let stichtag = d(2026, Month::March, 15);
        assert_eq!(
            row(1, Some(d(2026, Month::August, 1)), None).naechstmoeglich(stichtag, false),
            None
        );
        assert_eq!(
            row(1, None, Some(d(2026, Month::February, 1))).naechstmoeglich(stichtag, false),
            None
        );
    }
}
