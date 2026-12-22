//! The NB's walk over the prioritised Produktpakete of an Anmeldung.
//!
//! UTILMD AHB Strom 2.2 Kap. 5.3 (S. 10–11): the NB takes the Pakete in the
//! order of their `CAV` Priorisierung. A `Z01` Paket („vollumfänglich
//! umzusetzen") is applied only if every product in it can be, else the next
//! is taken. A `Z02` Paket („kann in Teilen umgesetzt werden") is applied „so
//! weit möglich", and the NB „führt keine Bewertung der ggf. weiteren, niedriger
//! priorisierten Produktpaket-ID durch". The Bilanzkreis is the exception to
//! „in Teilen": it „immer erfüllt sein muss".
//!
//! Codeliste der Konfigurationen 1.4 Kap. 6.1.3 adds the second unconditional
//! kind: an auszuschließendes Produkt excludes the Zuordnung „unabhängig von der
//! Umsetzungsvorgabe des Produktpakets". Which products bind regardless is the
//! caller's to say ([`PaketZurPruefung::immer`]); this crate does not read the
//! wire.

/// `CCI+Z65` DE 4051 — how much of a Paket the NB must honour.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Umsetzungsvorgabe {
    /// `Z01` — every product, or the Paket is not taken.
    Vollumfaenglich,
    /// `Z02` — as far as possible, and the walk ends here.
    InTeilen,
}

/// One Paket as the NB evaluates it, in priority order.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PaketZurPruefung<P> {
    /// `SEQ` DE 1050 — the Produktpaket-ID.
    pub paket_id: u32,
    /// The Umsetzungsgradvorgabe.
    pub umsetzung: Umsetzungsvorgabe,
    /// Products that bind whatever the Umsetzungsvorgabe: the Bilanzkreis
    /// and every auszuschließendes Produkt (Kap. 6.1.3).
    pub immer: Vec<P>,
    /// Products the Umsetzungsvorgabe governs: the Voraussetzungen of Kap.
    /// 6.1.2 and the Erwartungen of Kap. 6.1.4.
    pub nach_vorgabe: Vec<P>,
}

/// What the walk decided.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PaketEntscheidung<'a, P> {
    /// The Paket the NB applies, with the products it applies and those it
    /// cannot (empty unless the Paket is `Z02`).
    Umgesetzt {
        /// The Produktpaket-ID applied.
        paket_id: u32,
        /// The products the NB applies.
        umgesetzt: Vec<&'a P>,
        /// The `Z02` products it cannot apply.
        nicht_umgesetzt: Vec<&'a P>,
    },
    /// No Paket can be applied: the Zuordnung is not possible as requested.
    KeinPaket,
}

/// Walk `pakete` — already in priority order — and decide which one the NB
/// applies; `umsetzbar` says whether one product can be applied at the
/// Marktlokation from the Zuordnungsbeginn.
#[must_use]
pub fn waehle_produktpaket<P>(
    pakete: &[PaketZurPruefung<P>],
    umsetzbar: impl Fn(&P) -> bool,
) -> PaketEntscheidung<'_, P> {
    for paket in pakete {
        let immer_erfuellt = paket.immer.iter().all(&umsetzbar);
        match paket.umsetzung {
            Umsetzungsvorgabe::Vollumfaenglich => {
                if immer_erfuellt && paket.nach_vorgabe.iter().all(&umsetzbar) {
                    return PaketEntscheidung::Umgesetzt {
                        paket_id: paket.paket_id,
                        umgesetzt: paket.immer.iter().chain(&paket.nach_vorgabe).collect(),
                        nicht_umgesetzt: Vec::new(),
                    };
                }
            }
            // The AHB ends the walk at the first `Z02` Paket that comes up,
            // so one whose binding products fail leaves nothing to fall back to.
            Umsetzungsvorgabe::InTeilen => {
                if !immer_erfuellt {
                    return PaketEntscheidung::KeinPaket;
                }
                let (ja, nein): (Vec<&P>, Vec<&P>) =
                    paket.nach_vorgabe.iter().partition(|p| umsetzbar(p));
                return PaketEntscheidung::Umgesetzt {
                    paket_id: paket.paket_id,
                    umgesetzt: paket.immer.iter().chain(ja).collect(),
                    nicht_umgesetzt: nein,
                };
            }
        }
    }
    PaketEntscheidung::KeinPaket
}

#[cfg(test)]
mod tests {
    use super::*;

    fn paket(
        id: u32,
        umsetzung: Umsetzungsvorgabe,
        nach_vorgabe: &[&'static str],
    ) -> PaketZurPruefung<&'static str> {
        PaketZurPruefung {
            paket_id: id,
            umsetzung,
            immer: vec!["bilanzkreis"],
            nach_vorgabe: nach_vorgabe.to_vec(),
        }
    }

    #[test]
    fn a_z01_paket_with_one_missing_product_yields_to_the_next() {
        let pakete = [
            paket(1, Umsetzungsvorgabe::Vollumfaenglich, &["ims", "kraft"]),
            paket(2, Umsetzungsvorgabe::Vollumfaenglich, &["kraft"]),
        ];
        let d = waehle_produktpaket(&pakete, |p| *p != "ims");
        assert!(matches!(
            d,
            PaketEntscheidung::Umgesetzt { paket_id: 2, .. }
        ));
    }

    #[test]
    fn a_z02_paket_applies_what_it_can_and_ends_the_walk() {
        let pakete = [
            paket(1, Umsetzungsvorgabe::InTeilen, &["ims", "kraft"]),
            paket(2, Umsetzungsvorgabe::Vollumfaenglich, &["kraft"]),
        ];
        let d = waehle_produktpaket(&pakete, |p| *p != "ims");
        assert_eq!(
            d,
            PaketEntscheidung::Umgesetzt {
                paket_id: 1,
                umgesetzt: vec![&"bilanzkreis", &"kraft"],
                nicht_umgesetzt: vec![&"ims"],
            }
        );
    }

    #[test]
    fn the_bilanzkreis_binds_even_in_teilen() {
        let pakete = [
            paket(1, Umsetzungsvorgabe::InTeilen, &["kraft"]),
            paket(2, Umsetzungsvorgabe::Vollumfaenglich, &[]),
        ];
        let d = waehle_produktpaket(&pakete, |p| *p != "bilanzkreis");
        assert_eq!(d, PaketEntscheidung::KeinPaket);
    }
}
