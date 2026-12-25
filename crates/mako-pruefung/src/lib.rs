#![forbid(unsafe_code)]
#![warn(clippy::pedantic)]
#![expect(
    clippy::module_name_repetitions,
    reason = "a pedantic style lint this crate does not adopt"
)]
// German regulatory terms (GPKE, GeLi, MaLo, MaStR, BK…) are not Rust items.
#![expect(
    clippy::doc_markdown,
    reason = "German regulatory terms (GPKE, GeLi, MaLo, MaStR, BK…) are not Rust items"
)]
//! `mako-pruefung` — decides the **Antwortnachricht** a market participant owes.
//!
//! Every inbound GPKE or GeLi Gas message that expects an answer has published
//! rules for what that answer must be. BDEW prints them as
//! *Entscheidungsbaum-Diagramme und Codelisten für die Antwortnachrichten*
//! (4.3, 01.04.2026): each set of rules names a *prüfende Rolle*, walks
//! numbered Prüfschritte, and lands on a code from **its own** Codeliste. This
//! crate is those rules, executable.
//!
//! The answer rides in `SG4 STS+E01` of the outbound UTILMD — the code in
//! DE 9013, the EBD id in DE 1131 — or, for an invoice, in REMADV `AJT`.
//!
//! | Module | Prüfende Rolle | Trees |
//! |---|---|---|
//! | [`nb`] | Netzbetreiber | `E_0622` Anmeldung, `E_0607` Abmeldung |
//! | [`lf`] | Lieferant | `E_0609`, `E_0624`, `E_0614`, `E_0615`, `E_0603`–`E_0606`; Gas `E_3001`, `E_3002`, `E_3020`, `E_3008` |
//! | [`msb`] | Messstellenbetrieb | `E_0200`–`E_0203` und die WiM-Codelisten |
//! | [`esa`] | MSB (Bestellung) und ESA (Abrechnung) | `E_0252`, `E_0254`, `E_0256`, `E_0257` und `E_0264`–`E_0267` |
//! | [`rechnung`] | ESA, LF, NB | one invoice walk, three [`rechnung::FAMILIEN`] |
//! | [`emob`] | NB (VNB), LF | NZR-EMob / Modell 2: `E_0510`–`E_0513` |
//! | [`mabis`] | NB, LF, BKV | MaBiS decisions and Redispatch wire codes (`E_0900`–`E_0903`) |
//!
//! The document defines around sixty trees with the LF as prüfende Rolle;
//! these are its **process** answers, the messages that move a Marktlokation
//! between suppliers. Rechnungsprüfung (`E_0406`) and Stammdatenänderung
//! (`E_0408`) are separate obligations — see [`codes::E_0406_CODES`] for what
//! of `E_0406` is resolved here.
//!
//! The Netzbetreiber's answer to a refused invoice, COMDIS 29001, is
//! catalogued without a walk: [`codes::E_0452_CODES`] (`S_0109`),
//! [`codes::E_3035_CODES`] (`G_0089`), [`codes::E_0504_CODES`] and
//! [`codes::E_1008_CODES`], with
//! [`codes::korrektheit_vorbedingung`] for the refusal each code answers.
//!
//! # MaBiS widens the Cluster axis
//!
//! A GPKE answer is a Zustimmung or an Ablehnung, and the cluster picks
//! between two PIDs. MaBiS needs more, and the differences are observable:
//!
//! - an **Abweisung** was refused *before* it was assessed, and MaBiS
//!   Kap. 9.8.2 Nr. 2 says its Prüfmitteilung is **not forwarded** — while an
//!   Ablehnung's is;
//! - **Ablehnung der gesamten Liste** carries no positions, a
//!   **Korrekturliste wegen Ablehnung** is itself a list of them;
//! - a **Reklamation** tree publishes no Zustimmung at all, because an
//!   acceptable profile is answered with silence.
//!
//! Reducing any of these to `zustimmung: bool` loses a decision the market
//! acts on, so [`Cluster`] names all eight and
//! [`AntwortCode::ist_zustimmung`] answers `None` off the agreement axis.
//!
//! # Why one crate and not one per role
//!
//! **A code has no meaning without its tree.** `A02` is
//!
//! - „Vorlauffrist nicht eingehalten" in `E_0607` (NB answering an Abmeldung),
//! - „Marktlokation nimmt nicht an der Marktkommunikation teil" in `E_0622`
//!   (NB answering an Anmeldung),
//! - „Lieferende zum Abmeldedatum wurde bereits bestätigt" in `E_0609`
//!   (LF answering an Ankündigung),
//!
//! and a combined NB+LF deployment runs all three. One catalogue keyed by EBD
//! is what makes a code checkable at all: [`codes::lookup`] resolves it
//! **within** its tree, and the code's [`Cluster`] — not a caller-supplied
//! boolean — decides whether the answer rides the Bestätigungs- or the
//! Ablehnungs-PID.
//!
//! The `role-nb`, `role-lf`, `role-msb`, `role-esa`, `role-mabis` and
//! `role-emob` Cargo features compile only their own trees, so a role-gated
//! `processd` binary cannot answer as a role it was not built for: a
//! misconfiguration fails closed instead of putting an unauthorised answer on
//! the market. No unbundling duty is discharged by a build flag. The
//! information-access duty of § 6a Abs. 1 EnWG — that „die Vertraulichkeit
//! wirtschaftlich sensibler Informationen … gewahrt wird" — is met by the
//! access policy of the deployment (makod's Cedar policy set), and § 7 EnWG,
//! the *rechtliche* Entflechtung, asks for separate legal entities.
//!
//! # Antwortcode, not ERC
//!
//! An Antwortcode is **not** an ERC code. `ERC` is the APERAK/CONTRL segment
//! for *processability* errors, with its own catalogue in
//! [`mako_engine::erc`]; an Antwortcode is a business answer and travels in
//! `STS+E01` (UTILMD) or `AJT` (REMADV).
//!
//! [`mako_engine::erc`]: https://docs.rs/mako-engine
//!
//! # Design constraints
//!
//! - **No I/O** — every input is a function argument.
//! - **No clock** — the current instant is passed in, so callers control time.
//! - **Deterministic** — same inputs, same output, always.
//! - **No async.**
//! - **Never guess.** A Prüfschritt the caller's records cannot answer produces
//!   an escalation naming that Prüfschritt, not a plausible code. An answer to
//!   the market is a binding statement about a contract.

pub mod antwort;
pub mod codes;
pub mod error;

pub mod rechnung;

#[cfg(feature = "role-emob")]
pub mod emob;
#[cfg(feature = "role-esa")]
pub mod esa;
#[cfg(feature = "role-lf")]
pub mod lf;
#[cfg(feature = "role-mabis")]
pub mod mabis;
#[cfg(feature = "role-msb")]
pub mod msb;
#[cfg(feature = "role-nb")]
pub mod nb;

pub use antwort::{AntwortDetail, RejectReason};
pub use codes::{AntwortCode, Cluster};
pub use error::CheckError;
pub use mako_fristen::HolidayCalendar;

// The invoice walk is shared by three families and is not ESA-specific — see
// [`rechnung`]. Only the Wertebestellung half below is.
pub use rechnung::{
    PositionsFakten, RechnungsAntwort, RechnungsFakten, RechnungsFamilie, StornoAntwort,
    StornoFakten,
};

#[cfg(feature = "role-esa")]
pub use esa::{
    Bestellart, EsaAnfrage, EsaBeendigung, EsaBestellung, EsaStornierung,
    pruefe_anfrage as pruefe_esa_anfrage, pruefe_beendigung as pruefe_esa_beendigung,
    pruefe_bestellung as pruefe_esa_bestellung, pruefe_rechnung as pruefe_esa_rechnung,
    pruefe_stornierung as pruefe_esa_stornierung,
};

#[cfg(feature = "role-lf")]
pub use lf::{
    Bekannt, Bilanzkreisart, EogZustaendigkeit, LfAnfrage, LfAntwort, LfEntscheidung,
    LfVertragslage, Lokationsart, Terminart, Vollmacht, ZuordnungsFall, ZuordnungsLage,
    pruefe_abmeldung, pruefe_abmeldung_gas, pruefe_abmeldungsanfrage_gas, pruefe_anmeldung_eog,
    pruefe_anmeldung_eog_gas, pruefe_beendigung_zuordnung, pruefe_kuendigung,
    pruefe_kuendigung_gas, pruefe_zuordnung,
};
#[cfg(feature = "role-msb")]
pub use msb::{
    Abmeldegrund, AbmeldungMsb, AnmeldungMsb, Einrichtungsart, KuendigungMsb, Kuendigungstermin,
    MsbEntscheidung, RahmenvertragBefund, Vertragslage, WeiterverpflichtungAuftrag,
    pruefe_abmeldung as pruefe_abmeldung_msb, pruefe_anmeldung as pruefe_anmeldung_msb,
    pruefe_kuendigung as pruefe_kuendigung_msb, pruefe_weiterverpflichtung,
};
#[cfg(feature = "role-nb")]
pub use nb::{
    Abmeldeanfrage, AbmeldungAnfrage, AnmeldungAnfrage, CODES_REQUIRING_DRITTER, LfaAntwort,
    MaloGridRecord, Messtyp, NbEntscheidung, NetzCheckConfig, RuhendeAnmeldung, TranchenAntwort,
    TranchenLage, TranchenZuordnung, ZuordnungsermaechtigungRecord, evaluate, evaluate_abmeldung,
    evaluate_lieferbeginn,
};

// ── Transaktionsgrund codes the trees branch on ───────────────────────────────
//
// Re-exported as crate-level constants because both role modules test the same
// `STS+7` DE 9013 values and a second spelling of `"Z33"` is a silent branch
// that never fires.

/// `E01` — Ein-/Auszug (Umzug).
pub const EIN_AUSZUG: &str = "E01";
/// `E03` — Wechsel.
pub const WECHSEL: &str = "E03";
/// `Z33` — Auszug wegen Stilllegung.
pub const STILLLEGUNG: &str = "Z33";
/// `ZT0` — Abmeldung wegen fehlender Zuordnungsermächtigung aufgrund Änderung ZRT.
pub const ZRT_AENDERUNG: &str = "ZT0";
/// `ZQ7` — Abmeldung wegen fehlender Zuordnungsermächtigung, aufgrund
/// Deaktivierung durch den BKV beim NB.
pub const BKV_DEAKTIVIERUNG: &str = "ZQ7";

/// Every Transaktionsgrund the UTILMD AHB admits on a **55007** Abmeldung.
///
/// `E_0609` reaches Prüfschritt 80 only from 50-nein, and its Hinweis states
/// that the remaining ground is necessarily one of the two
/// Zuordnungsermächtigungs-Codes. A message carrying anything else — or
/// nothing — cannot be walked, so the tree escalates instead of falling
/// through to the Zustimmung.
///
/// `ZC6`/`ZC7` are **not** in this set: those are 55013 Ersatz-/Grundversorgung
/// grounds („EoG aus Bilanzkreisschließung", „EoG aufgrund Erlöschen der
/// Zuordnungsermächtigung"), and reading them here silently confirmed every
/// Abmeldung wegen fehlender Zuordnungsermächtigung.
pub const ABMELDUNG_GRUENDE: &[&str] = &[STILLLEGUNG, BKV_DEAKTIVIERUNG, ZRT_AENDERUNG];

#[cfg(feature = "role-nb")]
fn network_answers() -> impl Iterator<Item = (u32, &'static [&'static str])> {
    use mako_fristen::antwort::{
        CONSUMPTION_REGISTRATION_ANSWER_PIDS, DEREGISTRATION_ANSWER_PIDS,
        GENERATION_REGISTRATION_ANSWER_PIDS, NEW_CONSUMPTION_ANSWER_PIDS,
        NEW_GENERATION_ANSWER_PIDS,
    };
    let confirmation: &[&str] = &[codes::EBD_LIEFERBEGINN];
    // SG4 STS+Z35 can restate the displaced supplier’s decision on a refusal.
    let refusal: &[&str] = &[
        codes::EBD_ANMELDUNG_DIREKT_ABLEHNBAR,
        codes::EBD_LIEFERBEGINN,
        codes::EBD_BEENDIGUNG_ZUORDNUNG,
    ];
    let deregistration: &[&str] = &[codes::EBD_ABMELDUNG_NB];
    let (consumption_yes, consumption_no) = CONSUMPTION_REGISTRATION_ANSWER_PIDS;
    let (generation_yes, generation_no) = GENERATION_REGISTRATION_ANSWER_PIDS;
    let (deregistration_yes, deregistration_no) = DEREGISTRATION_ANSWER_PIDS;
    let new_location: &[&str] = &[codes::EBD_NEUANLAGE];
    [
        (NEW_CONSUMPTION_ANSWER_PIDS.0, new_location),
        (NEW_CONSUMPTION_ANSWER_PIDS.1, new_location),
        (NEW_GENERATION_ANSWER_PIDS.0, new_location),
        (NEW_GENERATION_ANSWER_PIDS.1, new_location),
        (consumption_yes, confirmation),
        (consumption_no, refusal),
        (generation_yes, confirmation),
        (generation_no, refusal),
        (deregistration_yes, deregistration),
        (deregistration_no, deregistration),
    ]
    .into_iter()
}

#[cfg(feature = "role-msb")]
fn metering_order_answers() -> impl Iterator<Item = (u32, Vec<&'static str>)> {
    use codes::{TechnikBeauftragung as Order, TechnikBesteller as Sender};
    let answers = [(
        mako_fristen::antwort::WERTE_REFUSAL_PID,
        vec![codes::EBD_GDA_WERTE_MSB],
    )]
    .into_iter();
    let answers = answers.chain(std::iter::once((
        mako_fristen::antwort::PRICE_REQUEST_REFUSAL_PID,
        msb::LF_PRICE_REQUEST_REFUSALS
            .iter()
            .chain(msb::NB_PRICE_REQUEST_REFUSALS)
            .map(|&(_, tree)| tree)
            .chain(std::iter::once(codes::EBD_ESA_ANFRAGE))
            .collect(),
    )));

    let (confirmed, refused) = mako_fristen::antwort::TECHNOLOGY_CHANGE_ANSWER_PIDS;
    answers.chain([confirmed, refused].map(|pid| {
        let trees = [Sender::Netzbetreiber, Sender::Lieferant]
            .into_iter()
            .flat_map(|sender| {
                [Order::DirekteBeauftragung, Order::BestellungNachAngebot]
                    .map(|order| codes::aenderung_der_technik_baum(sender, order))
            })
            .collect();
        (pid, trees)
    }))
}

/// Enumerates the decision trees for each covered answer PID in the enabled roles.
pub fn answer_trees() -> impl Iterator<Item = (u32, Vec<&'static str>)> {
    let answers = std::iter::empty::<(u32, &'static [&'static str])>();
    #[cfg(feature = "role-emob")]
    let answers = answers.chain(
        emob::ANSWER_TREES
            .iter()
            .map(|&(_, answer, trees)| (answer, trees)),
    );
    #[cfg(feature = "role-msb")]
    let answers = {
        use msb::ersteinbau::{ABLEHNUNG_PID, ZUSTIMMUNG_PID};
        use msb::technik::{Besteller, durchfuehrung_pid};
        let failure: &[&str] = &[codes::EBD_TECHNIK_DURCHFUEHRUNG];
        let trees: &[&str] = &[codes::EBD_ERSTEINBAU_IMS];
        let (confirmed, refused) = mako_fristen::antwort::MSB_SUSPENSION_ANSWER_PIDS;
        let suspension: &[&str] = &[
            codes::EBD_ANFRAGE_SPERRUNG_MSB,
            codes::EBD_ANFRAGE_SPERRUNG_MSB_GAS,
        ];
        answers.chain([
            (durchfuehrung_pid(Besteller::Lieferant), failure),
            (durchfuehrung_pid(Besteller::Netzbetreiber), failure),
            (ZUSTIMMUNG_PID, trees),
            (ABLEHNUNG_PID, trees),
            (confirmed, suspension),
            (refused, suspension),
        ])
    };
    #[cfg(feature = "role-lf")]
    let answers = answers.chain(lf::answer_trees());
    #[cfg(feature = "role-nb")]
    let answers = answers.chain(network_answers());
    let answers = answers.map(|(answer, trees)| (answer, trees.to_vec()));
    #[cfg(any(feature = "role-lf", feature = "role-msb"))]
    let answers = {
        let (yes, no) = mako_fristen::antwort::RECHNUNGSABWICKLUNG_ANSWER_PIDS;
        // The recipient of the Beendigung answers with the initiator's tree.
        answers.chain([yes, no].map(|pid| {
            (
                pid,
                vec![
                    #[cfg(feature = "role-lf")]
                    codes::EBD_RECHNUNGSABWICKLUNG_BEENDIGUNG_MSB,
                    #[cfg(feature = "role-msb")]
                    codes::EBD_RECHNUNGSABWICKLUNG_BEENDIGUNG_LF,
                ],
            )
        }))
    };
    #[cfg(feature = "role-nb")]
    let answers = answers.chain([(
        mako_fristen::antwort::STAMMDATEN_REFUSAL_PID,
        vec![
            codes::EBD_GDA_STAMMDATEN_LF,
            codes::EBD_GDA_STAMMDATEN_MSB,
            codes::EBD_GDA_STAMMDATEN_MSB_GAS,
        ],
    )]);
    #[cfg(feature = "role-msb")]
    let answers = answers.chain(metering_order_answers());
    #[cfg(feature = "role-esa")]
    let answers = answers.chain(
        esa::wertebestellung::ANSWER_TREES
            .iter()
            .map(|&(answer, trees)| (answer, trees.to_vec())),
    );
    #[cfg(feature = "role-mabis")]
    let answers = answers.chain(
        mabis::codes::SERIES_ASSESSMENTS
            .iter()
            .map(|&(pid, trees)| (pid, trees.to_vec())),
    );
    #[cfg(feature = "role-mabis")]
    let answers = answers.chain(mabis::list_families::LISTEN_FAMILIEN.iter().map(|family| {
        let trees = family
            .sender_ebd
            .iter()
            .flat_map(|(_, trees)| trees.alle())
            .collect();
        (family.antwort, trees)
    }));
    answers.chain(rechnung::answer_trees())
}
