//! PostgreSQL repository implementations for `processd`.

/// The processd schema deployed by the runner and exercised by its PostgreSQL suites.
pub static MIGRATOR: sqlx::migrate::Migrator = sqlx::migrate!("./migrations");

pub mod abmeldeanfrage;
pub mod anmeldung;
pub mod approval;
// `E_0608` is an NB tree; without the NB role there is no Prüflauf to remember.
#[cfg(any(feature = "role-nb-strom", feature = "role-nb-gas"))]
pub mod neuanlage;

pub use anmeldung::PgAnmeldungRepository;
pub use approval::PgApprovalQueue;

/// Findings recorded by the Netzbetreiber for an identified Neuanlage.
#[derive(Debug, Clone, PartialEq, Eq, serde::Deserialize, serde::Serialize, utoipa::ToSchema)]
#[serde(deny_unknown_fields)]
#[expect(
    clippy::struct_excessive_bools,
    reason = "E_0608 asks independent questions"
)]
pub struct NeuanlageInspection {
    pub participates_in_market_communication: bool,
    pub first_commissioning: bool,
    pub supplier_already_assigned: bool,
    pub in_grid_area: bool,
    pub assignment_requirements_met: bool,
    /// E_0608 step 545 applies to generating locations.
    pub quarter_hour_metering: Option<bool>,
}
