//! Scalar Wertedetails in BDEW Codeliste der Konfigurationen, chapter 6.1.

use crate::utilmd_codes::produkt;

use super::model::AhbProfile;

#[derive(Clone, Copy)]
pub(super) enum ConfigurationList {
    V1_3c,
    V1_4,
}

pub(super) enum ValueDetail {
    NoValue,
    Required(&'static [&'static str]),
}

impl ConfigurationList {
    pub(super) fn edition(self) -> super::CodeListEdition {
        match self {
            Self::V1_3c => super::CodeListEdition::Configurations1_3c,
            Self::V1_4 => super::CodeListEdition::Configurations1_4,
        }
    }

    pub(super) fn for_profile(ahb: &AhbProfile) -> Option<Self> {
        match (
            ahb.message_type.as_str(),
            ahb.release.as_str(),
            ahb.ahb_version.as_str(),
        ) {
            ("UTILMD", "S2.1", "2.1") => Some(Self::V1_3c),
            ("UTILMD", "S2.2", "2.2") => Some(Self::V1_4),
            _ => None,
        }
    }

    /// An unreviewed combination cannot decide either presence or format.
    pub(super) fn value_detail(
        self,
        product: &str,
        property: Option<&str>,
        pid: u32,
    ) -> Option<ValueDetail> {
        use ValueDetail::{NoValue, Required};
        // BDEW Codeliste der Konfigurationen, ch. 6.1: 1.3c pp. 46–52 and 1.4 pp. 45–55.
        match (product, pid) {
            (produkt::BILANZKREIS, 55001 | 55077 | 55600 | 55601 | 55014 | 55608) => {
                Some(Required(&["970"]))
            }
            (produkt::TRANCHENGROESSE, 55077 | 55601) => match property? {
                produkt::TRANCHE_PROZENTUALE_AUFTEILUNG => Some(Required(&["914", "930", "955"])),
                produkt::TRANCHE_AUFTEILUNGSFAKTOR => Some(NoValue),
                produkt::TRANCHE_AUFTEILUNG_TR if matches!(self, Self::V1_4) => {
                    Some(Required(&["922"]))
                }
                _ => None,
            },
            ("9991000002397", 55001 | 55077 | 55600 | 55601) => Some(Required(&["909", "937"])),
            ("9991000003254" | "9991000003262", 55001 | 55077 | 55600 | 55601)
                if matches!(self, Self::V1_4) =>
            {
                Some(Required(&["909", "937"]))
            }
            ("9991000002008" | "9991000002074", 55001 | 55077 | 55600 | 55601)
            | (
                "9991000002016" | "9991000002024" | "9991000002032" | "9991000002040"
                | "9991000002058" | "9991000002727" | "9991000002735" | "9991000002743"
                | "9991000002751" | "9991000002777",
                55001 | 55600,
            )
            | ("9991000002066" | "9991000002404", 55077 | 55601)
            | ("9991000002769", 55001) => Some(NoValue),
            ("9991000003270", 55001 | 55077 | 55600 | 55601)
            | (
                "9991000003311" | "9991000003361" | "9991000003436" | "9991000003478"
                | "9991000003494",
                55001 | 55600,
            ) if matches!(self, Self::V1_4) => Some(NoValue),
            _ => None,
        }
    }
}
