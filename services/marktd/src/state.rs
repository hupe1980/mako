//! The router state every core handler receives.

use crate::pg::{PgCorrelationIndex, PgMaloRepository, PgMeloRepository, PgPartnerRepository};

/// The repositories and identity behind the core routes, passed to handlers as
/// `State<Arc<AppState>>`.
///
/// Concrete: marktd has one instantiation, the PostgreSQL repositories, and
/// every repository is exercised against real PostgreSQL rather than a test
/// double.
#[derive(Clone)]
pub struct AppState {
    /// MaLo master data.
    pub malo_repo: PgMaloRepository,
    /// MeLo master data.
    pub melo_repo: PgMeloRepository,
    /// Process correlation index.
    pub correlation_index: PgCorrelationIndex,
    /// Market partners.
    pub partner_repo: PgPartnerRepository,
    /// Data-isolation key for this deployment.
    pub tenant: String,
}
