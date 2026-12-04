//! Published code-list editions used by a validation registry.

use std::sync::LazyLock;

use super::model::AhbProfile;

/// A reviewed edition of an external EDI@Energy code list.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum CodeListEdition {
    /// European country codes 1.0, consolidated 30 March 2023.
    EuropeanCountries20230330,
    /// Codeliste der Artikelnummern und Artikel-ID 5.6, consolidated 30 September 2025.
    Articles5_6,
    /// Codeliste der Konfigurationen 1.3c.
    Configurations1_3c,
    /// Codeliste der Konfigurationen 1.4.
    Configurations1_4,
}

/// Editions available for validation; each AHB selects its own edition.
#[derive(Clone, Debug)]
pub struct CodeListRegistry {
    editions: Vec<CodeListEdition>,
}

impl CodeListRegistry {
    /// Make only these editions available. An empty set leaves list-dependent rules undecided.
    #[must_use]
    pub fn new(editions: impl IntoIterator<Item = CodeListEdition>) -> Self {
        Self {
            editions: editions.into_iter().collect(),
        }
    }

    /// All reviewed editions shipped with this crate.
    #[must_use]
    pub fn published() -> &'static Self {
        use CodeListEdition::{
            Articles5_6, Configurations1_3c, Configurations1_4, EuropeanCountries20230330,
        };
        static LISTS: LazyLock<CodeListRegistry> = LazyLock::new(|| {
            CodeListRegistry::new([
                EuropeanCountries20230330,
                Articles5_6,
                Configurations1_3c,
                Configurations1_4,
            ])
        });
        &LISTS
    }

    pub(super) fn contains(&self, edition: CodeListEdition) -> bool {
        self.editions.contains(&edition)
    }
}

/// A published column that a condition tests for membership.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CodeListColumn {
    /// “PLZ vorhanden” in the European country codes, version 1.0, ch. 1, pp. 3–4.
    PostalCodePresent,
}

impl CodeListColumn {
    pub(super) fn edition(self, profile: &AhbProfile) -> Option<CodeListEdition> {
        match (
            self,
            profile.message_type.as_str(),
            profile.release.as_str(),
            profile.ahb_version.as_str(),
        ) {
            (Self::PostalCodePresent, "UTILMD", "S2.1", "2.1")
            | (Self::PostalCodePresent, "UTILMD", "S2.2", "2.2")
            | (Self::PostalCodePresent, "UTILMD", "G1.1", "1.1")
            | (Self::PostalCodePresent, "UTILMD", "G1.2", "1.2")
            | (Self::PostalCodePresent, "PARTIN", "1.0f", "1.0f")
            | (Self::PostalCodePresent, "PARTIN", "1.1", "1.1")
            | (Self::PostalCodePresent, "ORDRSP", "1.4b", "1.1a")
            | (Self::PostalCodePresent, "ORDRSP", "1.4c", "1.1b") => {
                Some(CodeListEdition::EuropeanCountries20230330)
            }
            _ => None,
        }
    }

    pub(super) fn contains(self, code: &str) -> Option<bool> {
        match self {
            Self::PostalCodePresent => match code {
                "AD" | "AL" | "AT" | "BA" | "BE" | "BG" | "BY" | "CH" | "CY" | "CZ" | "DE"
                | "DK" | "EE" | "ES" | "FI" | "FO" | "FR" | "GB" | "GR" | "HR" | "HU" | "IE"
                | "IS" | "IT" | "LI" | "LT" | "LU" | "LV" | "MC" | "MT" | "NL" | "NO" | "PL"
                | "PT" | "RO" | "RS" | "RU" | "SE" | "SI" | "SK" | "SM" | "TR" | "UA" | "VA" => {
                    Some(true)
                }
                "MD" | "ME" | "MK" => Some(false),
                _ => None,
            },
        }
    }
}
