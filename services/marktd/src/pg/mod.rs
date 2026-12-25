//! PostgreSQL repository implementations for `marktd`.
//!
//! Each `Pg*` struct is a thin `PgPool` wrapper.  The pool is `Clone + Send + Sync`
//! and can be passed to axum `State<Arc<AppState>>` without extra `Arc` wrapping.

use mako_markt::error::MdmError;
pub mod paket_assignment;
use sqlx::{Row, postgres::PgRow};

/// Read a TEXT identifier column into its typed form.
///
/// The column is bound as the identifier's string (`id.as_ref()`) and read
/// back through its `FromStr`, so the identifier's own validator decides what
/// is a MaLo-ID — no database driver needs to know the type. A stored value
/// that does not parse panics, as [`Row::get`] does on a decode failure: the
/// rows are marktd's own, written through the same type.
pub(crate) fn id<T>(r: &PgRow, column: &str) -> T
where
    T: std::str::FromStr,
    T::Err: std::fmt::Display,
{
    let raw: String = r.get(column);
    raw.parse()
        .unwrap_or_else(|e| panic!("column {column:?} holds {raw:?}, not an identifier: {e}"))
}

/// [`id`] for a nullable column.
pub(crate) fn opt_id<T>(r: &PgRow, column: &str) -> Option<T>
where
    T: std::str::FromStr,
    T::Err: std::fmt::Display,
{
    let raw: Option<String> = r.get(column);
    raw.map(|raw| {
        raw.parse()
            .unwrap_or_else(|e| panic!("column {column:?} holds {raw:?}, not an identifier: {e}"))
    })
}

/// PostgreSQL `exclusion_violation`.
///
/// The code an `EXCLUDE USING gist` constraint raises. `0001_initial.sql`
/// declares eight of them — `rollenzuordnungen_no_overlap`,
/// `melo_msb_no_overlap`, `nb_contracts_no_overlap` and the five
/// `preisblaetter*_no_overlap` — and every one of them states the same thing:
/// no two rows for the same party may claim the same day. Not `23514`: a check
/// constraint and an exclusion constraint are different codes, and mapping only
/// the former left every overlap answering `500`.
const EXCLUSION_VIOLATION: &str = "23P01";

/// PostgreSQL `foreign_key_violation`.
///
/// A row referencing a parent that is not there: an MSB assigned to a
/// Messlokation nobody has created, a Lokationszuordnung naming a MaLo the
/// tenant does not hold. That is the caller naming the wrong id, not an outage
/// — and answering `500` with the constraint name both misleads them and leaks
/// the schema.
const FOREIGN_KEY_VIOLATION: &str = "23503";

/// PostgreSQL `check_violation`.
///
/// Column bounds — the `prozent` range on `lf_zuordnung`, the GPKE Teil 1
/// Tranchen bound — and the conservation trigger, which raises with this
/// `ERRCODE` on purpose.
const CHECK_VIOLATION: &str = "23514";

/// Map a failed write onto the caller's error.
///
/// Both codes state something about the *request*, not about the database: a
/// share outside „> 0 % und < 100 %", a Marktlokation split beyond the whole, a
/// price sheet whose validity window overlaps the one already stored, a
/// backdated MSB assignment that would leave two Messstellenbetreiber valid on
/// the same day, a Messlokation-ID that names nothing. None of them is an
/// outage, and answering `500` tells the caller the server broke when what it
/// needs to hear is which of its own values to change.
///
/// Matched on the SQLSTATE rather than on a constraint name, so a constraint
/// added to the schema is classified correctly without being listed here — the
/// failure mode of a name list is that the newest rule is the one it misses.
///
/// Anything else stays [`MdmError::Internal`]: a connection reset or a syntax
/// error is not the caller's to fix.
pub fn write_error(e: sqlx::Error) -> MdmError {
    let sqlx::Error::Database(db) = &e else {
        return MdmError::Internal(e.to_string());
    };
    match db.code().as_deref() {
        Some(EXCLUSION_VIOLATION) => MdmError::Unprocessable {
            reason: format!(
                "{}: the row's [valid_from, valid_to) window overlaps one already stored. \
                 Close the existing row at the new start date, or move valid_from.",
                db.message()
            ),
        },
        Some(CHECK_VIOLATION) => MdmError::Unprocessable {
            reason: db.message().to_owned(),
        },
        Some(FOREIGN_KEY_VIOLATION) => MdmError::Unprocessable {
            reason: format!(
                "the row references a record that does not exist ({}). Create the referenced \
                 Lokation first — an MSB is assigned to a Messlokation, and a \
                 Lokationszuordnung joins two that are already stored.",
                db.constraint().unwrap_or("foreign key"),
            ),
        },
        _ => MdmError::Internal(e.to_string()),
    }
}

pub mod bilanzierung;
pub mod correlation;
pub mod device;
pub mod einwilligung;
pub mod grundversorger;
pub mod lokationsbuendel;
pub mod lokationszuordnung;
pub mod mabis_zp;
pub mod malo;
pub mod malo_grid;
pub mod melo;
pub mod melo_msb;
pub mod mmma_preise;
pub mod msb_rahmenvertrag;
pub mod nb_contract;
pub mod nb_energiemix;
pub mod nelo;
pub mod netzzugang;
pub mod partner;
pub mod preisblatt;
pub mod pricat;
pub mod referenzreihen;
pub mod tranche;
pub mod utilmd_stammdaten;
pub mod versorgung;
pub mod zaehler_register;
pub mod zuordnungsermaechtigung;
pub mod zustaendigkeit;

pub use bilanzierung::PgBilanzierungRepository;
pub use correlation::PgCorrelationIndex;
pub use device::PgDeviceRepository;
pub use device::PgSteuerbareRessourceRepository;
pub use device::PgTechnischeRessourceRepository;
pub use einwilligung::PgEinwilligungRepository;
pub use grundversorger::PgGrundversorgerRepository;
pub use lokationsbuendel::PgLokationsbuendelRepository;
pub use lokationszuordnung::PgLokationszuordnungRepository;
pub use mabis_zp::PgMabisZpRepository;
pub use malo::PgMaloRepository;
pub use malo_grid::PgMaloGridRepository;
pub use melo::PgMeloRepository;
pub use melo_msb::{MsbDetails, PgMeloMsbRepository};
pub use mmma_preise::PgMmmPreisStromRepository;
pub use mmma_preise::PgMmmaPreisGasRepository;
pub use msb_rahmenvertrag::PgMsbRahmenvertragRepository;
pub use nb_contract::PgNbContractRepository;
pub use nb_energiemix::PgNbEnergiemixRepository;
pub use nelo::PgNeLoRepository;
pub use netzzugang::PgNetzzugangRepository;
pub use partner::PgPartnerRepository;
pub use preisblatt::PgPreisblattDienstleistungRepository;
pub use preisblatt::PgPreisblattHardwareRepository;
pub use preisblatt::PgPreisblattKaRepository;
pub use preisblatt::PgPreisblattMessungRepository;
pub use preisblatt::PgPreisblattRepository;
pub use pricat::PgPriCatRepository;
pub use tranche::PgTrancheRepository;
pub use utilmd_stammdaten::PgUtilmdStammdatenRepository;
pub use versorgung::PgVersorgungsStatusRepository;
pub use zaehler_register::PgZaehlzeitRepository;
pub use zuordnungsermaechtigung::PgZuordnungsermaechtigungRepository;

pub(crate) mod formula;
