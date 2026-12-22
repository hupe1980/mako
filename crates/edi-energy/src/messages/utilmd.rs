use edifact::{
    EdifactDeserialize, EdifactSerialize, EventEmitter, OwnedSegment, ProfileRulePack,
    ValidationIssue, ValidationSeverity,
};

use crate::{
    MessageType,
    messages::{
        core::MessageCore,
        segments::{
            Bgm, Cav, Cci, Dtm, Ftx, Ide, Loc, Nad, Pia, Rff, Seq, Sts, collect_dtm, find_bgm,
            find_nad, try_deserialize,
        },
    },
};

// ── Segment group types ───────────────────────────────────────────────────────

/// A header-section reference group (UTILMD SG1: RFF + optional DTM).
///
/// Carries the Pruefidentifikator reference and similar header references.
#[derive(Debug, Clone)]
#[non_exhaustive]
pub struct UtilmdReference {
    /// RFF — reference qualifier and identifier.
    pub rff: Rff,
    /// DTM — validity date / version for this reference (optional).
    pub dtm: Vec<Dtm>,
}

/// A per-metering-point transaction group (UTILMD SG4: IDE + nested segments).
///
/// Each instance represents one grid-connection or metering-point process
/// (e.g. supplier switch, deregistration) within the message.
#[derive(Debug, Clone)]
#[non_exhaustive]
pub struct UtilmdTransaction {
    /// IDE — `24` Vorgang (or `Z01` Liste) plus the **Vorgangsnummer**.
    ///
    /// Not a location: read the Marktlokation from
    /// [`marktlokation()`](Self::marktlokation).
    pub ide: Ide,
    /// DTM — date/time segments scoped to this Vorgang.
    pub dtm: Vec<Dtm>,
    /// SG5 LOC — every Lokation this Vorgang names, in wire order.
    pub locations: Vec<Loc>,
    /// SG6 RFF — references related to this Vorgang (e.g. Vorgangsnummer der
    /// Anfragenachricht).
    pub references: Vec<Rff>,
    /// STS — `7` Transaktionsgrund and `E01` Status der Antwort, raw.
    pub sts: Vec<Sts>,
    /// FTX — free-text remarks scoped to this Vorgang.
    pub ftx: Vec<Ftx>,
    /// `STS+7` parsed across its repeated `C556` composites.
    transaktionsgrund: Option<crate::utilmd_codes::Transaktionsgrund>,
    /// `STS+E01` parsed with its DE 1131 EBD reference.
    antwort: Option<crate::utilmd_codes::AntwortStatus>,
    /// SG12 `NAD` — the parties this Vorgang names beyond the message header:
    /// `Z09` „Kunde des LF", `VY` the Neulieferant, `Z04`/`Z05` addresses.
    pub parties: Vec<UtilmdParty>,
    /// SG8 `SEQ` groups, each with the `SG10 CCI`/`CAV` Merkmale under it.
    ///
    /// The Anmeldung einer Zuordnung des LFN carries its **Bilanzkreis** here
    /// (`SEQ+Z79` / `PIA+5+9991000002082:Z11` / `CAV+ZV4`), and the AHB makes
    /// the group Muss on 55001, 55077, 55600, 55601, 55014 and 55608. Reading
    /// it is what lets a receiver check the Bilanzkreis at all.
    pub sequences: Vec<UtilmdSequence>,
}

/// One `SG12 NAD` of a Vorgang, with the full `C080` name composite.
///
/// [`Nad::party_name`] reads only the first of `C080`'s five interchangeable
/// DE 3036 components. A „Kunde des LF" under Namensformat `Z01` is split
/// across them — Nachname, Vorname, … — so a comparison against a contract
/// holder needs all of them.
#[derive(Debug, Clone)]
#[non_exhaustive]
pub struct UtilmdParty {
    /// The typed `NAD`, including DE 3035 and the DE 3045 Namensformat.
    pub nad: Nad,
    /// Every non-empty DE 3036 of `C080`, in wire order.
    pub name_parts: Vec<String>,
}

impl UtilmdParty {
    /// The name components joined with a single space, or `None` when the
    /// segment carried none.
    #[must_use]
    pub fn name(&self) -> Option<String> {
        (!self.name_parts.is_empty()).then(|| self.name_parts.join(" "))
    }
}

/// One SG8 `SEQ` group of a Vorgang, with the `SG10` Merkmale nested under it.
#[derive(Debug, Clone)]
#[non_exhaustive]
pub struct UtilmdSequence {
    /// `SEQ` — DE 1229 (`Z79` Produktpaket, `ZH0` Priorisierung, …) and the
    /// Folgenummer.
    pub seq: Seq,
    /// SG8 `PIA+5` — the products of this Produktpaket, each with the `SG10`
    /// Merkmale that follow it.
    pub products: Vec<UtilmdProduct>,
    /// SG8 `RFF` — references scoped to this group.
    pub references: Vec<Rff>,
    /// SG9/SG10 `QTY` — quantities scoped to this group.
    pub quantities: Vec<crate::messages::segments::Qty>,
    /// SG10 `CCI` with the `CAV` values that follow each one, in wire order.
    pub characteristics: Vec<UtilmdCharacteristic>,
}

/// One `SG8 PIA+5` product of a Produktpaket.
///
/// A Produktpaket carries several products — a Geschäftsvorfall 3 Anmeldung has
/// the Bilanzkreis *and* the Tranchengröße in the same package — and each is
/// followed by its own `CCI+Z66` / `CAV+ZH9` / `CAV+ZV4` block. Reading a value
/// off the group as a whole would answer with whichever product happened to be
/// emitted first, so the block boundary is recorded here.
#[derive(Debug, Clone)]
#[non_exhaustive]
pub struct UtilmdProduct {
    /// The `PIA+5` segment. DE 7140 is the Produkt-Code.
    pub pia: Pia,
    /// Where this product's `SG10` block starts in the group's
    /// `characteristics`; it runs to the next product's start.
    first_characteristic: usize,
}

impl UtilmdProduct {
    /// The Produkt-Code, `PIA` DE 7140.
    #[must_use]
    pub fn produkt_code(&self) -> Option<&str> {
        self.pia.item_number.as_deref()
    }
}

/// One `SG10` Merkmal: a `CCI` and every `CAV` that follows it.
#[derive(Debug, Clone)]
#[non_exhaustive]
pub struct UtilmdCharacteristic {
    /// `CCI` — DE 7059 Klassentyp, DE 7037 Merkmal, DE 4051 Relevanz.
    pub cci: Cci,
    /// The `CAV` values belonging to this `CCI`.
    pub values: Vec<Cav>,
}

impl UtilmdSequence {
    /// The value of the first `CAV` whose DE 7111 matches, across every `CCI`
    /// in this group.
    ///
    /// Group-wide: on a Produktpaket with more than one product this answers
    /// with whichever came first on the wire. Use [`Self::product_value`] where
    /// the value belongs to a named Produkt-Code.
    #[must_use]
    pub fn value(&self, code: &str) -> Option<&str> {
        self.characteristics
            .iter()
            .flat_map(|c| c.values.iter())
            .find(|v| v.value_code.as_deref() == Some(code))
            .and_then(|v| v.value.as_deref())
    }

    /// The `CAV` value of `cav_code` that belongs to the product `produkt_code`.
    ///
    /// Scoped to that product's own `SG10` block — the segments between its
    /// `PIA` and the next one — so a Produktpaket carrying both the Bilanzkreis
    /// and the Tranchengröße answers each from its own `CAV+ZV4`.
    #[must_use]
    pub fn product_value(&self, produkt_code: &str, cav_code: &str) -> Option<&str> {
        let idx = self
            .products
            .iter()
            .position(|p| p.produkt_code() == Some(produkt_code))?;
        let from = self.products[idx].first_characteristic;
        let to = self
            .products
            .get(idx + 1)
            .map_or(self.characteristics.len(), |p| p.first_characteristic);
        self.characteristics
            .get(from..to)?
            .iter()
            .flat_map(|c| c.values.iter())
            .find(|v| v.value_code.as_deref() == Some(cav_code))
            .and_then(|v| v.value.as_deref())
    }
}

impl UtilmdSequence {
    /// The `CAV` value of `cav_code` in the SG10 block of the `idx`-th
    /// product — the same Produkt-Code may repeat (Verbrauchsart, up to five
    /// times), so the block is found by position, not by code.
    fn nth_product_value(&self, idx: usize, cav_code: &str) -> Option<&str> {
        let from = self.products.get(idx)?.first_characteristic;
        let to = self
            .products
            .get(idx + 1)
            .map_or(self.characteristics.len(), |p| p.first_characteristic);
        self.characteristics
            .get(from..to)?
            .iter()
            .flat_map(|c| c.values.iter())
            .find(|v| v.value_code.as_deref() == Some(cav_code))
            .and_then(|v| v.value.as_deref())
    }
}

impl UtilmdTransaction {
    /// The `IDE` DE 7402 Vorgangsnummer.
    #[must_use]
    pub fn vorgangsnummer(&self) -> Option<&str> {
        self.ide.object_id.as_deref()
    }

    /// The ID carried by the first `SG5 LOC` with the given DE 3227 qualifier.
    #[must_use]
    pub fn location(&self, lokationstyp: crate::Lokationstyp) -> Option<&str> {
        let want = lokationstyp.qualifier_code();
        self.locations
            .iter()
            .find(|l| l.qualifier == want)
            .and_then(|l| l.location_id.as_deref())
    }

    /// `SG5 LOC+Z16` — the Marktlokations-ID.
    #[must_use]
    pub fn marktlokation(&self) -> Option<&str> {
        self.location(crate::Lokationstyp::Marktlokation)
    }

    /// `SG5 LOC+Z17` — the Messlokations-ID.
    #[must_use]
    pub fn messlokation(&self) -> Option<&str> {
        self.location(crate::Lokationstyp::Messlokation)
    }

    /// `SG5 LOC+Z21` — the MaLo-ID of a **Tranche**.
    ///
    /// A Tranche is addressed by a Marktlokations-ID (UTILMD AHB Strom
    /// Bedingung `[950]`), so this differs from [`marktlokation`](Self::marktlokation)
    /// only in the qualifier — and the qualifier is the sole thing that says
    /// which object a Geschäftsvorfall 2/3 Vorgang is about.
    #[must_use]
    pub fn tranche(&self) -> Option<&str> {
        self.location(crate::Lokationstyp::Tranche)
    }

    /// The Lokations-ID a Vorgang names, whichever qualifier carries it.
    ///
    /// Reading a UTILMD is not symmetric with writing one. A sender must pick
    /// the qualifier its own AHB fixes — `172` on Gas, `Z16`/`Z21`/`Z17` on
    /// Strom — but a receiver has to cope with what actually arrives, and a
    /// counterparty that picks the wrong one still names a real Lokation. This
    /// tries the Gas Meldepunkt first, then the three Strom qualifiers, so one
    /// accessor serves both tracks.
    ///
    /// Use the qualifier-specific accessors where the *kind* of object matters
    /// — telling a Tranche from a Marktlokation decides which `E_0622` branch
    /// answers.
    #[must_use]
    pub fn lokation(&self) -> Option<&str> {
        self.meldepunkt()
            .or_else(|| self.marktlokation())
            .or_else(|| self.tranche())
            .or_else(|| self.messlokation())
    }

    /// `SG5 LOC+172` — the **Meldepunkt**, the one Lokationsqualifier UTILMD Gas
    /// uses.
    ///
    /// UTILMD AHB Gas G1.1/G1.2 names `172` in every `SG5 LOC` and distinguishes
    /// Marktlokation from Messlokation by the format of DE 3225 rather than by
    /// the qualifier, so a Gas reader asks for this and not for
    /// [`marktlokation`](Self::marktlokation).
    #[must_use]
    pub fn meldepunkt(&self) -> Option<&str> {
        self.location(crate::Lokationstyp::Meldepunkt)
    }

    /// The **Bilanzkreis** this Vorgang registers the Lokation into.
    ///
    /// Two shapes, one per Festlegung, and a receiver has to accept whichever
    /// its counterparty sends:
    ///
    /// - **GPKE Strom** carries it in the Produktpaket — `SG8 SEQ+Z79` with
    ///   `PIA+5+9991000002082:Z11` and the value in `SG10 CAV+ZV4` (UTILMD AHB
    ///   Strom 2.2 Kap. 5.3, Codeliste der Konfigurationen 1.4 Kap. 6.1.1).
    /// - **`GeLi` Gas** has no Produktpaket and states it in `SG10 CCI+Z19`
    ///   DE 7037 (UTILMD AHB Gas 1.2).
    ///
    /// The AHB makes one of the two Muss on every Anmeldung einer Zuordnung —
    /// „ohne die Angabe eines für den LF gültigen Bilanzkreises `[kann]` der NB
    /// den LF der Marktlokation bzw. Tranche nicht zuordnen" — so `None` on
    /// such a message is a defect in the sender, not an optional field.
    #[must_use]
    pub fn bilanzkreis(&self) -> Option<&str> {
        use crate::utilmd_codes::produkt;

        // Strom: the Bilanzkreis product's own `CAV+ZV4`, not the package's
        // first — a Geschäftsvorfall 3 Anmeldung carries the Tranchengröße in
        // the same Produktpaket and its value would otherwise win on wire order.
        let strom = self
            .sequences
            .iter()
            .filter(|g| g.seq.action.as_deref() == Some(produkt::SEQ_PRODUKTPAKET))
            .find_map(|g| g.product_value(produkt::BILANZKREIS, produkt::CAV_WERT));
        if strom.is_some() {
            return strom;
        }

        // Gas: `CCI+Z19` with the Bilanzkreis in DE 7037.
        self.sequences
            .iter()
            .flat_map(|g| g.characteristics.iter())
            .find(|c| c.cci.category.as_deref() == Some(produkt::CCI_BILANZKREIS_GAS))
            .and_then(|c| c.cci.characteristic_id.as_deref())
    }

    /// The **Tranchengröße** this Vorgang registers, as it stands on the wire.
    ///
    /// `SG8 SEQ+Z79` with `PIA+5+9991000002090:Z11`, the Produkteigenschaft in
    /// `CAV+ZH9` and the value in `CAV+ZV4` (Codeliste der Konfigurationen 1.4
    /// Kap. 6.1.1). The AHB makes the product **Muss** on a Geschäftsvorfall 3
    /// („`STS+7++xxx+ZW2`"), which is the Anmeldung that forms a new Tranche.
    ///
    /// Three Produkteigenschaften share the product, and they are not
    /// interchangeable — a percentage and an Aufteilungsfaktor are different
    /// quantities — so the Eigenschaft travels with the value rather than being
    /// assumed. See [`Tranchengroesse`](crate::utilmd_codes::Tranchengroesse).
    #[must_use]
    pub fn tranchengroesse(&self) -> Option<crate::utilmd_codes::Tranchengroesse> {
        use crate::utilmd_codes::produkt;

        self.sequences
            .iter()
            .filter(|g| g.seq.action.as_deref() == Some(produkt::SEQ_PRODUKTPAKET))
            .find_map(|g| {
                let property = g.product_value(produkt::TRANCHENGROESSE, produkt::CAV_EIGENSCHAFT);
                let value = g.product_value(produkt::TRANCHENGROESSE, produkt::CAV_WERT);
                (property.is_some() || value.is_some()).then(|| {
                    crate::utilmd_codes::Tranchengroesse {
                        eigenschaft: property.map(ToOwned::to_owned),
                        wert: value.map(ToOwned::to_owned),
                    }
                })
            })
    }

    /// Every `SG8 SEQ+Z79` Produktpaket of this Vorgang with its `SEQ+ZH0`
    /// Umsetzungsgradvorgabe, in the order the NB evaluates them: by the `CAV`
    /// Priorisierung `Z75`…`Z79`, and in wire order where a single Paket
    /// carries none (Bedingung `[42]`, UTILMD AHB Strom 2.2 Kap. 5.3).
    ///
    /// # Errors
    ///
    /// [`crate::Error::Produktpaket`] for a Paket without a readable
    /// `CCI+Z65` DE 4051 or without a numeric Produktpaket-ID: the AHB marks
    /// the `SEQ+ZH0` group Muss, and guessing `Z01` or `Z02` decides the
    /// Zuordnung.
    pub fn produktpakete(&self) -> Result<Vec<crate::utilmd_codes::Produktpaket>, crate::Error> {
        use crate::utilmd_codes::{Produkt, Produktpaket, Umsetzungsgrad, produkt};

        let refuse = |reason: String| crate::Error::Produktpaket { reason };
        let paket_id = |g: &UtilmdSequence| {
            g.seq
                .sequence_id
                .as_deref()
                .and_then(|id| id.parse::<u32>().ok())
                .ok_or_else(|| {
                    refuse(format!(
                        "SEQ+{} without a numeric Produktpaket-ID",
                        g.seq.action.as_deref().unwrap_or("")
                    ))
                })
        };
        let mut pakete: Vec<(usize, Produktpaket)> = Vec::new();
        for g in self
            .sequences
            .iter()
            .filter(|g| g.seq.action.as_deref() == Some(produkt::SEQ_PRODUKTPAKET))
        {
            let id = paket_id(g)?;
            let idx = if let Some(idx) = pakete.iter().position(|(_, p)| p.paket_id == id) {
                idx
            } else {
                pakete.push((
                    usize::MAX,
                    Produktpaket {
                        paket_id: id,
                        produkte: Vec::new(),
                        umsetzung: Umsetzungsgrad::Vollumfaenglich,
                    },
                ));
                pakete.len() - 1
            };
            for (i, p) in g.products.iter().enumerate() {
                let Some(code) = p.produkt_code() else {
                    continue;
                };
                pakete[idx].1.produkte.push(Produkt {
                    produkt_code: code.to_owned(),
                    eigenschaft: g
                        .nth_product_value(i, produkt::CAV_EIGENSCHAFT)
                        .map(ToOwned::to_owned),
                    wert: g
                        .nth_product_value(i, produkt::CAV_WERT)
                        .map(ToOwned::to_owned),
                });
            }
        }
        let mut gelesen = vec![false; pakete.len()];
        for g in self
            .sequences
            .iter()
            .filter(|g| g.seq.action.as_deref() == Some(produkt::SEQ_PRIORISIERUNG))
        {
            let id = paket_id(g)?;
            let Some(idx) = pakete.iter().position(|(_, p)| p.paket_id == id) else {
                return Err(refuse(format!(
                    "SEQ+ZH0 names Produktpaket {id}, which no SEQ+Z79 carries"
                )));
            };
            let umsetzung = g
                .characteristics
                .iter()
                .find(|c| c.cci.category.as_deref() == Some(produkt::CCI_UMSETZUNGSGRAD))
                .and_then(|c| c.cci.relevance.as_deref())
                .and_then(Umsetzungsgrad::from_code)
                .ok_or_else(|| {
                    refuse(format!("Produktpaket {id}: CCI+Z65 carries no Z01 or Z02"))
                })?;
            pakete[idx].1.umsetzung = umsetzung;
            gelesen[idx] = true;
            if let Some(rang) = g
                .characteristics
                .iter()
                .flat_map(|c| c.values.iter())
                .find_map(|v| {
                    produkt::PRIORITAET
                        .iter()
                        .position(|p| v.value_code.as_deref() == Some(*p))
                })
            {
                pakete[idx].0 = rang;
            }
        }
        if let Some(idx) = gelesen.iter().position(|g| !g) {
            return Err(refuse(format!(
                "Produktpaket {} has no SEQ+ZH0 Umsetzungsgradvorgabe",
                pakete[idx].1.paket_id
            )));
        }
        // A stable sort keeps wire order where no Priorisierung is given.
        pakete.sort_by_key(|(rang, _)| *rang);
        Ok(pakete.into_iter().map(|(_, p)| p).collect())
    }

    /// The first `SG12 NAD` with the given DE 3035 qualifier.
    #[must_use]
    pub fn party(&self, qualifier: &str) -> Option<&UtilmdParty> {
        self.parties.iter().find(|p| p.nad.qualifier == qualifier)
    }

    /// `SG12 NAD+Z09` — „Kunde des LF", the customer the request names.
    ///
    /// `E_0624` Prüfschritt 50 („Ist der Kunde aus der Anfrage identisch mit
    /// dem Kunden beim LFA?") is answerable only from this. The UTILMD AHB
    /// marks the segment Muss on a 55010 whose Transaktionsgrundergänzung is
    /// `ZW4`/`ZAP` (Bedingung `[279]`) and identifies it as „Kundenname aus
    /// Anmeldung Lieferant neu" (Bedingung `[572]`).
    #[must_use]
    pub fn kunde(&self) -> Option<&UtilmdParty> {
        self.party(crate::utilmd_codes::nad::KUNDE_DES_LF)
    }

    /// The first `SG4 DTM` with the given DE 2005 qualifier.
    ///
    /// Use the [`dtm`](crate::utilmd_codes::dtm) constants: `92` Beginn zum,
    /// `93` Ende zum, `154` ÜT der Lieferanmeldung des LFN.
    #[must_use]
    pub fn date(&self, qualifier: &str) -> Option<&str> {
        self.dtm
            .iter()
            .find(|d| d.qualifier == qualifier)
            .and_then(|d| d.value.as_deref())
    }

    /// `SG4 STS+7` — the Transaktionsgrund with its Ergänzung.
    ///
    /// The Ergänzung (`ZW3` erzeugende / `ZW4` verbrauchende Marktlokation,
    /// `ZW5` Tranche, `ZAP` ruhende Marktlokation) selects the branch every
    /// answering EBD opens with, so it is returned alongside the Grund rather
    /// than left for the caller to dig out of the repeated composite.
    #[must_use]
    pub fn transaktionsgrund(&self) -> Option<crate::utilmd_codes::Transaktionsgrund> {
        self.transaktionsgrund.clone()
    }

    /// `SG4 STS+E01` — the EBD Antwortcode a Bestätigung or Ablehnung carries.
    ///
    /// `None` on an Anfrage, and on an answer that omits the segment the AHB
    /// marks Muss — which the receiving side needs to see rather than infer.
    #[must_use]
    pub fn antwort(&self) -> Option<&crate::utilmd_codes::AntwortStatus> {
        self.antwort.as_ref()
    }
}

// ── UtilmdMessage ─────────────────────────────────────────────────────────────

/// UTILMD — Utilities Master Data message.
///
/// Used in the German energy market for grid-connection processes such as
/// supplier switches, registrations, cancellations, and meter installations.
///
/// # Typed access
///
/// Commonly-used segment data is pre-extracted into public fields:
///
/// | Field      | Segment | DE / meaning                               |
/// |------------|---------|---------------------------------------------|
/// | `bgm`          | BGM     | Document code and Pruefidentifikator        |
/// | `dtm`          | DTM+137 | Message date/time (+ other DTM variants)    |
/// | `sender`       | NAD+MS  | Message sender (party ID, name)             |
/// | `receiver`     | NAD+MR  | Message recipient (party ID, name)          |
/// | `references`   | SG1/RFF | Header references (Pruefidentifikator, etc.)|
/// | `transactions` | SG4/IDE | Per-metering-point transaction groups       |
///
/// The raw [`OwnedSegment`] list is available via [`segments()`][Self::segments]
/// for any segment not covered by the typed fields.
///
/// # Multiple format versions
///
/// A single `UtilmdMessage` type covers **all registered UTILMD release
/// versions** (e.g. `5.5.3a`, `5.5.4a`).  Version dispatch works as follows:
///
/// 1. The EDI@Energy release string (EDIFACT UNH element 1, component 4 —
///    "association assigned code") is stored verbatim in `self.assoc_code()`.
/// 2. [`validate()`][crate::EdiEnergyMessage::validate] calls
///    [`detect_release()`][crate::EdiEnergyMessage::detect_release], which maps
///    `assoc_code` to a [`Release`][crate::Release] and looks it up in the
///    global [`ReleaseRegistry`][crate::registry::ReleaseRegistry].
/// 3. Validation runs against the profile registered for **that specific
///    release**.  Two messages with different release codes are each validated
///    against their own profile — there is no cross-version fallback.
/// 4. Typed field extraction is version-agnostic: EDIFACT segment structure is
///    backward-compatible within a UTILMD track, so `bgm`, `dtm`, `sender`,
///    `receiver`, `references`, and `transactions` are populated regardless of
///    release version.
///
/// To pin validation to a specific profile regardless of the message's own
/// release code, use
/// [`validate_against(release)`][crate::EdiEnergyMessage::validate_against].
#[derive(Debug, Clone)]
pub struct UtilmdMessage {
    pub(crate) core: MessageCore,
    /// BGM — beginning of message.  Always present in a valid UTILMD.
    bgm: Option<Bgm>,
    /// DTM — message-level date/time segments.
    dtm: Vec<Dtm>,
    /// NAD+MS — message sender.
    sender: Option<Nad>,
    /// NAD+MR — message recipient.
    receiver: Option<Nad>,
    /// SG1 — header references (Pruefidentifikator, MMMA, etc.).
    references: Vec<UtilmdReference>,
    /// SG4 — per-metering-point / per-process transaction groups.
    transactions: Vec<UtilmdTransaction>,
}

impl UtilmdMessage {
    /// Construct from already-parsed owned segments.
    ///
    /// Typed fields (`bgm`, `dtm`, `sender`, `receiver`) are pre-extracted
    /// from the segment list for convenient access.  If a segment is absent or
    /// malformed the corresponding field is `None` / empty — the raw segments
    /// are always authoritative for validation.
    pub(crate) fn from_parts(
        segments: Vec<OwnedSegment>,
        message_ref: impl Into<Box<str>>,
        assoc_code: impl Into<Box<str>>,
        pruefidentifikator: Option<u32>,
    ) -> Self {
        // Extract typed fields inside a scoped block so the borrow on `segments`
        // ends before it is moved into MessageCore.
        let (bgm, dtm, sender, receiver, references, transactions) = (
            find_bgm(&segments),
            collect_dtm(&segments),
            find_nad(&segments, "MS"),
            find_nad(&segments, "MR"),
            parse_references(&segments),
            parse_transactions(&segments),
        );
        Self {
            core: MessageCore::new(
                segments,
                message_ref,
                assoc_code,
                pruefidentifikator,
                MessageType::Utilmd,
            ),
            bgm,
            dtm,
            sender,
            receiver,
            references,
            transactions,
        }
    }

    /// The EDI@Energy release / association code from UNH (DE 0057), e.g. `"5.5.3a"`.
    #[must_use]
    pub fn assoc_code(&self) -> &str {
        &self.core.assoc_code
    }

    /// Raw parsed segments (authoritative for validation and serialization).
    #[must_use]
    pub fn segments(&self) -> &[OwnedSegment] {
        &self.core.segments
    }

    /// BGM — beginning of message.  Returns `None` when the segment was absent or malformed.
    #[must_use]
    pub fn bgm(&self) -> Option<&Bgm> {
        self.bgm.as_ref()
    }

    /// DTM — message-level date/time segments (before the first transaction group).
    #[must_use]
    pub fn dtm(&self) -> &[Dtm] {
        &self.dtm
    }

    /// NAD+MS — message sender.  Returns `None` when absent or malformed.
    #[must_use]
    pub fn sender(&self) -> Option<&Nad> {
        self.sender.as_ref()
    }

    /// NAD+MR — message recipient.  Returns `None` when absent or malformed.
    #[must_use]
    pub fn receiver(&self) -> Option<&Nad> {
        self.receiver.as_ref()
    }

    /// SG1 — header references (Pruefidentifikator, MMMA, etc.).
    #[must_use]
    pub fn references(&self) -> &[UtilmdReference] {
        &self.references
    }

    /// Returns the sole SG4 STS+E01 decision of a single-transaction message.
    #[must_use]
    pub fn single_answer(&self) -> Option<&crate::utilmd_codes::AntwortStatus> {
        let [transaction] = self.transactions() else {
            return None;
        };
        let segments = self.segments();
        let start = segments.iter().position(|s| s.tag == "IDE")?;
        let mut decisions = segments
            .iter()
            .enumerate()
            .filter(|(_, s)| s.tag == "STS" && s.component_str(0, 0) == Some("E01"));
        let (decision, _) = decisions.next()?;
        // UTILMD MIG Strom S2.2, SG4 Nos. 00018–00035: only DTM and STS precede this STS.
        if segments[start].component_str(0, 0) != Some("24")
            || decision <= start
            || decisions.next().is_some()
            || !segments[start + 1..decision]
                .iter()
                .all(|s| matches!(s.tag.as_ref(), "DTM" | "STS"))
        {
            return None;
        }
        transaction.antwort()
    }

    /// SG4 — per-metering-point / per-process transaction groups.
    #[must_use]
    pub fn transactions(&self) -> &[UtilmdTransaction] {
        &self.transactions
    }
}

// ── EdifactDeserialize ────────────────────────────────────────────────────────

impl EdifactDeserialize for UtilmdMessage {
    fn edifact_deserialize(
        segments: &[edifact::Segment<'_>],
    ) -> Result<Self, edifact::EdifactError> {
        let (message_ref, assoc_code) = MessageCore::extract_unh_fields(segments)?;
        let pid = MessageCore::extract_bgm_pid(segments);
        let owned: Vec<OwnedSegment> = segments
            .iter()
            .cloned()
            .map(edifact::Segment::into_owned)
            .collect();
        Ok(Self::from_parts(owned, message_ref, assoc_code, pid))
    }
}

// ── EdifactSerialize ──────────────────────────────────────────────────────────

impl EdifactSerialize for UtilmdMessage {
    fn edifact_serialize<E: EventEmitter>(
        &self,
        emitter: &mut E,
    ) -> Result<(), edifact::EdifactError> {
        self.core.emit_segments(emitter)
    }
}

impl_edi_energy_message!(UtilmdMessage, sem = utilmd_semantic_pack());

// ── segment group parsers ─────────────────────────────────────────────────────

/// Parse SG1 reference groups (RFF + optional DTM) from the header section.
fn parse_references(segments: &[edifact::Segment<'_>]) -> Vec<UtilmdReference> {
    // Header references appear before the first IDE segment.
    let end = segments
        .iter()
        .position(|s| s.tag == "IDE")
        .unwrap_or(segments.len());
    let header = &segments[..end];

    let mut result = Vec::new();
    let mut i = 0;
    while i < header.len() {
        if header[i].tag != "RFF" {
            i += 1;
            continue;
        }
        let Some(rff) = try_deserialize::<Rff>(&header[i]) else {
            i += 1;
            continue;
        };
        let mut dtm = Vec::new();
        let mut j = i + 1;
        while j < header.len() && header[j].tag == "DTM" {
            if let Some(d) = try_deserialize::<Dtm>(&header[j]) {
                dtm.push(d);
            }
            j += 1;
        }
        result.push(UtilmdReference { rff, dtm });
        i = j;
    }
    result
}

/// The mutable state one `SG4 IDE` block accumulates while it is walked.
struct Sg4Acc {
    dtm: Vec<Dtm>,
    locations: Vec<Loc>,
    references: Vec<Rff>,
    sts: Vec<Sts>,
    ftx: Vec<Ftx>,
    transaktionsgrund: Option<crate::utilmd_codes::Transaktionsgrund>,
    antwort: Option<crate::utilmd_codes::AntwortStatus>,
    parties: Vec<UtilmdParty>,
    sequences: Vec<UtilmdSequence>,
}

/// Fold one segment of a Vorgang into the accumulator.
///
/// `SG8` opens on `SEQ` and everything until the next `SEQ` belongs to it;
/// `CAV` attaches to the `CCI` above it, which is the only thing that says
/// which Merkmal a value belongs to.
fn collect_sg4_segment(seg: &edifact::Segment<'_>, ctx: &mut Sg4Acc) {
    match &*seg.tag {
        "DTM" => {
            if let Some(d) = try_deserialize::<Dtm>(seg) {
                ctx.dtm.push(d);
            }
        }
        "LOC" => {
            if let Some(l) = try_deserialize::<Loc>(seg) {
                ctx.locations.push(l);
            }
        }
        "RFF" => {
            if let Some(r) = try_deserialize::<Rff>(seg) {
                if let Some(sequence) = ctx.sequences.last_mut() {
                    sequence.references.push(r);
                } else {
                    ctx.references.push(r);
                }
            }
        }
        "STS" => {
            // The repeated `C556` composites are read positionally from
            // the raw segment: DE 9013 resolves to the *first*
            // occurrence only, so a code-addressed read cannot see the
            // Ergänzung at element 4 or the DE 1131 EBD reference.
            match sts_category(seg) {
                Some(crate::utilmd_codes::STS_TRANSAKTIONSGRUND) => {
                    ctx.transaktionsgrund = parse_transaktionsgrund(seg);
                }
                Some(crate::utilmd_codes::STS_STATUS_ANTWORT) => {
                    ctx.antwort = parse_antwort(seg);
                }
                _ => {}
            }
            if let Some(s) = try_deserialize::<Sts>(seg) {
                ctx.sts.push(s);
            }
        }
        "FTX" => {
            if let Some(f) = try_deserialize::<Ftx>(seg) {
                ctx.ftx.push(f);
            }
        }
        // SG8 opens on `SEQ`; everything until the next `SEQ` (or the
        // end of the Vorgang) belongs to it. `CAV` attaches to the
        // `CCI` above it, which is the only thing that says which
        // Merkmal a value belongs to — a flat list of `CAV` cannot.
        "SEQ" => {
            if let Some(seq) = try_deserialize::<Seq>(seg) {
                ctx.sequences.push(UtilmdSequence {
                    seq,
                    products: Vec::new(),
                    references: Vec::new(),
                    quantities: Vec::new(),
                    characteristics: Vec::new(),
                });
            }
        }
        "PIA" => {
            if let (Some(group), Some(p)) = (ctx.sequences.last_mut(), try_deserialize::<Pia>(seg))
            {
                // Where this product's `SG10` block begins. A Produktpaket with
                // two products has two `CAV+ZV4` values, and only the wire order
                // says which belongs to which.
                let first_characteristic = group.characteristics.len();
                group.products.push(UtilmdProduct {
                    pia: p,
                    first_characteristic,
                });
            }
        }
        "QTY" => {
            if let (Some(group), Some(q)) = (
                ctx.sequences.last_mut(),
                try_deserialize::<crate::messages::segments::Qty>(seg),
            ) {
                group.quantities.push(q);
            }
        }
        "CCI" => {
            if let (Some(group), Some(cci)) =
                (ctx.sequences.last_mut(), try_deserialize::<Cci>(seg))
            {
                group.characteristics.push(UtilmdCharacteristic {
                    cci,
                    values: Vec::new(),
                });
            }
        }
        "CAV" => {
            if let (Some(merkmal), Some(cav)) = (
                ctx.sequences
                    .last_mut()
                    .and_then(|g| g.characteristics.last_mut()),
                try_deserialize::<Cav>(seg),
            ) {
                merkmal.values.push(cav);
            }
        }
        // SG12 — the parties a Vorgang names. `NAD` also opens SG2 at
        // message level, but that is outside any `IDE` and never
        // reaches this loop.
        "NAD" => {
            if let Some(nad) = try_deserialize::<Nad>(seg) {
                ctx.parties.push(UtilmdParty {
                    nad,
                    name_parts: c080_name_parts(seg),
                });
            }
        }
        _ => {}
    }
}

/// Parse SG4 transaction groups (IDE + nested DTM/LOC/RFF) from the message.
///
/// Each `IDE` starts a new [`UtilmdTransaction`].
fn parse_transactions(segments: &[edifact::Segment<'_>]) -> Vec<UtilmdTransaction> {
    let mut result = Vec::new();
    let mut i = 0;

    while i < segments.len() {
        if segments[i].tag != "IDE" {
            i += 1;
            continue;
        }
        let Some(ide) = try_deserialize::<Ide>(&segments[i]) else {
            i += 1;
            continue;
        };

        let mut ctx = Sg4Acc {
            dtm: Vec::new(),
            locations: Vec::new(),
            references: Vec::new(),
            sts: Vec::new(),
            ftx: Vec::new(),
            transaktionsgrund: None,
            antwort: None,
            parties: Vec::new(),
            sequences: Vec::new(),
        };
        let mut j = i + 1;

        while j < segments.len() && segments[j].tag != "IDE" && segments[j].tag != "UNT" {
            collect_sg4_segment(&segments[j], &mut ctx);
            j += 1;
        }

        result.push(UtilmdTransaction {
            ide,
            dtm: ctx.dtm,
            locations: ctx.locations,
            references: ctx.references,
            sts: ctx.sts,
            ftx: ctx.ftx,
            transaktionsgrund: ctx.transaktionsgrund,
            antwort: ctx.antwort,
            parties: ctx.parties,
            sequences: ctx.sequences,
        });
        i = j;
    }
    result
}

/// Every non-empty DE 3036 of `NAD`'s `C080` (element 4), in wire order.
///
/// The composite repeats DE 3036 five times, and the derive addresses only the
/// first — so the parts of a person's name past the Nachname are invisible to
/// it. `C080`'s sixth component is DE 3045, the Namensformat, and is skipped
/// here; [`Nad::name_format`] reads it.
fn c080_name_parts(seg: &edifact::Segment<'_>) -> Vec<String> {
    seg.get_element(3)
        .map(|e| {
            (0..5)
                .filter_map(|c| e.get_component(c))
                .filter(|c| !c.is_empty())
                .map(ToOwned::to_owned)
                .collect()
        })
        .unwrap_or_default()
}

/// `STS` DE 9015 — the Statuskategorie, read from element 1 component 0.
fn sts_category<'a>(seg: &'a edifact::Segment<'_>) -> Option<&'a str> {
    seg.get_element(0)
        .and_then(|e| e.get_component(0))
        .filter(|c| !c.is_empty())
}

/// `STS+7++<grund>+<ergaenzung>+<befristet>` — the three repeated `C556`
/// composites at elements 3, 4 and 5 (zero-based 2, 3, 4).
fn parse_transaktionsgrund(
    seg: &edifact::Segment<'_>,
) -> Option<crate::utilmd_codes::Transaktionsgrund> {
    let at = |idx: usize| {
        seg.get_element(idx)
            .and_then(|e| e.get_component(0))
            .filter(|c| !c.is_empty())
            .map(ToOwned::to_owned)
    };
    Some(crate::utilmd_codes::Transaktionsgrund {
        grund: at(2)?,
        ergaenzung: at(3),
        befristet: at(4),
    })
}

/// `STS+E01++<code>:<codeliste>` — the Prüfschritt code in DE 9013 and the
/// **Codeliste** it comes from in DE 1131, both inside the single `C556` at
/// element 3 (zero-based 2).
///
/// The Codeliste is the EBD number for the GPKE and `GeLi` Gas trees
/// (`E_0622`) and an `S_00xx`/`G_00xx` identifier for the `WiM` MSB-Wechsel
/// answers (`S_0090`). Both are valid values of the same
/// element; the AHB says which per Anwendungsfall.
fn parse_antwort(seg: &edifact::Segment<'_>) -> Option<crate::utilmd_codes::AntwortStatus> {
    let c556 = seg.get_element(2)?;
    let code = c556.get_component(0).filter(|c| !c.is_empty())?;
    Some(crate::utilmd_codes::AntwortStatus {
        code: code.to_owned(),
        codeliste: c556
            .get_component(1)
            .filter(|c| !c.is_empty())
            .map(ToOwned::to_owned),
    })
}

// ── Layer 5: UTILMD semantic rule pack ───────────────────────────────────────

/// Build the UTILMD semantic rule pack (Layer 5).
///
/// These rules check business-level constraints that are not expressible in
/// the structural MIG/AHB schemas:
/// - [`rule_sem_lokations_id_format`]: `SG5 LOC` location IDs must match the
///   BDEW scheme for the Lokationstyp the qualifier names.
fn utilmd_semantic_pack() -> ProfileRulePack {
    ProfileRulePack::new("UTILMD-SEM")
        .for_message_type("UTILMD")
        .with_rule_fn(rule_sem_lokations_id_format)
}

/// `SEM-UTILMD-LOKATIONS-ID` — validate `SG5 LOC` location identifiers.
///
/// The Lokations-ID lives in `SG5 LOC` DE 3225, keyed by the DE 3227
/// Lokationstyp — **not** in `IDE`, whose DE 7402 carries the sender's own
/// Vorgangsnummer and is deliberately free-form (`an..35`).
///
/// Only the qualifiers whose ID scheme the BDEW fixes are checked:
/// `Z16`/`Z22` Marktlokation (11 chars) and `Z17` Messlokation (33 chars). A
/// Netzlokation, Tranche or Ressourcen-ID has its own scheme and is left alone.
fn rule_sem_lokations_id_format(
    segments: &[edifact::Segment<'_>],
    issues: &mut Vec<ValidationIssue>,
) {
    use crate::utilmd_codes::loc;
    for seg in segments.iter().filter(|s| s.tag == "LOC") {
        let qualifier = seg
            .get_element(0)
            .and_then(|e| e.get_component(0))
            .unwrap_or("");
        let expects_location_id = matches!(
            qualifier,
            q if q == loc::MARKTLOKATION
                || q == loc::RUHENDE_MARKTLOKATION
                || q == loc::MESSLOKATION
        );
        if !expects_location_id {
            continue;
        }
        let id = seg
            .get_element(1)
            .and_then(|e| e.get_component(0))
            .unwrap_or("");
        if id.is_empty() || super::common::is_valid_location_id(id) {
            continue;
        }
        issues.push(
            ValidationIssue::new(
                ValidationSeverity::Error,
                format!(
                    "LOC+{qualifier} element 3225: value is neither a \
                     Marktlokations-ID ([A-Z0-9]{{11}}) nor a Messlokations-ID (33 characters)"
                ),
            )
            .with_span(seg.span)
            .with_rule_id("SEM-UTILMD-LOKATIONS-ID")
            .with_segment("LOC")
            .with_suggestion(
                "LOC+Z16 / LOC+Z22 carry an 11-character Marktlokations-ID matching \
                 [A-Z0-9]{11}; LOC+Z17 carries a 33-character Messlokations-ID starting \
                 with an ISO 3166-1 country code",
            ),
        );
    }
}
