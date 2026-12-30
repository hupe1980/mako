//! Zeitreihentypen a Bilanzkreissummenzeitreihe of Marktlokationen is filed
//! under (Codeliste der Zeitreihentypen 1.1d Kap. 2, S. 3–4).
//!
//! The Zeitreihentyp (ZRT) is one of the three attributes that make a BK-SZR
//! (BK6-24-174 Anlage 3 Tabelle 1, S. 8: „BG, BK, ZRT"), and it decides the
//! energy direction and so the OBIS-Kennzahl of the MSCONS 13003.
//!
//! [`MaloZeitreihentyp`] holds the six codes that sum Marktlokationen. The
//! others are out on purpose: `NZR` is an exchange between Bilanzierungsgebiete,
//! `DBA` and `VZR` are computed per Bilanzierungsgebiet, and the EE codes of
//! Kap. 4.1 have no value in BO4E's `Zeitreihentyp`, so no master data can
//! state one.

/// Zeitreihentyp of a series summed from Marktlokationen.
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, serde::Serialize, serde::Deserialize,
)]
#[serde(rename_all = "UPPERCASE")]
pub enum MaloZeitreihentyp {
    /// Lastgangsumme — ¼-h metered load.
    Lgs,
    /// Standardlastprofilsumme.
    Sls,
    /// Tagesparameterabhängige Lastprofilsumme.
    Tls,
    /// Einspeisegangsumme — ¼-h metered feed-in.
    Egs,
    /// Standardeinspeiseprofilsumme.
    Ses,
    /// Tagesparameterabhängige Einspeiseprofilsumme.
    Tes,
}

/// Which way the energy of a series flows, seen from the Marktlokation.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Energierichtung {
    /// Drawn from the grid.
    Entnahme,
    /// Fed into the grid.
    Einspeisung,
}

impl MaloZeitreihentyp {
    /// Every code, in the order of the Codeliste's directions.
    pub const ALL: [Self; 6] = [
        Self::Lgs,
        Self::Sls,
        Self::Tls,
        Self::Egs,
        Self::Ses,
        Self::Tes,
    ];

    /// The Codeliste's code.
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Lgs => "LGS",
            Self::Sls => "SLS",
            Self::Tls => "TLS",
            Self::Egs => "EGS",
            Self::Ses => "SES",
            Self::Tes => "TES",
        }
    }

    /// The type `code` names, or `None`. BO4E's `SLS_TLS` and `SES_TES` name
    /// two types at once and are therefore not one.
    #[must_use]
    pub fn from_code(code: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|z| z.as_str() == code)
    }

    /// Whether the series sums Entnahme or Einspeisung.
    #[must_use]
    pub fn energierichtung(self) -> Energierichtung {
        match self {
            Self::Lgs | Self::Sls | Self::Tls => Energierichtung::Entnahme,
            Self::Egs | Self::Ses | Self::Tes => Energierichtung::Einspeisung,
        }
    }

    /// The OBIS-Kennzahl of the MSCONS 13003 (`SG9 PIA+5`): the two Kennzahlen
    /// the Codeliste der OBIS-Kennzahlen und Medien 2.5c Kap. 3.2 (S. 12)
    /// marks for that Prüfidentifikator.
    #[must_use]
    pub fn obis_kennzahl(self) -> &'static str {
        match self.energierichtung() {
            Energierichtung::Entnahme => "1-1:1.29.0",
            Energierichtung::Einspeisung => "1-1:2.29.0",
        }
    }

    /// `true` where the energy of a Marktlokation is its profile scaled by the
    /// Jahresverbrauchsprognose, not its meter values (BK6-24-174 Anlage 3
    /// Kap. 6.1.1, S. 60–61).
    #[must_use]
    pub fn ist_profilbasiert(self) -> bool {
        !matches!(self, Self::Lgs | Self::Egs)
    }
}

impl std::fmt::Display for MaloZeitreihentyp {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_str())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A load series filed under the feed-in Kennzahl settles the Bilanzkreis
    /// with the opposite sign.
    #[test]
    fn the_obis_kennzahl_follows_the_direction() {
        for (code, obis) in [
            ("LGS", "1-1:1.29.0"),
            ("SLS", "1-1:1.29.0"),
            ("TLS", "1-1:1.29.0"),
            ("EGS", "1-1:2.29.0"),
            ("SES", "1-1:2.29.0"),
            ("TES", "1-1:2.29.0"),
        ] {
            let zrt = MaloZeitreihentyp::from_code(code).expect("a published code");
            assert_eq!(zrt.obis_kennzahl(), obis, "{code}");
            assert_eq!(zrt.as_str(), code);
            assert_eq!(serde_json::to_value(zrt).unwrap(), code);
        }
    }

    /// A combined or foreign code is no type of one series.
    #[test]
    fn a_code_that_is_not_one_malo_series_is_refused() {
        for code in ["SLS_TLS", "SES_TES", "NZR", "DBA", "VZR", "lgs", ""] {
            assert_eq!(MaloZeitreihentyp::from_code(code), None, "{code}");
        }
    }

    #[test]
    fn only_the_metered_series_take_meter_values() {
        let metered: Vec<_> = MaloZeitreihentyp::ALL
            .into_iter()
            .filter(|z| !z.ist_profilbasiert())
            .map(MaloZeitreihentyp::as_str)
            .collect();
        assert_eq!(metered, ["LGS", "EGS"]);
    }
}
