//! Decision trees for list corrections by issuing role and order type.

use super::codes;

/// Which MaBiS list is being reconciled.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ListenTyp {
    /// 55065/55066 — Lieferantenclearingliste (NB ↔ LF, ÜNB ↔ LF).
    Lieferantenclearingliste,
    /// 55195/55196 — Bilanzierungsgebietsclearingliste (ÜNB ↔ NB).
    Bilanzierungsgebietsclearingliste,
    /// 55201/55202 — Lieferantenausfallarbeitsclearingliste (NB ↔ LF).
    LfAacl,
    /// 55223/55224 — Deltazeitreihenübertrag-Liste (ÜNB ↔ NB).
    DzuListe,
}

/// How the list was ordered — the second axis EBD 4.3 selects a tree on.
///
/// The Lieferant's 17202 / 17210 orders a list either once or as an
/// Abonnement, and the list echoes that order in `SG1 RFF+AAV` („Angabe des
/// BGM DE1004 aus der ORDERS", UTILMD AHB Strom 2.2 Kap. 13.2, S. 841).
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Anforderungsart {
    /// A single list for one Bilanzierungsmonat („Einzelanforderung").
    Einzelanforderung,
    /// A list delivered under a running Abonnement („gültige Abonnierung").
    Abonnement,
}

impl Anforderungsart {
    /// Parse the REST spelling (`einzelanforderung` / `abonnement`).
    #[must_use]
    pub fn parse(s: &str) -> Option<Self> {
        match s {
            "einzelanforderung" => Some(Self::Einzelanforderung),
            "abonnement" => Some(Self::Abonnement),
            _ => None,
        }
    }
}

/// The trees a distributor's list is answered from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Baeume {
    /// One tree whatever the order (`E_0070`, the DZÜ-Liste).
    Einer(&'static str),
    /// One tree per [`Anforderungsart`].
    JeAnforderung {
        /// The tree for an Einzelanforderung.
        einzelanforderung: &'static str,
        /// The tree for a list under a valid Abonnement.
        abonnement: &'static str,
    },
}

impl Baeume {
    /// The tree for `art`; `None` when two trees exist and `art` is unknown.
    #[must_use]
    pub fn waehle(self, art: Option<Anforderungsart>) -> Option<&'static str> {
        match (self, art) {
            (Self::Einer(ebd), _) => Some(ebd),
            (
                Self::JeAnforderung {
                    einzelanforderung, ..
                },
                Some(Anforderungsart::Einzelanforderung),
            ) => Some(einzelanforderung),
            (Self::JeAnforderung { abonnement, .. }, Some(Anforderungsart::Abonnement)) => {
                Some(abonnement)
            }
            (Self::JeAnforderung { .. }, None) => None,
        }
    }

    /// Every tree this entry names.
    #[must_use]
    pub fn alle(self) -> Vec<&'static str> {
        match self {
            Self::Einer(ebd) => vec![ebd],
            Self::JeAnforderung {
                einzelanforderung,
                abonnement,
            } => vec![einzelanforderung, abonnement],
        }
    }
}

/// One row of the Liste → Antwort table.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ListenFamilie {
    /// Inbound list Prüfidentifikator.
    pub liste: u32,
    /// Outbound Korrekturliste / Prüfmitteilung Prüfidentifikator.
    pub antwort: u32,
    /// Which list this row describes.
    pub typ: ListenTyp,
    /// Market roles that may distribute the list, each with the trees the
    /// answering party runs to build its reply.
    ///
    /// More than one entry means the same PID pair is used on two axes with
    /// **different** answer code spaces — 55066 uses separate trees for NB and ÜNB lists.
    pub sender_ebd: &'static [(&'static str, Baeume)],
    /// Market role that reconciles it and returns the corrections.
    pub empfaenger_rolle: &'static str,
}

impl ListenFamilie {
    /// The trees the answering party runs when `sender_rolle` distributed the
    /// list, or `None` for a role this list is never sent by.
    #[must_use]
    pub fn baeume(&self, sender_rolle: &str) -> Option<Baeume> {
        self.sender_ebd
            .iter()
            .find(|(r, _)| *r == sender_rolle)
            .map(|(_, b)| *b)
    }

    /// The EBD the answering party runs when `sender_rolle` distributed the
    /// list ordered as `art`.
    ///
    /// Returns `None` for a role this list is never sent by, and for a family
    /// with one tree per Anforderungsart when `art` is unknown — answering out
    /// of the wrong tree would produce a code that means something else there.
    #[must_use]
    pub fn antwort_ebd(
        &self,
        sender_rolle: &str,
        art: Option<Anforderungsart>,
    ) -> Option<&'static str> {
        self.baeume(sender_rolle)?.waehle(art)
    }

    /// Every role that may distribute this list.
    pub fn sender_rollen(&self) -> impl Iterator<Item = &'static str> + '_ {
        self.sender_ebd.iter().map(|(r, _)| *r)
    }
}

/// The MaBiS list/correction pairs and their decision trees.
pub const LISTEN_FAMILIEN: &[ListenFamilie] = &[
    ListenFamilie {
        liste: 55065,
        antwort: 55066,
        typ: ListenTyp::Lieferantenclearingliste,
        // One PID pair, two axes, four disjoint EBD code spaces.
        sender_ebd: &[
            (
                "NB",
                Baeume::JeAnforderung {
                    einzelanforderung: codes::EBD_LF_CL_CLEARING,
                    abonnement: codes::EBD_LF_CL_FOLGEABO,
                },
            ),
            (
                "ÜNB",
                Baeume::JeAnforderung {
                    einzelanforderung: codes::EBD_LF_CL_EINZEL,
                    abonnement: codes::EBD_LF_CL_ERSTABO,
                },
            ),
        ],
        empfaenger_rolle: "LF",
    },
    ListenFamilie {
        liste: 55195,
        antwort: 55196,
        typ: ListenTyp::Bilanzierungsgebietsclearingliste,
        sender_ebd: &[(
            "ÜNB",
            Baeume::JeAnforderung {
                einzelanforderung: codes::EBD_BG_CL_EINZEL,
                abonnement: codes::EBD_BG_CL_ABO,
            },
        )],
        empfaenger_rolle: "NB",
    },
    ListenFamilie {
        liste: 55201,
        antwort: 55202,
        typ: ListenTyp::LfAacl,
        sender_ebd: &[(
            "NB",
            Baeume::JeAnforderung {
                einzelanforderung: codes::EBD_LF_AACL_EINZEL,
                abonnement: codes::EBD_LF_AACL,
            },
        )],
        empfaenger_rolle: "LF",
    },
    ListenFamilie {
        liste: 55223,
        antwort: 55224,
        typ: ListenTyp::DzuListe,
        sender_ebd: &[("ÜNB", Baeume::Einer(codes::EBD_DZUE_LISTE))],
        empfaenger_rolle: "NB",
    },
];
