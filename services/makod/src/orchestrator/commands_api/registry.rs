//! The command registry — single source of truth for name, Marktrollen, PID, dispatch fn.
//!
//! Split out of the flat `commands_api` module; shared state, types, and
//! process-dispatch helpers live in `super`.

use super::*;
// ── Command registry ──────────────────────────────────────────────────────────

// Registry of all supported ERP commands.
//
// Each entry binds a command name to its permitted Marktrollen, primary PID,
// and a typed dispatch function.  This single source of truth replaces three
// parallel data structures that would otherwise drift apart:
// - a `(&str, &[&str])` role table
// - a `dispatch_command` match arm
// - a `command_primary_pid` match arm
//
// Adding a command here without supplying a `dispatch` function pointer is a
// **compile error**.  A command without a domain implementation carries an
// explicit `cmd_*` stub function that returns `NotImplemented`.
//
// Sources:
// - BDEW GPKE AHB (BK6-24-174 Teil 1-3; LFW24 = BK6-22-024)
// - BDEW GeLi Gas AHB (BK7-24-01-009)
// - BDEW WiM AHB (BK6-24-174, Anlagen 2a/2b)
// - BDEW MABIS AHB (BK6-24-174)

pub(crate) static COMMAND_REGISTRY: &[CommandDescriptor] = &[
    CommandDescriptor {
        name: mako_markt::commands::EMOB_REGISTRATION_REQUEST,
        permitted_roles: &[Marktrolle::Nb],
        primary_pid: pid(55238),
        workflow: Some("emob-anmeldung"),
        payload: Payload::Body,

        dispatch: |s, p| {
            Box::pin(emob::request::<mako_emob::EmobAnmeldungWorkflow>(
                s,
                p,
                mako_emob::modellwechsel::ANMELDUNG,
                mako_emob::EmobAnmeldungWorkflow::WORKFLOW_NAME,
            ))
        },
    },
    CommandDescriptor {
        name: mako_markt::commands::EMOB_REGISTRATION_ANSWER,
        permitted_roles: &[Marktrolle::Nb],
        primary_pid: pid(55239),
        workflow: Some("emob-anmeldung"),
        payload: Payload::Body,

        dispatch: |s, p| {
            Box::pin(emob::answer::<mako_emob::EmobAnmeldungWorkflow>(
                s,
                p,
                mako_emob::modellwechsel::ANMELDUNG,
                mako_emob::EmobAnmeldungWorkflow::WORKFLOW_NAME,
                mako_fristen::heute(),
            ))
        },
    },
    CommandDescriptor {
        name: mako_markt::commands::EMOB_ASSIGNMENT_END_REQUEST,
        permitted_roles: &[Marktrolle::Nb],
        primary_pid: pid(55240),
        workflow: Some("emob-zuordnungsende"),
        payload: Payload::Body,

        dispatch: |s, p| {
            Box::pin(emob::request::<mako_emob::EmobZuordnungsendeWorkflow>(
                s,
                p,
                mako_emob::modellwechsel::ZUORDNUNGSENDE,
                mako_emob::EmobZuordnungsendeWorkflow::WORKFLOW_NAME,
            ))
        },
    },
    CommandDescriptor {
        name: mako_markt::commands::EMOB_ASSIGNMENT_END_ANSWER,
        permitted_roles: &[Marktrolle::Lf],
        primary_pid: pid(55241),
        workflow: Some("emob-zuordnungsende"),
        payload: Payload::Body,

        dispatch: |s, p| {
            Box::pin(emob::answer::<mako_emob::EmobZuordnungsendeWorkflow>(
                s,
                p,
                mako_emob::modellwechsel::ZUORDNUNGSENDE,
                mako_emob::EmobZuordnungsendeWorkflow::WORKFLOW_NAME,
                mako_fristen::heute(),
            ))
        },
    },
    CommandDescriptor {
        name: mako_markt::commands::EMOB_DEREGISTRATION_REQUEST,
        permitted_roles: &[Marktrolle::Nb],
        primary_pid: pid(55242),
        workflow: Some("emob-abmeldung"),
        payload: Payload::Body,

        dispatch: |s, p| {
            Box::pin(emob::request::<mako_emob::EmobAbmeldungWorkflow>(
                s,
                p,
                mako_emob::modellwechsel::ABMELDUNG,
                mako_emob::EmobAbmeldungWorkflow::WORKFLOW_NAME,
            ))
        },
    },
    CommandDescriptor {
        name: mako_markt::commands::EMOB_DEREGISTRATION_ANSWER,
        permitted_roles: &[Marktrolle::Nb],
        primary_pid: pid(55243),
        workflow: Some("emob-abmeldung"),
        payload: Payload::Body,

        dispatch: |s, p| {
            Box::pin(emob::answer::<mako_emob::EmobAbmeldungWorkflow>(
                s,
                p,
                mako_emob::modellwechsel::ABMELDUNG,
                mako_emob::EmobAbmeldungWorkflow::WORKFLOW_NAME,
                mako_fristen::heute(),
            ))
        },
    },
    // ── GPKE Lieferbeginn (electricity) ───────────────────────────────────────
    CommandDescriptor {
        name: "gpke.lieferbeginn.anmelden",
        permitted_roles: &[Marktrolle::Lf],
        primary_pid: pid(55001),
        workflow: Some("gpke-lf-anmeldung"),
        payload: Payload::Body,

        dispatch: cmd_gpke_lieferbeginn_anmelden,
    },
    CommandDescriptor {
        name: "gpke.lieferbeginn.bestaetigen",
        permitted_roles: &[Marktrolle::Nb],
        primary_pid: pid(55002),
        workflow: Some("gpke-supplier-change"),
        payload: Payload::Keys(&[
            "antwort_code",
            "antwort_codeliste",
            "antwort_tree",
            "bemerkung",
            "bilanzkreis",
            "dritter_antwortcode",
            "dritter_objekt",
            "dritter_referenz_lokation",
            "geplantes_produktpaket",
            "lfa_lieferende",
            "malo_art",
            "malo_id",
            "malo_msb",
            "messlokationen",
            "process_id",
            "termin",
            "zustimmung",
        ]),
        dispatch: cmd_gpke_lieferbeginn_bestaetigen,
    },
    CommandDescriptor {
        name: "gpke.lieferbeginn.ablehnen",
        permitted_roles: &[Marktrolle::Nb],
        primary_pid: pid(55003),
        workflow: Some("gpke-supplier-change"),
        payload: Payload::Keys(&[
            "antwort_code",
            "antwort_codeliste",
            "antwort_tree",
            "bemerkung",
            "bilanzkreis",
            "dritter_antwortcode",
            "dritter_objekt",
            "dritter_referenz_lokation",
            "geplantes_produktpaket",
            "lfa_lieferende",
            "malo_art",
            "malo_id",
            "malo_msb",
            "messlokationen",
            "process_id",
            "termin",
            "zustimmung",
        ]),
        dispatch: cmd_gpke_lieferbeginn_ablehnen,
    },
    // GPKE Teil 2 Kap. 2.2 Neuanlage. The answer window is 00:00 Uhr des 61. WT
    // nach dem ÜT — `E_0608` Prüfschritte 110/590 run a daily identification
    // Prüflauf for 60 Werktage before a refusal is admissible.
    CommandDescriptor {
        name: "gpke.neuanlage.anmelden",
        permitted_roles: &[Marktrolle::Lf],
        primary_pid: pid(55600),
        workflow: Some("gpke-lf-anmeldung"),
        payload: Payload::Body,

        dispatch: cmd_gpke_neuanlage_anmelden,
    },
    CommandDescriptor {
        name: "gpke.neuanlage.bestaetigen",
        permitted_roles: &[Marktrolle::Nb],
        primary_pid: pid(55602),
        workflow: Some("gpke-neuanlage"),
        payload: Payload::Body,

        dispatch: cmd_gpke_neuanlage_bestaetigen,
    },
    CommandDescriptor {
        name: "gpke.neuanlage.ablehnen",
        permitted_roles: &[Marktrolle::Nb],
        primary_pid: pid(55604),
        workflow: Some("gpke-neuanlage"),
        payload: Payload::Body,

        dispatch: cmd_gpke_neuanlage_ablehnen,
    },
    // GPKE Teil 2 Kap. 3.1 Bearbeitungsstand Abrechnungsdaten. One command: the
    // `E_0595` clusters say whether a Stammdatenänderung follows, not whether
    // the LF's Bestellung was granted, and IFTSTA 21047 carries both.
    CommandDescriptor {
        name: "gpke.abrechnungsdaten.bearbeitungsstand",
        permitted_roles: &[Marktrolle::Nb],
        primary_pid: pid(21047),
        workflow: Some("gpke-abrechnungsdaten"),
        payload: Payload::Keys(&["antwort_code", "bemerkung", "codeliste", "malo_id"]),
        dispatch: cmd_gpke_abrechnungsdaten_bearbeitungsstand,
    },
    CommandDescriptor {
        name: "gpke.lieferbeginn.aktivieren",
        permitted_roles: &[Marktrolle::Lf],
        primary_pid: None,
        workflow: Some("gpke-lf-anmeldung"),
        payload: Payload::Keys(&["malo_id"]),
        dispatch: cmd_gpke_lieferbeginn_aktivieren,
    },
    // ── GPKE Lieferende (electricity) ─────────────────────────────────────────
    CommandDescriptor {
        name: "gpke.lieferende.anmelden",
        permitted_roles: &[Marktrolle::Lf],
        // UTILMD 55004 „Abmeldung" (LF → NB), answered 55005/55006. It was
        // registered as 55002, which is the NB's *Bestätigung Anmeldung* — a
        // different message in the opposite direction, and the value Cedar
        // evaluates as the command's PID attribute.
        primary_pid: pid(55004),
        workflow: Some("gpke-lf-anmeldung"),
        payload: Payload::Keys(&[
            "bilanzkreis",
            "lieferende_datum",
            "malo_id",
            "produktpaket",
            "tranchengroesse",
            "transaktionsgrund",
            "transaktionsgrund_ergaenzung",
        ]),
        dispatch: cmd_gpke_lieferende_anmelden,
    },
    CommandDescriptor {
        name: "gpke.lieferende.bestaetigen",
        permitted_roles: &[Marktrolle::Nb],
        primary_pid: pid(55005),
        workflow: Some("gpke-supplier-change"),
        payload: Payload::Keys(&[
            "antwort_code",
            "antwort_codeliste",
            "antwort_tree",
            "bemerkung",
            "bilanzkreis",
            "dritter_antwortcode",
            "dritter_objekt",
            "dritter_referenz_lokation",
            "geplantes_produktpaket",
            "lfa_lieferende",
            "malo_art",
            "malo_id",
            "malo_msb",
            "messlokationen",
            "process_id",
            "termin",
            "zustimmung",
        ]),
        dispatch: cmd_gpke_lieferende_bestaetigen,
    },
    CommandDescriptor {
        name: "gpke.lieferende.ablehnen",
        permitted_roles: &[Marktrolle::Nb],
        primary_pid: pid(55006),
        workflow: Some("gpke-supplier-change"),
        payload: Payload::Keys(&[
            "antwort_code",
            "antwort_codeliste",
            "antwort_tree",
            "bemerkung",
            "bilanzkreis",
            "dritter_antwortcode",
            "dritter_objekt",
            "dritter_referenz_lokation",
            "geplantes_produktpaket",
            "lfa_lieferende",
            "malo_art",
            "malo_id",
            "malo_msb",
            "messlokationen",
            "process_id",
            "termin",
            "zustimmung",
        ]),
        dispatch: cmd_gpke_lieferende_ablehnen,
    },
    // ── GPKE Kündigung (LFN → LFA, EBD E_0614) ───────────────────────────────
    //
    // Both sides are the *supplier*: the incoming LF terminates the incumbent's
    // contract directly, and the incumbent answers 55017/55018 by the Ablauf
    // des 1. WT nach dem ÜT.
    CommandDescriptor {
        name: "gpke.kuendigung.anmelden",
        permitted_roles: &[Marktrolle::Lf],
        primary_pid: pid(55016),
        workflow: Some("gpke-lf-anmeldung"),
        payload: Payload::Keys(&[
            "bilanzkreis",
            "kuendigung_datum",
            "lfa_mp_id",
            "malo_id",
            "produktpaket",
            "tranchengroesse",
            "transaktionsgrund_ergaenzung",
        ]),
        dispatch: cmd_gpke_kuendigung_anmelden,
    },
    CommandDescriptor {
        name: "gpke.kuendigung.bestaetigen",
        permitted_roles: &[Marktrolle::Lf],
        primary_pid: pid(55017),
        workflow: Some("gpke-kuendigung"),
        payload: Payload::Keys(&[
            "antwort_code",
            "antwort_codeliste",
            "antwort_tree",
            "bemerkung",
            "bilanzkreis",
            "dritter_antwortcode",
            "dritter_objekt",
            "dritter_referenz_lokation",
            "geplantes_produktpaket",
            "malo_art",
            "malo_id",
            "malo_msb",
            "messlokationen",
            "process_id",
            "termin",
            "vorjahresverbrauch_kwh",
            "zustimmung",
        ]),
        dispatch: cmd_gpke_kuendigung_bestaetigen,
    },
    CommandDescriptor {
        name: "gpke.kuendigung.ablehnen",
        permitted_roles: &[Marktrolle::Lf],
        primary_pid: pid(55018),
        workflow: Some("gpke-kuendigung"),
        payload: Payload::Keys(&[
            "abweichender_termin",
            "antwort_code",
            "antwort_codeliste",
            "antwort_tree",
            "bemerkung",
            "bestaetigt_gegenueber",
            "bestaetigtes_ende",
            "kuendigungsfrist",
            "malo_id",
            "process_id",
            "zustimmung",
        ]),
        dispatch: cmd_gpke_kuendigung_ablehnen,
    },
    // ── GPKE NB-seitiges Lieferende (PID 55007 NB→LF) ────────────────────────
    // The NB sends PID 55007 (Ankündigung) via AS4; the LF responds.
    // The answer window is the one `mako_fristen::antwort` publishes for 55007.
    CommandDescriptor {
        name: "gpke.nb-lieferende.bestaetigen",
        permitted_roles: &[Marktrolle::Lf],
        primary_pid: pid(55008),
        workflow: Some("gpke-lf-abmeldung"),
        payload: Payload::Keys(&[
            "antwort_code",
            "antwort_codeliste",
            "antwort_tree",
            "bemerkung",
            "bilanzkreis",
            "dritter_antwortcode",
            "dritter_objekt",
            "dritter_referenz_lokation",
            "geplantes_produktpaket",
            "malo_art",
            "malo_id",
            "malo_msb",
            "messlokationen",
            "process_id",
            "termin",
            "zustimmung",
        ]),
        dispatch: cmd_gpke_nb_lieferende_bestaetigen,
    },
    CommandDescriptor {
        name: "gpke.nb-lieferende.ablehnen",
        permitted_roles: &[Marktrolle::Lf],
        primary_pid: pid(55009),
        workflow: Some("gpke-lf-abmeldung"),
        payload: Payload::Keys(&[
            "antwort_code",
            "antwort_codeliste",
            "antwort_tree",
            "bemerkung",
            "bilanzkreis",
            "dritter_antwortcode",
            "dritter_objekt",
            "dritter_referenz_lokation",
            "geplantes_produktpaket",
            "malo_art",
            "malo_id",
            "malo_msb",
            "messlokationen",
            "process_id",
            "termin",
            "zustimmung",
        ]),
        dispatch: cmd_gpke_nb_lieferende_ablehnen,
    },
    // The NB's own side: it sends the 55007, and the LF's 55008 / 55009
    // resume the process. On silence the NB ends the Zuordnung itself between
    // 05:00 and 06:00 Uhr des 1. WT (GPKE Teil 2 Kap. 2.5.2.2 Nr. 3).
    CommandDescriptor {
        name: "gpke.nb-lieferende.ankuendigen",
        permitted_roles: &[Marktrolle::Nb],
        primary_pid: pid(55007),
        workflow: Some("gpke-nb-lieferende"),
        payload: Payload::Body,

        dispatch: cmd_gpke_nb_lieferende_ankuendigen,
    },
    // ── GPKE Beendigung der Zuordnung (PID 55010 NB→LFA, EBD E_0624) ─────────
    // The NB asks the LFA to end the network assignment; the LFA answers 55011
    // (Bestätigung) or 55012 (Ablehnung) inside 55010's published Antwortfrist.
    // The ingest dispatcher has always spawned this workflow on an inbound
    // 55010, but without these two commands the process had no answer path and
    // could only run out its deadline.
    CommandDescriptor {
        name: "gpke.beendigung-zuordnung.bestaetigen",
        permitted_roles: &[Marktrolle::Lf],
        primary_pid: pid(55011),
        workflow: Some("gpke-beendigung-zuordnung"),
        payload: Payload::Keys(&[
            "antwort_code",
            "antwort_codeliste",
            "antwort_tree",
            "bemerkung",
            "bilanzkreis",
            "dritter_antwortcode",
            "dritter_objekt",
            "dritter_referenz_lokation",
            "geplantes_produktpaket",
            "malo_art",
            "malo_id",
            "malo_msb",
            "messlokationen",
            "process_id",
            "termin",
            "zustimmung",
        ]),
        dispatch: cmd_gpke_beendigung_zuordnung_bestaetigen,
    },
    CommandDescriptor {
        name: "gpke.beendigung-zuordnung.ablehnen",
        permitted_roles: &[Marktrolle::Lf],
        primary_pid: pid(55012),
        workflow: Some("gpke-beendigung-zuordnung"),
        payload: Payload::Keys(&[
            "antwort_code",
            "antwort_codeliste",
            "antwort_tree",
            "bemerkung",
            "bilanzkreis",
            "dritter_antwortcode",
            "dritter_objekt",
            "dritter_referenz_lokation",
            "geplantes_produktpaket",
            "malo_art",
            "malo_id",
            "malo_msb",
            "messlokationen",
            "process_id",
            "termin",
            "zustimmung",
        ]),
        dispatch: cmd_gpke_beendigung_zuordnung_ablehnen,
    },
    // ── GPKE Anfrage zur Beendigung der Zuordnung (55010, NB → LFA) ───────────
    // SD Lieferbeginn Nr. 3, „parallel zu Nr. 2". Without it the NB cannot
    // reach `E_0623` `A50` at all — it confirms every Lieferantenwechsel
    // without consulting the incumbent.
    CommandDescriptor {
        name: "gpke.beendigung-zuordnung.anfragen",
        permitted_roles: &[Marktrolle::Nb],
        primary_pid: pid(55010),
        workflow: Some("gpke-beendigung-zuordnung"),
        payload: Payload::Keys(&[
            "anmeldung_eingang",
            "anmeldung_process_id",
            "anmeldung_vorgangsnummer",
            "kunde_name",
            "kunde_namensformat",
            "lfa_mp_id",
            "lfn_mp_id",
            "malo_id",
            "process_date",
            "transaktionsgrund",
            "transaktionsgrund_ergaenzung",
        ]),
        dispatch: cmd_gpke_beendigung_zuordnung_anfragen,
    },
    // ── GPKE Zuordnungs-Meldungen (PIDs 55036/55037/55038) ────────────────────
    // The three **Meldepflichten** around the Lieferbeginn: one-way messages the
    // NB owes to third parties, with no Antwortnachricht. GPKE Teil 2 Kap. 2.1.2
    // SD Lieferbeginn Nr. 2 / 10 / 13 — 07:00 and twice 12:00 Uhr des 1. WT nach
    // dem ÜT der Anmeldung. `processd` issues them; whether they are owed at all
    // turns on the Versorgungsstatus, which only it can see.
    CommandDescriptor {
        name: "gpke.zuordnung.informieren",
        permitted_roles: &[Marktrolle::Nb],
        primary_pid: pid(55036),
        workflow: Some("gpke-zuordnungsmeldung"),
        payload: Payload::Keys(&[
            "anmeldung_process_id",
            "beteiligte_marktpartner",
            "empfaenger_mp_id",
            "lokationstyp",
            "malo_id",
            "process_date",
            "referenz_vorgangsnummer",
            "tranche",
            "transaktionsgrund",
        ]),
        dispatch: cmd_gpke_zuordnung_informieren,
    },
    CommandDescriptor {
        name: "gpke.zuordnung.beenden",
        permitted_roles: &[Marktrolle::Nb],
        primary_pid: pid(55037),
        workflow: Some("gpke-zuordnungsmeldung"),
        payload: Payload::Keys(&[
            "anmeldung_process_id",
            "beteiligte_marktpartner",
            "empfaenger_mp_id",
            "lokationstyp",
            "malo_id",
            "process_date",
            "referenz_vorgangsnummer",
            "tranche",
            "transaktionsgrund",
        ]),
        dispatch: cmd_gpke_zuordnung_beenden,
    },
    CommandDescriptor {
        name: "gpke.zuordnung.aufheben",
        permitted_roles: &[Marktrolle::Nb],
        primary_pid: pid(55038),
        workflow: Some("gpke-zuordnungsmeldung"),
        payload: Payload::Keys(&[
            "anmeldung_process_id",
            "beteiligte_marktpartner",
            "empfaenger_mp_id",
            "lokationstyp",
            "malo_id",
            "process_date",
            "referenz_vorgangsnummer",
            "tranche",
            "transaktionsgrund",
        ]),
        dispatch: cmd_gpke_zuordnung_aufheben,
    },
    // SD **Lieferende von NB an LF** Nr. 11 / Nr. 13, not the Lieferbeginn: the
    // NB opens that process itself and owes the MSB — or, on `ZH1`, the MSBZ —
    // notice that its own Zuordnung ends.
    CommandDescriptor {
        name: "gpke.msb-zuordnung.beenden",
        permitted_roles: &[Marktrolle::Nb],
        primary_pid: pid(55611),
        workflow: Some("gpke-zuordnungsmeldung"),
        payload: Payload::Keys(&[
            "anmeldung_process_id",
            "beteiligte_marktpartner",
            "empfaenger_mp_id",
            "lokationstyp",
            "malo_id",
            "process_date",
            "referenz_vorgangsnummer",
            "tranche",
            "transaktionsgrund",
        ]),
        dispatch: cmd_gpke_msb_zuordnung_beenden,
    },
    // ── GPKE Ersatz-/Grundversorgung (§36/§38 EnWG, PIDs 55013–55015) ─────────
    // The NB assigns a contractless MaLo to the Grundversorger; the E/G
    // answers with Bestätigung (stating Ersatz- vs. Grundversorgung + BK)
    // or Ablehnung (EBD E_0615: A02/A04/A05).
    CommandDescriptor {
        name: "gpke.eog.anmelden",
        permitted_roles: &[Marktrolle::Nb],
        primary_pid: pid(55013),
        workflow: Some("gpke-eog"),
        payload: Payload::Body,

        dispatch: cmd_gpke_eog_anmelden,
    },
    CommandDescriptor {
        name: "gpke.eog.bestaetigen",
        permitted_roles: &[Marktrolle::Lf],
        primary_pid: pid(55014),
        workflow: Some("gpke-eog"),
        payload: Payload::Keys(&[
            "antwort_code",
            "antwort_codeliste",
            "antwort_tree",
            "bilanzkreis",
            "enfg_grund",
            "enfg_grundlage",
            "malo_id",
            "process_id",
            "versorgungsart",
            "zustimmung",
        ]),
        dispatch: cmd_gpke_eog_bestaetigen,
    },
    CommandDescriptor {
        name: "gpke.eog.ablehnen",
        permitted_roles: &[Marktrolle::Lf],
        primary_pid: pid(55015),
        workflow: Some("gpke-eog"),
        // The Ablehnung states its code and, beside `A99`, its description;
        // the Bestätigung's facts have no segment on a 55015.
        payload: Payload::Keys(&[
            "antwort_code",
            "antwort_codeliste",
            "antwort_tree",
            "bemerkung",
            "malo_id",
            "process_id",
            "zustimmung",
        ]),
        dispatch: cmd_gpke_eog_ablehnen,
    },
    // ── GPKE Ankündigung Zuordnung LF (PID 55607 NB→LFN) ─────────────────────
    // The NB announces the Zuordnung of its own LF to an erzeugende Marktlokation
    // (GPKE Teil 2 Kap. 2.4.2, Herstellung einer 100% LF-Zuordnung); the LF
    // answers inside 55607's published Antwortfrist.
    CommandDescriptor {
        name: "gpke.generation-assignment.announce",
        permitted_roles: &[Marktrolle::Nb],
        primary_pid: pid(55607),
        workflow: Some(mako_gpke::generation_assignment::WORKFLOW_NAME),
        payload: Payload::Body,

        dispatch: |s, p| Box::pin(generation_assignment::open(s, p)),
    },
    CommandDescriptor {
        name: "gpke.generation-assignment.assign-on-silence",
        permitted_roles: &[Marktrolle::Nb],
        primary_pid: pid(55607),
        workflow: Some(mako_gpke::generation_assignment::WORKFLOW_NAME),
        payload: Payload::Body,

        dispatch: |s, p| Box::pin(generation_assignment::silence(s, p)),
    },
    CommandDescriptor {
        name: "gpke.zuordnung-lf.bestaetigen",
        permitted_roles: &[Marktrolle::Lf],
        primary_pid: pid(55608),
        workflow: Some("gpke-ankuendigung-zuordnung-lf"),
        payload: Payload::Keys(&[
            "antwort_code",
            "antwort_codeliste",
            "antwort_tree",
            "bemerkung",
            "bilanzkreis",
            "dritter_antwortcode",
            "dritter_objekt",
            "dritter_referenz_lokation",
            "geplantes_produktpaket",
            "malo_art",
            "malo_id",
            "malo_msb",
            "messlokationen",
            "process_id",
            "termin",
            "zustimmung",
        ]),
        dispatch: cmd_gpke_zuordnung_lf_bestaetigen,
    },
    CommandDescriptor {
        name: "gpke.zuordnung-lf.ablehnen",
        permitted_roles: &[Marktrolle::Lf],
        primary_pid: pid(55609),
        workflow: Some("gpke-ankuendigung-zuordnung-lf"),
        payload: Payload::Keys(&[
            "antwort_code",
            "antwort_codeliste",
            "antwort_tree",
            "bemerkung",
            "bilanzkreis",
            "dritter_antwortcode",
            "dritter_objekt",
            "dritter_referenz_lokation",
            "geplantes_produktpaket",
            "malo_art",
            "malo_id",
            "malo_msb",
            "messlokationen",
            "process_id",
            "termin",
            "zustimmung",
        ]),
        dispatch: cmd_gpke_zuordnung_lf_ablehnen,
    },
    // ── GPKE MaLo-ID continuation (ERP callback after MaloIdentified event) ───
    // Primary key is `tx_id` from the `MaloIdentified` ERP event.  The engine
    // resolves malo_id + nb_mp_id from the mc_txres/ cache.
    CommandDescriptor {
        name: "maloid.lieferbeginn.fortsetzen",
        permitted_roles: &[Marktrolle::Lf],
        primary_pid: pid(55001),
        workflow: Some("gpke-lf-anmeldung"),
        payload: Payload::Keys(&[
            "bilanzkreis",
            "enfg_grund",
            "enfg_grundlage",
            "haushaltskunde",
            "kunde",
            "lieferbeginn_datum",
            "malo_id",
            "nb_mp_id",
            "produktpaket",
            "transaktionsgrund",
            "transaktionsgrund_ergaenzung",
            "tx_id",
        ]),
        dispatch: cmd_maloid_lieferbeginn_fortsetzen,
    },
    // ── GPKE Sperrung / Entsperrung (ORDERS 17115/17117) ─────────────────────
    //
    // Two sides, two workflows — do not conflate them:
    //
    //   LF side (`gpke-sperrung-lf`):  LF issues the order, awaits ORDRSP + IFTSTA.
    //     gpke.sperrung.beauftragen    → 17115 Sperrauftrag
    //     gpke.entsperrung.beauftragen → 17117 Entsperrauftrag
    //     gpke.sperrung.stornieren     → ORDCHG 39000
    //
    //   NB side (`gpke-sperrung`):     NB answers the order, reports the act and answers
    //                                  a Stornierung.
    //     gpke.sperrung.beantworten             → ORDRSP 19116 / 19117
    //     gpke.sperrung.ausfuehrung.melden      → IFTSTA 21039 to the LF and the MSB
    //     gpke.sperrung.stornierung.beantworten → ORDRSP 19128 / 19129
    //
    // GPKE Teil 2 Kap. 3.5 (BK6-24-174 Anlage 1b).
    CommandDescriptor {
        name: "gpke.sperrung.beauftragen",
        permitted_roles: &[Marktrolle::Lf],
        primary_pid: pid(17115),
        workflow: Some("gpke-sperrung-lf"),
        payload: Payload::Body,

        dispatch: cmd_gpke_sperrung_beauftragen,
    },
    CommandDescriptor {
        name: "gpke.entsperrung.beauftragen",
        permitted_roles: &[Marktrolle::Lf],
        primary_pid: pid(17117),
        workflow: Some("gpke-sperrung-lf"),
        payload: Payload::Body,

        dispatch: cmd_gpke_entsperrung_beauftragen,
    },
    CommandDescriptor {
        name: mako_markt::commands::GPKE_SPERRUNG_STORNIEREN,
        permitted_roles: &[Marktrolle::Lf],
        primary_pid: pid(39000),
        workflow: Some("gpke-sperrung-lf"),
        payload: Payload::Keys(&[
            "lf_mp_id",
            "malo_id",
            "market_reference",
            "order_id",
            "process_id",
        ]),
        dispatch: cmd_gpke_sperrung_stornieren,
    },
    // The same three orders in the Sparte Gas (AWH Sperrprozesse Gas V1.0
    // Kap. 3.2–3.4), issued by the LFG.
    CommandDescriptor {
        name: mako_markt::commands::GELI_SPERRUNG_BEAUFTRAGEN,
        permitted_roles: &[Marktrolle::Lfg],
        primary_pid: pid(17115),
        workflow: Some("geli-gas-sperrung-lf"),
        payload: Payload::Body,

        dispatch: cmd_geli_sperrung_beauftragen,
    },
    CommandDescriptor {
        name: mako_markt::commands::GELI_ENTSPERRUNG_BEAUFTRAGEN,
        permitted_roles: &[Marktrolle::Lfg],
        primary_pid: pid(17117),
        workflow: Some("geli-gas-sperrung-lf"),
        payload: Payload::Body,

        dispatch: cmd_geli_entsperrung_beauftragen,
    },
    CommandDescriptor {
        name: mako_markt::commands::GELI_SPERRUNG_STORNIEREN,
        permitted_roles: &[Marktrolle::Lfg],
        primary_pid: pid(39000),
        workflow: Some("geli-gas-sperrung-lf"),
        payload: Payload::Keys(&[
            "lf_mp_id",
            "malo_id",
            "market_reference",
            "order_id",
            "process_id",
        ]),
        dispatch: cmd_geli_sperrung_stornieren,
    },
    CommandDescriptor {
        name: mako_markt::commands::GPKE_SPERRUNG_BEANTWORTEN,
        permitted_roles: &[Marktrolle::Nb],
        primary_pid: pid(19116),
        workflow: Some("gpke-sperrung"),
        payload: Payload::Body,
        dispatch: cmd_gpke_sperrung_beantworten,
    },
    CommandDescriptor {
        name: mako_markt::commands::GPKE_SPERRUNG_AUSFUEHRUNG_MELDEN,
        permitted_roles: &[Marktrolle::Nb],
        primary_pid: pid(21039),
        workflow: Some("gpke-sperrung"),
        payload: Payload::Body,
        dispatch: cmd_gpke_sperrung_ausfuehrung_melden,
    },
    CommandDescriptor {
        name: mako_markt::commands::GPKE_SPERRUNG_STORNIERUNG_BEANTWORTEN,
        permitted_roles: &[Marktrolle::Nb],
        primary_pid: pid(19128),
        workflow: Some("gpke-sperrung"),
        payload: Payload::Body,
        dispatch: cmd_gpke_sperrung_stornierung_beantworten,
    },
    // The GNB's three in the Sparte Gas (AWH Sperrprozesse Gas V1.0 Kap. 3.2–3.4).
    CommandDescriptor {
        name: mako_markt::commands::GELI_SPERRUNG_BEANTWORTEN,
        permitted_roles: &[Marktrolle::Gnb],
        primary_pid: pid(19116),
        workflow: Some("geli-gas-sperrung-nb"),
        payload: Payload::Body,
        dispatch: cmd_geli_sperrung_beantworten,
    },
    CommandDescriptor {
        name: mako_markt::commands::GELI_SPERRUNG_AUSFUEHRUNG_MELDEN,
        permitted_roles: &[Marktrolle::Gnb],
        primary_pid: pid(21039),
        workflow: Some("geli-gas-sperrung-nb"),
        payload: Payload::Body,
        dispatch: cmd_geli_sperrung_ausfuehrung_melden,
    },
    CommandDescriptor {
        name: mako_markt::commands::GELI_SPERRUNG_STORNIERUNG_BEANTWORTEN,
        permitted_roles: &[Marktrolle::Gnb],
        primary_pid: pid(19128),
        workflow: Some("geli-gas-sperrung-nb"),
        payload: Payload::Body,
        dispatch: cmd_geli_sperrung_stornierung_beantworten,
    },
    // MSB side (`gpke-sperrung-msb` / `geli-gas-sperrung-msb`): the MSB
    // answers the NB's Anfrage Sperrung 17116 out of `E_0488` (Strom) resp.
    // `E_1001` (Gas); the code's Cluster picks 19118 or 19119 (ORDRSP AHB 1.1b
    // Kap. 4.3.1).
    CommandDescriptor {
        name: mako_markt::commands::GPKE_ANFRAGE_SPERRUNG_BEANTWORTEN,
        permitted_roles: &[Marktrolle::Msb],
        primary_pid: pid(19118),
        workflow: Some("gpke-sperrung-msb"),
        payload: Payload::Body,

        dispatch: cmd_gpke_anfrage_sperrung_beantworten,
    },
    CommandDescriptor {
        name: mako_markt::commands::GELI_ANFRAGE_SPERRUNG_BEANTWORTEN,
        permitted_roles: &[Marktrolle::Msb],
        primary_pid: pid(19118),
        workflow: Some("geli-gas-sperrung-msb"),
        payload: Payload::Body,

        dispatch: cmd_geli_anfrage_sperrung_beantworten,
    },
    // MSB side of the GPKE Datenabruf: the Ablehnung of a received ORDERS
    // 17102 / 17004 / 17113 on ORDRSP 19102 / 19007 / 19114, out of a tree its
    // PID admits (ORDRSP AHB 1.1b Kap. 4.1.3, 4.13, 4.8).
    CommandDescriptor {
        name: mako_markt::commands::GPKE_DATENABRUF_ABLEHNEN,
        permitted_roles: &[Marktrolle::Msb],
        primary_pid: pid(19007),
        workflow: Some("gpke-datenabruf-msb"),
        payload: Payload::Body,

        dispatch: cmd_gpke_datenabruf_ablehnen,
    },
    // The positive answer to an Anfrage von Werten 17102: the Lastgang on
    // MSCONS 13018 / 13025 (Anwendungsübersicht der Prüfidentifikatoren 4.0
    // lfd. Nr. 25670; MSCONS AHB 3.2 Kap. 7.2.2).
    CommandDescriptor {
        name: mako_markt::commands::GPKE_DATENABRUF_WERTE_SENDEN,
        permitted_roles: &[Marktrolle::Msb],
        primary_pid: pid(13018),
        workflow: Some("gpke-datenabruf-msb"),
        payload: Payload::Body,

        dispatch: cmd_gpke_datenabruf_werte_senden,
    },
    // The requesting side of the Anforderung von Werten (ORDERS 17004, ORDERS
    // AHB 1.1b Kap. 4.13): keyed on its BGM DE 1004, which the MSB's ORDRSP
    // 19007 echoes in SG1 RFF+ON.
    CommandDescriptor {
        name: mako_markt::commands::GPKE_DATENABRUF_ANFORDERN,
        permitted_roles: &[Marktrolle::Lf, Marktrolle::Nb, Marktrolle::Msb],
        primary_pid: pid(17004),
        workflow: Some("gpke-datenabruf"),
        payload: Payload::Body,

        dispatch: cmd_gpke_datenabruf_anfordern,
    },
    CommandDescriptor {
        name: mako_markt::commands::GPKE_READING_COMPLAINT,
        permitted_roles: &[
            Marktrolle::Lf,
            Marktrolle::Nb,
            Marktrolle::Uenb,
            Marktrolle::Msb,
        ],
        primary_pid: pid(17113),
        workflow: Some("gpke-datenabruf"),
        payload: Payload::Body,

        dispatch: cmd_reading_complaint,
    },
    CommandDescriptor {
        name: mako_markt::commands::GPKE_CONFIGURATION_ORDER,
        permitted_roles: &[Marktrolle::Lf, Marktrolle::Nb, Marktrolle::Msb],
        primary_pid: pid(17120),
        workflow: Some("gpke-konfiguration-aenderung"),
        payload: Payload::Body,

        dispatch: cmd_configuration_order,
    },
    // The recipient's answer to a GPKE Teil 3 ORDERS (ORDRSP AHB 1.1b Kap.
    // 4.4–4.7): the MSB's, and the NB's 19121 / 19124 to a LF.
    CommandDescriptor {
        name: mako_markt::commands::GPKE_KONFIGURATION_BEANTWORTEN,
        permitted_roles: &[Marktrolle::Msb, Marktrolle::Nb],
        primary_pid: pid(19132),
        workflow: Some("gpke-konfiguration-aenderung"),
        payload: Payload::Body,

        dispatch: cmd_gpke_konfiguration_beantworten,
    },
    // ── GPKE Stornierung, NB side (inbound 55022 → UTILMD 55023/55024) ───────
    // The NB answers „zurück an den Absender" with a UTILMD of its own (UTILMD
    // AHB Strom 2.2 Kap. 9.6): 55023 with `E15` (`S_0086`), 55024 with an
    // `S_0087` code. The process is keyed on the 55022's `IDE+24`
    // Vorgangsnummer, which the payload names as `vorgang_id`.
    // The LF withdraws its own unanswered Anfrage at its receiver.
    CommandDescriptor {
        name: "gpke.stornierung.initiieren",
        permitted_roles: &[Marktrolle::Lf],
        primary_pid: pid(55022),
        workflow: Some("gpke-lf-anmeldung"),
        payload: Payload::Keys(&["malo_id", "pid"]),
        dispatch: cmd_gpke_stornierung_initiieren,
    },
    CommandDescriptor {
        name: "gpke.stornierung.bestaetigen",
        permitted_roles: &[Marktrolle::Nb, Marktrolle::Lf],
        primary_pid: pid(55023),
        workflow: Some("gpke-stornierung"),
        payload: Payload::Keys(&["document", "requester_mp_id", "vorgang_id"]),
        dispatch: cmd_gpke_stornierung_bestaetigen,
    },
    CommandDescriptor {
        name: "gpke.stornierung.ablehnen",
        permitted_roles: &[Marktrolle::Nb, Marktrolle::Lf],
        primary_pid: pid(55024),
        workflow: Some("gpke-stornierung"),
        payload: Payload::Keys(&[
            "antwortcode",
            "bemerkung",
            "document",
            "requester_mp_id",
            "vorgang_id",
        ]),
        dispatch: cmd_gpke_stornierung_ablehnen,
    },
    // ── GPKE Geschäftsdatenanfrage (ORDERS 17132 → UTILMD / ORDRSP 19101) ─────
    // GPKE Teil 4 Kap. 3: a LF or MSB asks the NB for the Stammdaten of a
    // Markt- or Messlokation (ORDERS AHB 1.1b Kap. 4.1.1.1, „LF, MSB an NB");
    // the NB answers with UTILMD 55035/55095 (to a LF) or 55060 (to a MSB),
    // UTILMD AHB Strom 2.2 Kap. 9.5, or refuses with ORDRSP 19101 (ORDRSP AHB
    // 1.1b Kap. 4.1.2, „NB an LF, MSB").
    CommandDescriptor {
        name: "gpke.geschaeftsdatenanfrage.anfragen",
        permitted_roles: &[Marktrolle::Lf, Marktrolle::Msb],
        primary_pid: pid(17132),
        workflow: Some("gpke-geschaeftsdatenanfrage"),
        payload: Payload::Body,

        dispatch: cmd_gpke_geschaeftsdatenanfrage_anfragen,
    },
    CommandDescriptor {
        name: "gpke.geschaeftsdatenanfrage.beantworten",
        permitted_roles: &[Marktrolle::Nb],
        primary_pid: pid(55035),
        workflow: Some("gpke-geschaeftsdatenanfrage"),
        payload: Payload::Body,

        dispatch: cmd_gpke_geschaeftsdatenanfrage_beantworten,
    },
    CommandDescriptor {
        name: "gpke.geschaeftsdatenanfrage.ablehnen",
        permitted_roles: &[Marktrolle::Nb],
        primary_pid: pid(19101),
        workflow: Some("gpke-geschaeftsdatenanfrage"),
        payload: Payload::Body,

        dispatch: cmd_gpke_geschaeftsdatenanfrage_ablehnen,
    },
    CommandDescriptor {
        name: "gpke.quality.issue",
        permitted_roles: &[Marktrolle::Nb, Marktrolle::Msb],
        primary_pid: None,
        workflow: None,
        payload: Payload::Body,

        dispatch: cmd_issue_quality_original,
    },
    // ── GPKE Änderung der Lokationsbündelstruktur (UTILMD 55173 / 55175) ─────
    // GPKE Teil 4 Kap. 1.4.2: the NB sends its own change to the MSB (55173)
    // or the LF (55175) „sofort nach Kenntnisnahme", answered 55177 / 55180
    // by the 2. WT; the bündel is the one marktd holds.
    CommandDescriptor {
        name: "gpke.lokationsbuendel.aendern",
        permitted_roles: &[Marktrolle::Nb],
        primary_pid: pid(55173),
        workflow: Some("gpke-stammdatenaenderung"),
        payload: Payload::Body,

        dispatch: cmd_gpke_lokationsbuendel_aendern,
    },
    // ── Berechnungsformel (UTILTS 25001 → 25010) ───────────────────────────────
    // WiM Strom Teil 2 Kap. 2.3: the NB sends each MSB of the bündel the
    // formula edmd computes the Lokation with; the MSB answers by the 5. WT,
    // silence is Zustimmung.
    CommandDescriptor {
        name: mako_markt::commands::GPKE_BERECHNUNGSFORMEL_ERFASSEN,
        permitted_roles: &[Marktrolle::Nb],
        primary_pid: None,
        workflow: Some("gpke-berechnungsformel"),
        payload: Payload::Body,

        dispatch: cmd_formula_record,
    },
    CommandDescriptor {
        name: "gpke.berechnungsformel.senden",
        permitted_roles: &[Marktrolle::Nb],
        primary_pid: pid(25001),
        workflow: Some("gpke-berechnungsformel"),
        payload: Payload::Body,

        dispatch: cmd_gpke_berechnungsformel_senden,
    },
    // ── GeLi Gas Geschäftsdatenanfrage (BK7-24-01-009 Anlage Kap. 4.4) ────────
    // The LF sends ORDERS 17101, the MSB 17126; the Gasnetzbetreiber answers
    // UTILMD 44035 / 44060 within 10 WT or refuses with ORDRSP 19101 (`G_0049`
    // to a LF, `E_3004` to a MSB — ORDRSP AHB 1.1b, S. 7).
    CommandDescriptor {
        name: "geli.geschaeftsdatenanfrage.anfragen",
        permitted_roles: &[Marktrolle::Lf, Marktrolle::Msb],
        primary_pid: pid(17101),
        workflow: Some("geli-gas-geschaeftsdatenanfrage"),
        payload: Payload::Body,

        dispatch: cmd_geli_geschaeftsdatenanfrage_anfragen,
    },
    CommandDescriptor {
        name: "geli.geschaeftsdatenanfrage.beantworten",
        permitted_roles: &[Marktrolle::Nb],
        primary_pid: pid(44035),
        workflow: Some("geli-gas-geschaeftsdatenanfrage"),
        payload: Payload::Body,

        dispatch: cmd_geli_geschaeftsdatenanfrage_beantworten,
    },
    CommandDescriptor {
        name: "geli.geschaeftsdatenanfrage.ablehnen",
        permitted_roles: &[Marktrolle::Nb],
        primary_pid: pid(19101),
        workflow: Some("geli-gas-geschaeftsdatenanfrage"),
        payload: Payload::Body,

        dispatch: cmd_geli_geschaeftsdatenanfrage_ablehnen,
    },
    // ── GPKE Netznutzungsabrechnung — LF-payer side ───────────────────────────
    // The LF receives an INVOIC from the NB and settles or disputes it.
    // Routing key: `invoice_ref` (INVOIC message-reference) from the payload.
    CommandDescriptor {
        name: "gpke.abrechnung.annehmen",
        permitted_roles: &[Marktrolle::Lf],
        primary_pid: pid(31002),
        workflow: Some("gpke-abrechnung"),
        payload: Payload::Keys(&["invoice_ref", "process_id", "remadv_ref"]),
        dispatch: cmd_gpke_abrechnung_annehmen,
    },
    CommandDescriptor {
        name: "gpke.abrechnung.ablehnen",
        permitted_roles: &[Marktrolle::Lf],
        primary_pid: pid(31002),
        workflow: Some("gpke-abrechnung"),
        payload: Payload::Keys(&[
            "ablehnungsgrund",
            "antwort_befunde",
            "antwort_code",
            "antwort_codeliste",
            "invoice_ref",
            "process_id",
            "remadv_pid",
            "remadv_ref",
        ]),
        dispatch: cmd_gpke_abrechnung_ablehnen,
    },
    // ── netzbilanzd outbound INVOIC generation (NB role) ──────────────────────
    // `netzbilanzd` generates NNE/MMM invoices and dispatches them to `makod`
    // via these commands.  `GpkeAbrechnungWorkflow` spawns in invoicer role so
    // the inbound REMADV from the LF can be routed back to the correct process.
    //
    // Payload: { "invoice_ref": "<rechnungsnummer>", "sender_mp_id": "<MP-ID>",
    //            "recipient_mp_id": "<MP-ID>", "pid": <PID>, "sparte": "STROM"|"GAS",
    //            "rechnung": <BO4E Rechnung JSON> }
    //
    // `invoice_ref` is the invoice number, not a UUID: it is the business key the
    // inbound REMADV correlates on, so it has to be the number printed on the
    // document the counterparty received.
    // PID 31001 — Abschlagsrechnung Netznutzung: a payment on account, settled
    // later by the Abschlussrechnung that deducts it (INVOIC AHB `SG50 MOA+113`
    // + `SG51 RFF+AFL`).
    CommandDescriptor {
        name: "invoic.nne-abschlag.stellen",
        permitted_roles: &[Marktrolle::Nb, Marktrolle::Gnb],
        primary_pid: pid(31001),
        workflow: Some("gpke-abrechnung"),
        payload: Payload::Keys(&[
            "ausfuehrungsdatum",
            "invoice_ref",
            "lf_mp_id",
            "nb_mp_id",
            "original_rechnungsdatum",
            "preise_mp_id",
            "rechnung",
            "rechnungstyp",
            "recipient_mp_id",
            "sender_mp_id",
            "zugehoeriges_dokument",
        ]),
        dispatch: cmd_invoic_nne_abschlag_stellen,
    },
    // PID 31002 is the NN-Rechnung in **both** Sparten (INVOIC AHB), so it is
    // one command permitted to both roles. Splitting it by name would refuse a
    // `GNB` the Strom-named command on role grounds while dispatching the same
    // PID through the same function.
    CommandDescriptor {
        name: "invoic.nne.stellen",
        permitted_roles: &[Marktrolle::Nb, Marktrolle::Gnb],
        primary_pid: pid(31002),
        workflow: Some("gpke-abrechnung"),
        payload: Payload::Keys(&[
            "ausfuehrungsdatum",
            "invoice_ref",
            "lf_mp_id",
            "nb_mp_id",
            "original_rechnungsdatum",
            "preise_mp_id",
            "rechnung",
            "rechnungstyp",
            "recipient_mp_id",
            "sender_mp_id",
            "zugehoeriges_dokument",
        ]),
        dispatch: cmd_invoic_nne_stellen,
    },
    // PID 31005 is likewise Sparte-neutral: NB → LF Gas MMM shares it with
    // Strom. The aggregierte Gas MMM to the MGV is 31007/31008 (`gabi.mmm.*`).
    CommandDescriptor {
        name: "invoic.mmm.stellen",
        permitted_roles: &[Marktrolle::Nb, Marktrolle::Gnb],
        primary_pid: pid(31005),
        workflow: Some("gpke-abrechnung"),
        payload: Payload::Keys(&[
            "ausfuehrungsdatum",
            "invoice_ref",
            "lf_mp_id",
            "nb_mp_id",
            "original_rechnungsdatum",
            "preise_mp_id",
            "rechnung",
            "rechnungstyp",
            "recipient_mp_id",
            "sender_mp_id",
            "zugehoeriges_dokument",
        ]),
        dispatch: cmd_invoic_mmm_stellen,
    },
    // PID overview 4.0, pp. 46–68: the Strom MSB issues every 31009.
    CommandDescriptor {
        name: "wim.msb-rechnung.stellen",
        permitted_roles: &[Marktrolle::Msb],
        primary_pid: pid(31009),
        workflow: Some("wim-invoic"),
        payload: Payload::Keys(&[
            "ausfuehrungsdatum",
            "invoice_ref",
            "original_rechnungsdatum",
            "payer_role",
            "preise_mp_id",
            "rechnung",
            "rechnungstyp",
            "recipient_mp_id",
            "sender_mp_id",
            "zugehoeriges_dokument",
        ]),
        dispatch: cmd_wim_msb_rechnung_stellen,
    },
    CommandDescriptor {
        name: "wim.mitteilung-rechnung-korrekt",
        permitted_roles: &[Marktrolle::Msb],
        primary_pid: pid(29001),
        workflow: Some("wim-invoic"),
        payload: Payload::Body,

        dispatch: cmd_wim_correctness_notice,
    },
    // ── GeLi Gas Lieferbeginn (gas) — LFG side (BK7-24-01-009) ───────────────
    CommandDescriptor {
        name: "geli.lieferbeginn.anmelden",
        permitted_roles: &[Marktrolle::Lfg],
        primary_pid: pid(44001),
        workflow: Some("geli-gas-lf-anmeldung"),
        payload: Payload::Body,

        dispatch: cmd_geli_lieferbeginn_anmelden,
    },
    CommandDescriptor {
        name: "geli.lieferbeginn.bestaetigen",
        permitted_roles: &[Marktrolle::Gnb],
        // UTILMD 44002 „Bestätigung Anmeldung NN". 44003 is the *Ablehnung*.
        primary_pid: pid(44002),
        workflow: Some("geli-gas-supplier-change"),
        payload: Payload::Keys(&[
            "antwort_code",
            "antwort_codeliste",
            "antwort_tree",
            "bemerkung",
            "lfa_lieferende",
            "malo_id",
            "process_id",
            "reason",
            "response_pid",
            "zustimmung",
        ]),
        dispatch: cmd_geli_lieferbeginn_bestaetigen,
    },
    CommandDescriptor {
        name: "geli.lieferbeginn.ablehnen",
        permitted_roles: &[Marktrolle::Gnb],
        // UTILMD 44003 „Ablehnung Anmeldung NN". 44004 is the *Abmeldung*, an
        // inbound message from the supplier in the opposite direction.
        primary_pid: pid(44003),
        workflow: Some("geli-gas-supplier-change"),
        payload: Payload::Keys(&[
            "antwort_code",
            "antwort_codeliste",
            "antwort_tree",
            "bemerkung",
            "beteiligter",
            "lfa_antwortcode",
            "lfa_lieferende",
            "lieferbeginn_in_bearbeitung",
            "malo_id",
            "naechste_bearbeitung",
            "process_id",
            "reason",
            "response_pid",
            "zustimmung",
        ]),
        dispatch: cmd_geli_lieferbeginn_ablehnen,
    },
    // ── GeLi Gas Lieferende (gas) ─────────────────────────────────────────────
    CommandDescriptor {
        name: "geli.lieferende.anmelden",
        permitted_roles: &[Marktrolle::Lfg],
        // UTILMD 44004 „Abmeldung NN" (LF → GNB), answered 44005/44006.
        primary_pid: pid(44004),
        workflow: Some("geli-gas-lf-anmeldung"),
        payload: Payload::Body,

        dispatch: cmd_geli_lieferende_anmelden,
    },
    // GeLi Gas 3.0 Kap. 3.1 — the Neulieferant's Kündigung goes straight to the
    // Altlieferant, without the grid operator. The Strom twin is
    // `gpke.kuendigung.anmelden`.
    CommandDescriptor {
        name: "geli.kuendigung.anmelden",
        permitted_roles: &[Marktrolle::Lfg],
        primary_pid: pid(44016),
        workflow: Some("geli-gas-lf-anmeldung"),
        payload: Payload::Body,

        dispatch: cmd_geli_kuendigung_anmelden,
    },
    CommandDescriptor {
        name: "geli.lieferende.bestaetigen",
        permitted_roles: &[Marktrolle::Gnb],
        primary_pid: pid(44005),
        workflow: Some("geli-gas-supplier-change"),
        payload: Payload::Keys(&[
            "antwort_code",
            "antwort_codeliste",
            "antwort_tree",
            "bemerkung",
            "lfa_lieferende",
            "malo_id",
            "process_id",
            "reason",
            "response_pid",
            "zustimmung",
        ]),
        dispatch: cmd_geli_lieferende_bestaetigen,
    },
    CommandDescriptor {
        name: "geli.lieferende.ablehnen",
        permitted_roles: &[Marktrolle::Gnb],
        primary_pid: pid(44006),
        workflow: Some("geli-gas-supplier-change"),
        payload: Payload::Keys(&[
            "antwort_code",
            "antwort_codeliste",
            "antwort_tree",
            "bemerkung",
            "lfa_lieferende",
            "malo_id",
            "process_id",
            "reason",
            "response_pid",
            "zustimmung",
        ]),
        dispatch: cmd_geli_lieferende_ablehnen,
    },
    // ── GeLi Gas — the answers the *supplier* owes ───────────────────────────
    //
    // The Gas answer commands above belong to the GNB; these are addressed
    // **to** the supplier. All are `Lfg`, like every other Gas command: the
    // Strom/Gas split is enforced at the role level.
    CommandDescriptor {
        // 44007 Abmeldung NN vom NB → 44008 / 44009 (Codeliste `E_3002`).
        name: "geli.nb-lieferende.bestaetigen",
        permitted_roles: &[Marktrolle::Lfg],
        primary_pid: pid(44008),
        workflow: Some("geli-gas-supplier-change"),
        payload: Payload::Keys(&[
            "antwort_code",
            "antwort_codeliste",
            "antwort_tree",
            "bemerkung",
            "malo_id",
            "process_id",
            "reason",
            "zustimmung",
        ]),
        dispatch: cmd_geli_abmeldung_nb_bestaetigen,
    },
    CommandDescriptor {
        name: "geli.nb-lieferende.ablehnen",
        permitted_roles: &[Marktrolle::Lfg],
        primary_pid: pid(44009),
        workflow: Some("geli-gas-supplier-change"),
        payload: Payload::Keys(&[
            "antwort_code",
            "antwort_codeliste",
            "antwort_tree",
            "bemerkung",
            "malo_id",
            "process_id",
            "reason",
            "zustimmung",
        ]),
        dispatch: cmd_geli_abmeldung_nb_ablehnen,
    },
    // ── GeLi Gas Abmeldungsanfrage (44010, GNB → LFA) ─────────────────────────
    // SD Lieferbeginn Nr. 3, „Zeitgleich zu Prozessschritt 2" (AWH GeLi Gas V1.2
    // Kap. 2.5.2). Without it an assigned Gas Marktlokation has no path to
    // `E_3007` but the operator queue.
    CommandDescriptor {
        name: "geli.beendigung-zuordnung.anfragen",
        permitted_roles: &[Marktrolle::Gnb],
        primary_pid: pid(44010),
        workflow: Some("geli-gas-supplier-change"),
        payload: Payload::Body,

        dispatch: cmd_geli_beendigung_zuordnung_anfragen,
    },
    CommandDescriptor {
        // 44010 Abmeldungsanfrage des NB → 44011 / 44012 (Codeliste `E_3020`).
        name: "geli.beendigung-zuordnung.bestaetigen",
        permitted_roles: &[Marktrolle::Lfg],
        primary_pid: pid(44011),
        workflow: Some("geli-gas-supplier-change"),
        payload: Payload::Keys(&[
            "antwort_code",
            "antwort_codeliste",
            "antwort_tree",
            "bemerkung",
            "malo_id",
            "process_id",
            "reason",
            "termin",
            "zustimmung",
        ]),
        dispatch: cmd_geli_abmeldungsanfrage_bestaetigen,
    },
    CommandDescriptor {
        name: "geli.beendigung-zuordnung.ablehnen",
        permitted_roles: &[Marktrolle::Lfg],
        primary_pid: pid(44012),
        workflow: Some("geli-gas-supplier-change"),
        payload: Payload::Keys(&[
            "antwort_code",
            "antwort_codeliste",
            "antwort_tree",
            "bemerkung",
            "malo_id",
            "process_id",
            "reason",
            "zustimmung",
        ]),
        dispatch: cmd_geli_abmeldungsanfrage_ablehnen,
    },
    CommandDescriptor {
        // 44016 Kündigung beim alten Lieferanten → 44017 / 44018 (`E_3001`).
        // LFN → LFA, so both parties are suppliers and the GNB never sees it.
        name: "geli.kuendigung.bestaetigen",
        permitted_roles: &[Marktrolle::Lfg],
        primary_pid: pid(44017),
        workflow: Some("geli-gas-supplier-change"),
        payload: Payload::Keys(&[
            "antwort_code",
            "antwort_codeliste",
            "antwort_tree",
            "bemerkung",
            "malo_id",
            "process_id",
            "reason",
            "termin",
            "vorjahresverbrauch_kwh",
            "zustimmung",
        ]),
        dispatch: cmd_geli_kuendigung_bestaetigen,
    },
    CommandDescriptor {
        name: "geli.kuendigung.ablehnen",
        permitted_roles: &[Marktrolle::Lfg],
        primary_pid: pid(44018),
        workflow: Some("geli-gas-supplier-change"),
        payload: Payload::Keys(&[
            "abweichender_termin",
            "antwort_code",
            "antwort_codeliste",
            "antwort_tree",
            "bemerkung",
            "bestaetigt_gegenueber",
            "bestaetigtes_ende",
            "kuendigungsfrist",
            "malo_id",
            "process_id",
            "reason",
            "zustimmung",
        ]),
        dispatch: cmd_geli_kuendigung_ablehnen,
    },
    CommandDescriptor {
        // 44013 Anmeldung EoG → 44014 / 44015 (`E_3008`) — how a Gas
        // Grundversorger answers an assignment under § 36 / § 38 EnWG.
        name: "geli.eog.bestaetigen",
        permitted_roles: &[Marktrolle::Lfg],
        primary_pid: pid(44014),
        workflow: Some("geli-gas-supplier-change"),
        payload: Payload::Keys(&[
            "abrechnungsintervall_monate",
            "antwort_code",
            "antwort_codeliste",
            "antwort_tree",
            "approved_by",
            "bemerkung",
            "bilanzkreis",
            "malo_id",
            "process_id",
            "reason",
            "rejected_by",
            "termin",
            "zustimmung",
        ]),
        dispatch: cmd_geli_eog_bestaetigen,
    },
    CommandDescriptor {
        name: "geli.eog.ablehnen",
        permitted_roles: &[Marktrolle::Lfg],
        primary_pid: pid(44015),
        workflow: Some("geli-gas-supplier-change"),
        payload: Payload::Keys(&[
            "abrechnungsintervall_monate",
            "antwort_code",
            "antwort_codeliste",
            "antwort_tree",
            "approved_by",
            "bemerkung",
            "bilanzkreis",
            "malo_id",
            "process_id",
            "reason",
            "rejected_by",
            "termin",
            "zustimmung",
        ]),
        dispatch: cmd_geli_eog_ablehnen,
    },
    CommandDescriptor {
        name: "geli.decommission.notify",
        permitted_roles: &[Marktrolle::Gnb],
        primary_pid: pid(44007),
        workflow: Some("geli-gas-supplier-change"),
        payload: Payload::Body,

        dispatch: cmd_gas_decommission,
    },
    CommandDescriptor {
        name: "geli.master-data.inquire",
        permitted_roles: &[Marktrolle::Lfg, Marktrolle::Gnb, Marktrolle::Msb],
        primary_pid: pid(44139),
        workflow: Some("geli-gas-stammdatenaenderung"),
        payload: Payload::Body,

        dispatch: cmd_gas_master_data_inquiry,
    },
    CommandDescriptor {
        // Antwort auf Anfrage zur Stammdatenänderung (UTILMD AHB Gas 1.2 Kap.
        // 5.12): the GNB's 44142 / 44157 / 44181 / 44182 from marktd's record on
        // the Änderungsdatum, the LF's 44138 / 44151 / 44152 from its own facts.
        // The code picks the PID; 44142 is the primary one.
        name: "geli.stammdaten.anfrage.beantworten",
        permitted_roles: &[Marktrolle::Gnb, Marktrolle::Lfg],
        primary_pid: pid(44142),
        workflow: Some("geli-gas-stammdatenaenderung"),
        payload: Payload::Body,

        dispatch: cmd_geli_stammdaten_anfrage_beantworten,
    },
    CommandDescriptor {
        // Antwort auf Änderung (UTILMD AHB Gas 1.2 Kap. 5.10–5.11): the
        // Berechtigter's 44115 to the NB's 44112, and the Antwort of every
        // other Änderung column, coded from that column's Codeliste.
        name: mako_markt::commands::GELI_STAMMDATEN_AENDERUNG_BEANTWORTEN,
        // The gMSB answers the NB's 44113 with a 44115 (UTILMD AHB Gas 1.2
        // Kap. 5.10.1, S. 97).
        permitted_roles: &[Marktrolle::Gnb, Marktrolle::Lfg, Marktrolle::Msb],
        primary_pid: pid(44115),
        workflow: Some("geli-gas-stammdatenaenderung"),
        payload: Payload::Body,

        dispatch: cmd_geli_stammdaten_aenderung_beantworten,
    },
    CommandDescriptor {
        // The NB's 44112 (Kap. 5.10.1), 44123 (5.11.1) and 44175 (5.11.2) from
        // marktd, the LF's 44109 (Kap. 5.11.3) and 44120 (5.11.4) from its own
        // facts.
        name: mako_markt::commands::GELI_STAMMDATEN_AENDERUNG_SENDEN,
        permitted_roles: &[Marktrolle::Gnb, Marktrolle::Lfg],
        primary_pid: pid(44112),
        workflow: Some("geli-gas-stammdatenaenderung"),
        payload: Payload::Body,

        dispatch: cmd_geli_stammdaten_aenderung_senden,
    },
    // The LF cancels its original request at the original recipient.
    CommandDescriptor {
        name: "geli.stornierung.initiieren",
        permitted_roles: &[Marktrolle::Lfg],
        primary_pid: pid(44022),
        workflow: Some("geli-gas-lf-anmeldung"),
        payload: Payload::Body,

        dispatch: cmd_geli_gas_stornierung_initiieren,
    },
    // The recipient addresses the 44022 by requester MP-ID and its IDE+24.
    CommandDescriptor {
        name: "geli.stornierung.bestaetigen",
        permitted_roles: &[Marktrolle::Gnb, Marktrolle::Lfg],
        primary_pid: pid(44023),
        workflow: Some("geli-gas-stornierung"),
        payload: Payload::Keys(&["requester_mp_id", "vorgang_id"]),
        dispatch: cmd_geli_stornierung_bestaetigen,
    },
    CommandDescriptor {
        name: "geli.stornierung.ablehnen",
        permitted_roles: &[Marktrolle::Gnb, Marktrolle::Lfg],
        primary_pid: pid(44024),
        workflow: Some("geli-gas-stornierung"),
        payload: Payload::Keys(&["antwortcode", "bemerkung", "requester_mp_id", "vorgang_id"]),
        dispatch: cmd_geli_stornierung_ablehnen,
    },
    // ── GeLi Gas Datenabruf (ORDERS 17103 — LF requests Brennwert/Zustandszahl) ─
    // LF sends ORDERS 17103 outbound to NB/MSB requesting Gas quality data.
    // Spawns a GeliGasDatenabrufWorkflow that tracks the GNB's answer window
    // (GeLi Gas 3.0 Kap. 4.2, `antwort::brennwert_zustandszahl_due`).
    CommandDescriptor {
        name: "geli.metering-point.request",
        permitted_roles: &[Marktrolle::Msb],
        primary_pid: pid(17104),
        workflow: Some("geli-gas-datenabruf"),
        payload: Payload::Body,

        dispatch: cmd_gas_metering_point,
    },
    CommandDescriptor {
        name: "gpke.readings.request",
        permitted_roles: &[Marktrolle::Lf],
        primary_pid: pid(17102),
        workflow: Some("gpke-datenabruf"),
        payload: Payload::Body,

        dispatch: cmd_electricity_readings_request,
    },
    CommandDescriptor {
        name: "geli.readings.request",
        permitted_roles: &[Marktrolle::Lfg],
        primary_pid: pid(17102),
        workflow: Some("geli-gas-mscons"),
        payload: Payload::Body,

        dispatch: cmd_gas_readings_request,
    },
    CommandDescriptor {
        name: "geli.datenabruf.anfragen",
        permitted_roles: &[Marktrolle::Lfg],
        primary_pid: pid(17103),
        workflow: Some("geli-gas-datenabruf"),
        payload: Payload::Keys(&["malo_id", "melo_id", "zeitspanne_bis", "zeitspanne_von"]),
        dispatch: cmd_geli_gas_datenabruf_anfragen,
    },
    // ── GeLi Gas Informationsmeldungen (PIDs 44036/44037/44038) ───────────────
    // AWH GeLi Gas V1.2 Kap. 2.5.2 SD Lieferbeginn Nr. 2 / 6 / 7. „Eine
    // Informationsmeldung ist eine Nachricht, für die keine Antwort vorgesehen
    // ist" — Nr. 2 counts from the Eingang der Anmeldung, Nr. 6 and 7 from the
    // GNB's own Antwort and only on a confirmation.
    CommandDescriptor {
        name: "geli.zuordnung.informieren",
        permitted_roles: &[Marktrolle::Gnb],
        primary_pid: pid(44036),
        workflow: Some("geli-gas-zuordnungsmeldung"),
        payload: Payload::Keys(&[
            "anmeldung_process_id",
            "beteiligte_marktpartner",
            "bilanzierungsende",
            "empfaenger_mp_id",
            "malo_id",
            "process_date",
            "referenz_vorgangsnummer",
            "transaktionsgrund",
        ]),
        dispatch: cmd_geli_zuordnung_informieren,
    },
    CommandDescriptor {
        name: "geli.zuordnung.beenden",
        permitted_roles: &[Marktrolle::Gnb],
        primary_pid: pid(44037),
        workflow: Some("geli-gas-zuordnungsmeldung"),
        payload: Payload::Body,

        dispatch: cmd_geli_zuordnung_beenden,
    },
    CommandDescriptor {
        name: "geli.zuordnung.aufheben",
        permitted_roles: &[Marktrolle::Gnb],
        primary_pid: pid(44038),
        workflow: Some("geli-gas-zuordnungsmeldung"),
        payload: Payload::Keys(&[
            "anmeldung_process_id",
            "beteiligte_marktpartner",
            "bilanzierungsende",
            "empfaenger_mp_id",
            "malo_id",
            "process_date",
            "referenz_vorgangsnummer",
            "transaktionsgrund",
        ]),
        dispatch: cmd_geli_zuordnung_aufheben,
    },
    // ── GeLi Gas Ersatz-/Grundversorgung (GNB registers MaLo into E/G) ────────
    // GNB-initiator role: sends UTILMD G 44013 (EoG Anmeldung) to the E/G LF.
    // The Gas twin of `gpke.eog.anmelden`. Spawns GeliGasSupplierChangeWorkflow
    // and tracks the E/G's answer window, Ablauf des 2. Werktags (GeLi Gas 3.0 Kap. 3.3).
    CommandDescriptor {
        name: "geli.eog.anmelden",
        permitted_roles: &[Marktrolle::Gnb],
        primary_pid: pid(44013),
        workflow: Some("geli-gas-supplier-change"),
        payload: Payload::Body,

        dispatch: cmd_geli_eog_anmelden,
    },
    // ── WiM Messstellenbetrieb ────────────────────────────────────────────────
    //
    // `wim.geraetewechsel.beauftragen` spawns an outbound MSB-Wechsel order; the
    // PID selects the direction (55039 MSBN → MSBA, 55042 MSBN → NB, 55051 MSBA
    // → NB, 55168 NB → gMSB). `.bestaetigen` / `.ablehnen` answer an *inbound*
    // order with its own UTILMD answer PID.
    CommandDescriptor {
        name: "wim.geraetewechsel.beauftragen",
        permitted_roles: &[Marktrolle::Nb, Marktrolle::Msb],
        primary_pid: pid(55039),
        workflow: Some("wim-device-change"),
        payload: Payload::Body,
        dispatch: cmd_wim_geraetewechsel_beauftragen,
    },
    // ── Rechnungsabwicklung MSB über LF (WiM Strom Teil 1) ────────────────────
    // `.beenden` spawns an outbound ORDERS 17006; either side may end the
    // arrangement (AWH AD WiM V1.3 Kap. 2.9/2.11), hence both roles. `.zustimmen`
    // / `.ablehnen` answer an inbound Beendigung with ORDRSP 19009/19010 —
    // the decision the counterparty's EBD (E_0206/E_0209) then checks.
    CommandDescriptor {
        name: "wim.rechnungsabwicklung.beenden",
        permitted_roles: &[Marktrolle::Lf, Marktrolle::Msb],
        primary_pid: pid(17006),
        workflow: Some("wim-rechnungsabwicklung"),
        payload: Payload::Keys(&[
            "ausfuehrungsdatum",
            "counterparty_mp_id",
            "grund",
            "malo_id",
            "rolle",
        ]),
        dispatch: cmd_wim_rechnungsabwicklung_beenden,
    },
    CommandDescriptor {
        name: "wim.rechnungsabwicklung.zustimmen",
        permitted_roles: &[Marktrolle::Lf, Marktrolle::Msb],
        primary_pid: pid(19009),
        workflow: Some("wim-rechnungsabwicklung"),
        payload: Payload::Body,

        dispatch: cmd_wim_rechnungsabwicklung_zustimmen,
    },
    CommandDescriptor {
        name: "wim.rechnungsabwicklung.ablehnen",
        permitted_roles: &[Marktrolle::Lf, Marktrolle::Msb],
        primary_pid: pid(19010),
        workflow: Some("wim-rechnungsabwicklung"),
        payload: Payload::Body,

        dispatch: cmd_wim_rechnungsabwicklung_ablehnen,
    },
    // ── ESA Wertebestellung — ESA origination side ────────────────────────────
    // This deployment *is* the ESA. Consent-gated (esa_outbound) except the
    // Abbestellung, which is the GDPR Art. 7(3) revocation path.
    CommandDescriptor {
        name: "esa.werteanfrage.stellen",
        permitted_roles: &[Marktrolle::Esa],
        primary_pid: Some(mako_wim::esa_wertebestellung::ANFRAGE_PID),
        workflow: Some("esa-wertebestellung"),
        payload: Payload::Keys(&[
            "abonnement",
            "bis",
            "contact",
            "contact_comm",
            "lokations_id",
            "malo_id",
            "melo_id",
            "messprodukt",
            "msb_mp_id",
            "smgw",
            "von",
            "wunschtermin",
            "zeitraum_bis",
            "zeitraum_von",
        ]),
        dispatch: cmd_esa_werteanfrage_stellen,
    },
    CommandDescriptor {
        name: "esa.bestellung.beauftragen",
        permitted_roles: &[Marktrolle::Esa],
        primary_pid: Some(mako_wim::esa_wertebestellung::BESTELLUNG_PID),
        workflow: Some("esa-wertebestellung"),
        payload: Payload::Body,

        dispatch: cmd_esa_bestellung_beauftragen,
    },
    CommandDescriptor {
        name: "esa.stornierung.beauftragen",
        permitted_roles: &[Marktrolle::Esa],
        primary_pid: Some(mako_wim::esa_wertebestellung::STORNIERUNG_PID),
        workflow: Some("esa-wertebestellung"),
        payload: Payload::Body,

        dispatch: cmd_esa_stornierung_beauftragen,
    },
    CommandDescriptor {
        name: "esa.abbestellung.beauftragen",
        permitted_roles: &[Marktrolle::Esa],
        primary_pid: Some(mako_wim::esa_wertebestellung::ABBESTELLUNG_PID),
        workflow: Some("esa-wertebestellung"),
        payload: Payload::Body,

        dispatch: cmd_esa_abbestellung_beauftragen,
    },
    // ── §20b EnWG Netzzugangsplattform (no PID — not an EDIFACT process) ──
    // Bestellung/Änderung/Abbestellung von Zählpunktanordnungen (Abs. 2 Nr. 1)
    // und Verrechnungskonzepten (Abs. 2 Nr. 2); Registrierung von
    // §42c-Vereinbarungen (Abs. 2 Nr. 3).
    CommandDescriptor {
        name: "netzzugang.zaehlpunktanordnung.beauftragen",
        permitted_roles: &[Marktrolle::Lf, Marktrolle::Msb],
        primary_pid: None,
        workflow: None,
        payload: Payload::Keys(&[
            "aktion",
            "antragsteller_ref",
            "details",
            "nb_mp_id",
            "netzanschluss_id",
        ]),
        dispatch: cmd_netzzugang_zaehlpunktanordnung,
    },
    CommandDescriptor {
        name: "netzzugang.verrechnungskonzept.beauftragen",
        permitted_roles: &[Marktrolle::Lf, Marktrolle::Msb],
        primary_pid: None,
        workflow: None,
        payload: Payload::Keys(&[
            "aktion",
            "antragsteller_ref",
            "details",
            "nb_mp_id",
            "netzanschluss_id",
        ]),
        dispatch: cmd_netzzugang_verrechnungskonzept,
    },
    CommandDescriptor {
        name: "netzzugang.energysharing.registrieren",
        permitted_roles: &[Marktrolle::Lf],
        primary_pid: None,
        workflow: None,
        payload: Payload::Keys(&[
            "antragsteller_ref",
            "details",
            "nb_mp_id",
            "netzanschluss_id",
        ]),
        dispatch: cmd_netzzugang_energysharing,
    },
    // MSB side: deliver Typ-2 values to the ESA (outbound MSCONS 13027, UC 4.2).
    // Gated on a confirmed Bestellung inside the workflow.
    CommandDescriptor {
        name: "wim.wertebestellung.liefern",
        permitted_roles: &[Marktrolle::Msb],
        primary_pid: Some(mako_wim::wertebestellung::WERTE_UEBERMITTLUNG_PID),
        workflow: Some("wim-wertebestellung"),
        payload: Payload::Body,

        dispatch: cmd_wim_wertebestellung_liefern,
    },
    // MSB side: answer the ESA's ordering handshake (QUOTES 15003 / ORDRSP
    // 19011-19014). These let mako drive the MSB half — a self-contained loopback.
    CommandDescriptor {
        name: "wim.wertebestellung.anbieten",
        permitted_roles: &[Marktrolle::Msb],
        primary_pid: Some(mako_wim::wertebestellung::ANGEBOT_PID),
        workflow: Some("wim-wertebestellung"),
        payload: Payload::Body,

        dispatch: cmd_wim_wertebestellung_anbieten,
    },
    CommandDescriptor {
        name: "wim.wertebestellung.anfrage-ablehnen",
        permitted_roles: &[Marktrolle::Msb],
        primary_pid: Some(mako_wim::wertebestellung::ANFRAGE_ABLEHNUNG_PID),
        workflow: Some("wim-wertebestellung"),
        payload: Payload::Body,

        dispatch: cmd_wim_wertebestellung_anfrage_ablehnen,
    },
    CommandDescriptor {
        name: "wim.wertebestellung.bestellung-beantworten",
        permitted_roles: &[Marktrolle::Msb],
        primary_pid: Some(mako_wim::wertebestellung::BESTAETIGUNG_PID),
        workflow: Some("wim-wertebestellung"),
        payload: Payload::Body,

        dispatch: cmd_wim_wertebestellung_bestellung_beantworten,
    },
    CommandDescriptor {
        name: "wim.wertebestellung.stornierung-beantworten",
        permitted_roles: &[Marktrolle::Msb],
        primary_pid: Some(mako_wim::wertebestellung::STORNO_BESTAETIGUNG_PID),
        workflow: Some("wim-wertebestellung"),
        payload: Payload::Body,

        dispatch: cmd_wim_wertebestellung_stornierung_beantworten,
    },
    CommandDescriptor {
        name: "wim.wertebestellung.abbestellung-beantworten",
        permitted_roles: &[Marktrolle::Msb],
        primary_pid: Some(mako_wim::wertebestellung::BESTAETIGUNG_PID),
        workflow: Some("wim-wertebestellung"),
        payload: Payload::Body,

        dispatch: cmd_wim_wertebestellung_abbestellung_beantworten,
    },
    // The answering role depends on the inbound PID: 55042 (Anmeldung MSB,
    // MSBN → NB) is answered by the NB; 55039 (Kündigung MSB, MSBN → MSBA) by
    // the incumbent MSB. Multi-role — callers must supply `marktrolle`.
    CommandDescriptor {
        name: "wim.geraetewechsel.bestaetigen",
        permitted_roles: &[Marktrolle::Nb, Marktrolle::Msb],
        primary_pid: pid(55039),
        workflow: Some("wim-device-change"),
        payload: Payload::Body,

        dispatch: cmd_wim_geraetewechsel_bestaetigen,
    },
    CommandDescriptor {
        name: "wim.geraetewechsel.ablehnen",
        permitted_roles: &[Marktrolle::Nb, Marktrolle::Msb],
        primary_pid: pid(55039),
        workflow: Some("wim-device-change"),
        payload: Payload::Body,

        dispatch: cmd_wim_geraetewechsel_ablehnen,
    },
    // The **technical** acknowledgement, on its own command because it is on
    // its own clock: 45 minutes for Strom UTILMD (APERAK AHB 1.1 Kap. 2.4.1),
    // against 3 / 5 / 7 / 1 Werktage for the business answer above.
    CommandDescriptor {
        name: "wim.geraetewechsel.aperak",
        permitted_roles: &[Marktrolle::Nb, Marktrolle::Msb],
        primary_pid: pid(55039),
        workflow: Some("wim-device-change"),
        payload: Payload::Body,

        dispatch: cmd_wim_geraetewechsel_aperak,
    },
    // ── Redispatch 2.0 — the Einsatzverantwortliche ──────────────────────
    //
    // The EIV sends to the Data Provider; each door validates the document
    // through redispatch-xml and records the sending with the DP's
    // acknowledgement window. The release answers an activation and refuses
    // an actor that is not a person.
    CommandDescriptor {
        name: "redispatch.eiv.planungsdaten.senden",
        permitted_roles: &[Marktrolle::Eiv],
        primary_pid: None,
        workflow: Some(mako_redispatch::eiv::planungsdaten::WORKFLOW_NAME),
        payload: Payload::Keys(&["dokument"]),
        dispatch: cmd_redispatch_eiv_planungsdaten_senden,
    },
    CommandDescriptor {
        name: "redispatch.eiv.nichtbeanspruchbarkeit.senden",
        permitted_roles: &[Marktrolle::Eiv],
        primary_pid: None,
        workflow: Some(mako_redispatch::eiv::nichtbeanspruchbarkeit::WORKFLOW_NAME),
        payload: Payload::Keys(&["dokument"]),
        dispatch: cmd_redispatch_eiv_nichtbeanspruchbarkeit_senden,
    },
    CommandDescriptor {
        name: "redispatch.eiv.stammdaten.senden",
        permitted_roles: &[Marktrolle::Eiv],
        primary_pid: None,
        workflow: Some(mako_redispatch::eiv::stammdaten::WORKFLOW_NAME),
        payload: Payload::Keys(&["dokument"]),
        dispatch: cmd_redispatch_eiv_stammdaten_senden,
    },
    CommandDescriptor {
        name: "redispatch.eiv.kostenblatt.senden",
        permitted_roles: &[Marktrolle::Eiv],
        primary_pid: None,
        workflow: Some(mako_redispatch::eiv::kostenblatt::WORKFLOW_NAME),
        payload: Payload::Keys(&["dokument"]),
        dispatch: cmd_redispatch_eiv_kostenblatt_senden,
    },
    CommandDescriptor {
        name: "redispatch.eiv.abruf.freigeben",
        permitted_roles: &[Marktrolle::Eiv],
        primary_pid: None,
        workflow: Some(mako_redispatch::eiv::abruf::WORKFLOW_NAME),
        payload: Payload::Keys(&["abruf_mrid", "dokument"]),
        dispatch: cmd_redispatch_eiv_abruf_freigeben,
    },
    // ── WiM Mitteilung über Gesamtvorgang (IFTSTA 21009–21013) ───────────
    //
    // The Anmeldebestätigung 55043 is vorläufig; these two commands are what
    // makes a Zuordnung constitutive (WiM Teil 1 Kap. 2.1.1 / 2.3.2 Nr. 7/8).
    CommandDescriptor {
        name: "wim.gesamtvorgang.melden",
        permitted_roles: &[Marktrolle::Msb, Marktrolle::Nmsb],
        primary_pid: pid(21010),
        workflow: Some("wim-device-change"),
        payload: Payload::Body,

        dispatch: cmd_wim_gesamtvorgang_melden,
    },
    CommandDescriptor {
        name: "wim.zuordnung.bestaetigen",
        permitted_roles: &[Marktrolle::Nb],
        primary_pid: pid(21012),
        workflow: Some("wim-device-change"),
        payload: Payload::Body,

        dispatch: cmd_wim_zuordnung_bestaetigen,
    },
    CommandDescriptor {
        name: "wim.zuordnung.ablehnen",
        permitted_roles: &[Marktrolle::Nb],
        primary_pid: pid(21011),
        workflow: Some("wim-device-change"),
        payload: Payload::Body,

        dispatch: cmd_wim_zuordnung_ablehnen,
    },
    // ── WiM Weiterverpflichtung (ORDERS 17002 → ORDRSP 19003/19004) ───────
    //
    // The MSBA's only answer to a Weiterverpflichtungsauftrag. One command,
    // not a bestätigen/ablehnen pair: which of Z13 / Z14 / Z22 applies is a
    // measurement against the cap of Kap. 2.4.2 Nr. 4, and the Cluster the code
    // sits in — not the caller — picks 19003 or 19004.
    // ── WiM Änderung der Technik (ORDERS 17011 → ORDRSP 19005/19006) ────────
    // The Besteller's 17011 `Z12` (ORDERS AHB 1.1b Kap. 4.12): keyed on its BGM
    // DE 1004, which the MSB's 19005/19006 echoes in SG1 RFF+ON.
    CommandDescriptor {
        name: mako_markt::commands::WIM_TECHNIK_AENDERUNG_BESTELLEN,
        permitted_roles: &[Marktrolle::Nb, Marktrolle::Lf],
        primary_pid: pid(17011),
        workflow: Some("wim-technik-aenderung"),
        payload: Payload::Body,

        dispatch: cmd_wim_technik_aenderung_bestellen,
    },
    // The MSB's answer to a received Auftrag. The Besteller's Marktrolle and the
    // Auftrag's BGM DE 1001 pick the tree; the code's Cluster the PID.
    CommandDescriptor {
        name: mako_markt::commands::WIM_TECHNIK_AENDERUNG_BEANTWORTEN,
        permitted_roles: &[Marktrolle::Msb],
        primary_pid: pid(19005),
        workflow: Some("wim-technik-aenderung"),
        payload: Payload::Body,

        dispatch: cmd_wim_technik_aenderung_beantworten,
    },
    CommandDescriptor {
        name: mako_markt::commands::WIM_TECHNIK_AUSFUEHRUNG_MELDEN,
        permitted_roles: &[Marktrolle::Msb],
        primary_pid: pid(21027),
        workflow: Some("wim-technik-aenderung"),
        payload: Payload::Body,

        dispatch: cmd_wim_technik_execution,
    },
    // ── WiM Geräteübernahme — MSBN side (ORDERS 17009 / 17001) ────────────
    // The MSBN's ORDERS, keyed on its BGM DE 1004, which the MSBA's ORDRSP
    // 19015/19016 resp. 19001/19002 echoes in SG1 RFF+ON.
    CommandDescriptor {
        name: mako_markt::commands::WIM_GERAETEWECHSELABSICHT_ANZEIGEN,
        permitted_roles: &[Marktrolle::Msb, Marktrolle::Nmsb],
        primary_pid: pid(17009),
        workflow: Some("wim-geraeteubernahme-msbn"),
        payload: Payload::Body,

        dispatch: cmd_wim_geraetewechselabsicht_anzeigen,
    },
    CommandDescriptor {
        name: mako_markt::commands::WIM_GERAETEUEBERNAHME_BESTELLEN,
        permitted_roles: &[Marktrolle::Msb, Marktrolle::Nmsb],
        primary_pid: pid(17001),
        workflow: Some("wim-geraeteubernahme-msbn"),
        payload: Payload::Body,

        dispatch: cmd_wim_geraeteuebernahme_bestellen,
    },
    // The MSBA's side: its ORDRSP to a received 17009 / 17001, out of the
    // column's Entscheidungsbaum (ORDRSP AHB 1.1b Kap. 4.9–4.10).
    CommandDescriptor {
        name: "wim.geraeteuebernahme.beantworten",
        permitted_roles: &[Marktrolle::Msb, Marktrolle::Amsb],
        primary_pid: None,
        workflow: Some("wim-geraeteubernahme"),
        payload: Payload::Body,

        dispatch: cmd_wim_geraeteuebernahme_beantworten,
    },
    // After the Ausbau the MSBN owes the 21036 by the 3. WT and the
    // Zählerstand MSCONS (13017 Strom, 13002 Gas); the confirmed 17009's
    // process holds both windows (WiM Teil 1 Kap. 3.1.2 Nr. 5–6).
    CommandDescriptor {
        name: "wim.geraeteausbau.erfassen",
        permitted_roles: &[Marktrolle::Msb, Marktrolle::Nmsb],
        primary_pid: None,
        workflow: Some("wim-geraeteubernahme-msbn"),
        payload: Payload::Body,

        dispatch: cmd_wim_geraeteausbau_erfassen,
    },
    CommandDescriptor {
        name: "wim.geraeteausbau.melden",
        permitted_roles: &[Marktrolle::Msb, Marktrolle::Nmsb],
        primary_pid: pid(21036),
        workflow: Some("wim-geraeteubernahme-msbn"),
        payload: Payload::Body,

        dispatch: cmd_wim_geraeteausbau_melden,
    },
    CommandDescriptor {
        name: "wim.geraeteausbau.zaehlerstand-gemeldet",
        permitted_roles: &[Marktrolle::Msb, Marktrolle::Nmsb],
        primary_pid: None,
        workflow: Some("wim-geraeteubernahme-msbn"),
        payload: Payload::Body,

        dispatch: cmd_wim_geraeteausbau_zaehlerstand_gemeldet,
    },
    CommandDescriptor {
        name: "wim.weiterverpflichtung.beantworten",
        permitted_roles: &[Marktrolle::Msb, Marktrolle::Amsb],
        primary_pid: pid(19003),
        workflow: Some("wim-weiterverpflichtung"),
        payload: Payload::Body,

        dispatch: cmd_wim_weiterverpflichtung_beantworten,
    },
    // ── WiM INSRPT Störungsbehebung (23001 → 23003/23004 → 23008) ─────────
    //
    // The MSB's side of the Use-Case: it answers the inbound Störungsmeldung
    // and, having confirmed it, owes the Ergebnisbericht within a window that
    // depends on the Messtechnik at the Messlokation (WiM Teil 2 Kap. 1.2
    // Nr. 2/7) — which only the MSB's own device registry knows, so the caller
    // supplies it.
    CommandDescriptor {
        name: "wim.stoerung.informieren",
        permitted_roles: &[Marktrolle::Msb],
        primary_pid: None,
        workflow: Some("wim-insrpt"),
        payload: Payload::Body,

        dispatch: cmd_inspection_notice,
    },
    CommandDescriptor {
        name: "wim.stoerung.melden",
        permitted_roles: &[Marktrolle::Lf, Marktrolle::Nb, Marktrolle::Msb],
        primary_pid: pid(23001),
        workflow: Some("wim-insrpt"),
        payload: Payload::Body,

        dispatch: cmd_inspection_open,
    },
    CommandDescriptor {
        name: "wim.stoerung.bestaetigen",
        permitted_roles: &[Marktrolle::Msb],
        primary_pid: pid(23004),
        workflow: Some("wim-insrpt"),
        payload: Payload::Body,

        dispatch: cmd_wim_stoerung_bestaetigen,
    },
    CommandDescriptor {
        name: "wim.stoerung.ablehnen",
        permitted_roles: &[Marktrolle::Msb],
        primary_pid: pid(23003),
        workflow: Some("wim-insrpt"),
        payload: Payload::Body,

        dispatch: cmd_wim_stoerung_ablehnen,
    },
    CommandDescriptor {
        name: "wim.stoerung.ergebnis-melden",
        permitted_roles: &[Marktrolle::Msb],
        primary_pid: pid(23008),
        workflow: Some("wim-insrpt"),
        payload: Payload::Body,

        dispatch: cmd_wim_stoerung_ergebnis_melden,
    },
    // ── WiM Preisanfrage (REQOTE 35001/35002/35004/35005 → QUOTES 15001/15002/15004/15005) ────────────
    CommandDescriptor {
        name: "wim.billing-offer.elect",
        permitted_roles: &[Marktrolle::Msb],
        primary_pid: pid(15002),
        workflow: Some("wim-preisanfrage"),
        payload: Payload::Body,

        dispatch: billing_offer::elect,
    },
    CommandDescriptor {
        name: "wim.billing-offer.issue",
        permitted_roles: &[Marktrolle::Msb],
        primary_pid: pid(15002),
        workflow: Some("wim-preisanfrage"),
        payload: Payload::Body,

        dispatch: billing_offer::issue,
    },
    CommandDescriptor {
        name: "wim.preisanfrage.angebot-senden",
        permitted_roles: &[Marktrolle::Msb],
        primary_pid: pid(15001),
        workflow: Some("wim-preisanfrage"),
        payload: Payload::Body,

        dispatch: |s, p| Box::pin(dispatch_price_reply(s, p, edi_energy::MessageType::Quotes)),
    },
    CommandDescriptor {
        name: mako_markt::commands::WIM_PREISANFRAGE_ANFRAGE_ABLEHNEN,
        permitted_roles: &[Marktrolle::Msb],
        primary_pid: pid(21033),
        workflow: Some("wim-preisanfrage"),
        payload: Payload::Body,

        dispatch: |s, p| Box::pin(dispatch_price_reply(s, p, edi_energy::MessageType::Iftsta)),
    },
    CommandDescriptor {
        name: "wim.preisanfrage.anfragen",
        permitted_roles: &[
            Marktrolle::Nmsb,
            Marktrolle::Msb,
            Marktrolle::Lf,
            Marktrolle::Nb,
        ],
        primary_pid: pid(35001),
        workflow: Some("wim-preisanfrage"),
        payload: Payload::Body,

        dispatch: cmd_wim_preisanfrage_anfragen,
    },
    // ── WiM Ersteinbau eines iMS (IFTSTA 21029 → 21030/21031, `E_0233`) ───────
    //
    // WiM Strom Teil 1 Kap. 3.5. The gMSB announces the rollout, the wMSB
    // answers within 3 WT; both are MSBs, and the workflow's side — set by
    // whether the Vorgang was opened by sending or by receiving the 21029 —
    // refuses an answer from the side that does not owe it. One answer
    // command: the `E_0233` code's cluster picks 21030 or 21031.
    CommandDescriptor {
        name: "wim.ersteinbau.vorabinformation-senden",
        permitted_roles: &[Marktrolle::Msb],
        primary_pid: pid(21029),
        workflow: Some("wim-ersteinbau"),
        payload: Payload::Body,

        dispatch: cmd_wim_ersteinbau_vorabinformation_senden,
    },
    CommandDescriptor {
        name: "wim.ersteinbau.marktpartner-informieren",
        permitted_roles: &[Marktrolle::Msb],
        primary_pid: pid(21029),
        workflow: Some("wim-ersteinbau"),
        payload: Payload::Body,

        dispatch: cmd_wim_ersteinbau_marktpartner_informieren,
    },
    CommandDescriptor {
        name: "wim.ersteinbau.beantworten",
        permitted_roles: &[Marktrolle::Msb, Marktrolle::Nmsb, Marktrolle::Amsb],
        primary_pid: pid(21030),
        workflow: Some("wim-ersteinbau"),
        payload: Payload::Body,

        dispatch: cmd_wim_ersteinbau_beantworten,
    },
    // The wMSB's Scheitermeldung after its `A02` Eigenausbau: 21027 to the
    // gMSB and the NB, 21025 to the LF (IFTSTA AHB 2.1 Kap. 6.4, S. 24).
    CommandDescriptor {
        name: "wim.ersteinbau.scheitern-melden",
        permitted_roles: &[Marktrolle::Msb, Marktrolle::Nmsb, Marktrolle::Amsb],
        primary_pid: pid(21027),
        workflow: Some("wim-ersteinbau"),
        payload: Payload::Body,

        dispatch: cmd_wim_ersteinbau_scheitern_melden,
    },
    // ── WiM Steuerungsauftrag ─────────────────────────────────────────────────
    CommandDescriptor {
        name: "wim.steuerungsauftrag.bestaetigen",
        permitted_roles: &[Marktrolle::Msb],
        primary_pid: None,
        workflow: Some("wim-steuerungsauftrag"),
        payload: Payload::Keys(&["process_id", "reference_id", "tx_id"]),
        dispatch: cmd_wim_steuerungsauftrag_bestaetigen,
    },
    CommandDescriptor {
        name: "wim.steuerungsauftrag.ablehnen",
        permitted_roles: &[Marktrolle::Msb],
        primary_pid: None,
        workflow: Some("wim-steuerungsauftrag"),
        payload: Payload::Keys(&["process_id", "reason", "tx_id"]),
        dispatch: cmd_wim_steuerungsauftrag_ablehnen,
    },
    // ── WiM Rechnung (INVOIC 31009 MSB-Rechnung) ──────────────────────────────
    // `invoicd` dispatches these after plausibility check.
    // LF role: payer receives INVOIC from MSB → settle or dispute.
    //
    // The command namespace is German business vocabulary (`rechnung`), while the
    // workflow behind it is named after its EDIFACT message (`wim-invoic`, module
    // `mako_wim::invoic`). That split is deliberate: ERP-facing command names are
    // not renamed when an internal module is. Dispatch fns follow the command
    // name, adapter registries follow the workflow name.
    //
    // **One command per business process.** The same pair settles the
    // MSB-Rechnung 31009, the WiM-Rechnung 31003 and the Sparte-neutral
    // Stornorechnung 31004 — `invoicd` supplies the `invoice_ref`, and the
    // process it resumes already knows its PID.
    //
    // `permitted_roles` is the set of **payers**, read off the PID-Übersicht 4.0
    // „An"-Spalte:
    //
    // | PID | Empfänger | Fundstelle |
    // |---|---|---|
    // | 31009 | NB · LF · ESA | GPKE Teil 3, WiM Strom Teil 1/2, AWH Änd. Technik |
    // | 31003 | NB · MSBN | WiM Strom Teil 1 Kap. 3.7, AWH WiM Gas 2.0 Kap. 4.7 |
    //
    // **`Lfg` is deliberately absent** where `Lf` is present: no WiM-Rechnung
    // ever addresses a Gas-Lieferant. 31009 is a Strom-only Anwendungsfall in
    // every one of its four Festlegungen, and the Gas 31003 goes to the NB and
    // to the incoming MSB — never to the LFG. `Gnb` *is* present, because the
    // Gas NB is a payer of 31003.
    CommandDescriptor {
        name: "wim.rechnung.annehmen",
        permitted_roles: &[
            Marktrolle::Lf,
            Marktrolle::Nb,
            Marktrolle::Gnb,
            Marktrolle::Msb,
            Marktrolle::Nmsb,
            Marktrolle::Esa,
        ],
        primary_pid: pid(31009),
        workflow: Some("wim-invoic"),
        payload: Payload::Keys(&["invoice_ref", "process_id", "remadv_ref"]),
        dispatch: cmd_wim_rechnung_annehmen,
    },
    CommandDescriptor {
        name: "wim.rechnung.ablehnen",
        permitted_roles: &[
            Marktrolle::Lf,
            Marktrolle::Nb,
            Marktrolle::Gnb,
            Marktrolle::Msb,
            Marktrolle::Nmsb,
            Marktrolle::Esa,
        ],
        primary_pid: pid(31009),
        workflow: Some("wim-invoic"),
        payload: Payload::Keys(&[
            "ablehnungsgrund",
            "antwort_befunde",
            "antwort_code",
            "antwort_codeliste",
            "invoice_ref",
            "process_id",
            "remadv_pid",
            "remadv_ref",
        ]),
        dispatch: cmd_wim_rechnung_ablehnen,
    },
    // The WiM MSB-Wechsel has **no Sparte-specific commands.** AWH WiM Gas 2.0
    // restates WiM Strom Teil 1 use-case for use-case, so `wim.geraetewechsel.*`
    // answers both: the Sparte travels with the process (`wim_sparte(pid)`) and
    // picks the Entscheidungsbaum and the Codeliste without the caller stating
    // anything. Likewise `wim.rechnung.*` settles 31009, 31003 and 31004, and
    // `geli.stornierung.*` owns 44022–44024 for both Use-Cases.
    // PID 31004 Stornorechnung: a single **Sparte-neutral, cross-process** universal
    // Storno (INVOIC AHB Kap. 3.1.2 — GPKE/MMM/WiM Strom+Gas/Kapazität/AWH/GeLi). invoicd
    // runs the arithmetic-only check (AcceptedPartial) and dispatches settle/dispute.
    // The receiver can hold any of the storno-facing roles, so permitted_roles spans
    // both Sparten (NB/GNB, LF variants, MSB, MGV, ESA for WiM Strom Teil 2).
    CommandDescriptor {
        name: "invoic.stornorechnung.annehmen",
        // The union of every family's recipients, because 31004 cancels an
        // invoice from any of them — `Nmsb` receives the Storno of a WiM 31003
        // (MSBA → MSBN), `Mgv` that of a GaBi 31007/31008 (NB → MGV).
        // `the_storno_answers_every_family_it_cancels` derives the set rather
        // than trusting this list.
        permitted_roles: &[
            Marktrolle::Nb,
            Marktrolle::Gnb,
            Marktrolle::Lf,
            Marktrolle::Lfg,
            Marktrolle::Lfn,
            Marktrolle::Lfa,
            Marktrolle::Msb,
            Marktrolle::Nmsb,
            Marktrolle::Mgv,
            Marktrolle::Esa,
        ],
        primary_pid: pid(31004),
        workflow: Some("wim-invoic"),
        payload: Payload::Keys(&["invoice_ref", "process_id", "remadv_ref"]),
        dispatch: cmd_wim_rechnung_annehmen,
    },
    CommandDescriptor {
        name: "invoic.stornorechnung.ablehnen",
        // The union of every family's recipients, because 31004 cancels an
        // invoice from any of them — `Nmsb` receives the Storno of a WiM 31003
        // (MSBA → MSBN), `Mgv` that of a GaBi 31007/31008 (NB → MGV).
        // `the_storno_answers_every_family_it_cancels` derives the set rather
        // than trusting this list.
        permitted_roles: &[
            Marktrolle::Nb,
            Marktrolle::Gnb,
            Marktrolle::Lf,
            Marktrolle::Lfg,
            Marktrolle::Lfn,
            Marktrolle::Lfa,
            Marktrolle::Msb,
            Marktrolle::Nmsb,
            Marktrolle::Mgv,
            Marktrolle::Esa,
        ],
        primary_pid: pid(31004),
        workflow: Some("wim-invoic"),
        payload: Payload::Keys(&[
            "ablehnungsgrund",
            "antwort_befunde",
            "antwort_code",
            "antwort_codeliste",
            "invoice_ref",
            "process_id",
            "remadv_pid",
            "remadv_ref",
        ]),
        dispatch: cmd_wim_rechnung_ablehnen,
    },
    // PID 31011 „Rechnung sonstige Leistung": the NB bills the LF for an
    // abrechnungswürdige Handlung — in practice the Sperrung/Entsperrung.
    //
    // **Sparte-neutral**, like the 31004 Storno above: the Anwendungsübersicht
    // Prüfidentifikatoren 4.0 lists 31011 twice, once under GPKE Teil 2
    // („Abrechnung einer sonstigen Leistung", Strom) and once under AWH
    // Sperrprozesse Gas. A Sparte-named command would lock one of the two out on
    // role grounds; the workflow behind it is keyed on `invoice_ref` and carries
    // no Gas semantics.
    //
    // Payload (issuer side): { "invoice_ref": "<rechnungsnummer>",
    //   "sender_mp_id": "<NB MP-ID>", "recipient_mp_id": "<LF MP-ID>",
    //   "pid": 31011, "sparte": "STROM" | "GAS", "rechnung": <BO4E Rechnung JSON> }
    CommandDescriptor {
        name: "invoic.sonstige-leistung.stellen",
        permitted_roles: &[Marktrolle::Nb, Marktrolle::Gnb],
        primary_pid: pid(31011),
        workflow: Some("geli-gas-sperrprozesse-invoic"),
        payload: Payload::Keys(&[
            "ausfuehrungsdatum",
            "invoice_ref",
            "lf_mp_id",
            "nb_mp_id",
            "original_rechnungsdatum",
            "preise_mp_id",
            "rechnung",
            "rechnungstyp",
            "recipient_mp_id",
            "sender_mp_id",
            "zugehoeriges_dokument",
        ]),
        dispatch: cmd_sonstige_leistung_rechnung_stellen,
    },
    CommandDescriptor {
        name: "invoic.sonstige-leistung.annehmen",
        permitted_roles: &[
            Marktrolle::Lf,
            Marktrolle::Lfg,
            Marktrolle::Lfn,
            Marktrolle::Lfa,
        ],
        primary_pid: pid(31011),
        workflow: Some("geli-gas-sperrprozesse-invoic"),
        payload: Payload::Keys(&[
            "ablehnungsgrund",
            "antwort_befunde",
            "antwort_code",
            "antwort_codeliste",
            "invoice_ref",
            "process_id",
            "remadv_pid",
            "remadv_ref",
        ]),
        dispatch: cmd_sonstige_leistung_rechnung_annehmen,
    },
    CommandDescriptor {
        name: "invoic.sonstige-leistung.ablehnen",
        permitted_roles: &[
            Marktrolle::Lf,
            Marktrolle::Lfg,
            Marktrolle::Lfn,
            Marktrolle::Lfa,
        ],
        primary_pid: pid(31011),
        workflow: Some("geli-gas-sperrprozesse-invoic"),
        payload: Payload::Keys(&[
            "ablehnungsgrund",
            "antwort_befunde",
            "antwort_code",
            "antwort_codeliste",
            "invoice_ref",
            "process_id",
            "remadv_pid",
            "remadv_ref",
        ]),
        dispatch: cmd_sonstige_leistung_rechnung_ablehnen,
    },
    // GaBi Gas MMM-Rechnung (PIDs 31007/31008): the NB bills the MGV, which
    // settles or disputes. The Kapazitätsrechnung 31010 runs NB → KN (INVOIC
    // AHB 1.0b Kap. 3.1.4), a role no deployment holds, so nobody answers it here.
    CommandDescriptor {
        name: "gabi.rechnung.annehmen",
        permitted_roles: &[Marktrolle::Mgv],
        primary_pid: pid(31007),
        workflow: Some("gabi-gas-invoic"),
        payload: Payload::Keys(&[
            "ablehnungsgrund",
            "antwort_befunde",
            "antwort_code",
            "antwort_codeliste",
            "invoice_ref",
            "process_id",
            "remadv_pid",
            "remadv_ref",
        ]),
        dispatch: cmd_gabi_gas_rechnung_annehmen,
    },
    CommandDescriptor {
        name: "gabi.rechnung.ablehnen",
        permitted_roles: &[Marktrolle::Mgv],
        primary_pid: pid(31007),
        workflow: Some("gabi-gas-invoic"),
        payload: Payload::Keys(&[
            "ablehnungsgrund",
            "antwort_befunde",
            "antwort_code",
            "antwort_codeliste",
            "invoice_ref",
            "process_id",
            "remadv_pid",
            "remadv_ref",
        ]),
        dispatch: cmd_gabi_gas_rechnung_ablehnen,
    },
    CommandDescriptor {
        name: "gabi.allokationsliste.abonnieren",
        permitted_roles: &[Marktrolle::Lfg],
        primary_pid: pid(17110),
        workflow: Some(mako_gpke::allokationsliste::WORKFLOW_NAME),
        payload: Payload::Body,

        dispatch: cmd_gabi_allokationsliste_abonnieren,
    },
    // GNB side of the Abonnement der Allokationsliste Gas: the Ablehnung of a
    // received ORDERS 17110 Start Abo on ORDRSP 19110 out of `E_0803` /
    // `G_0001` (ORDRSP AHB 1.1b Kap. 4.2; EBD 4.3 Kap. 11.1.1).
    CommandDescriptor {
        name: mako_markt::commands::GABI_ALLOKATIONSLISTE_ABLEHNEN,
        permitted_roles: &[Marktrolle::Gnb],
        primary_pid: pid(19110),
        workflow: Some("gabi-gas-mmma"),
        payload: Payload::Body,

        dispatch: cmd_gabi_allokationsliste_ablehnen,
    },
    // ── GaBi Gas nomination (DVGW NOMINT/NOMRES) ───────────────────────────────
    // The Transportkunde nominates and the NB/MGV answers, so the two commands
    // sit on opposite roles: a Transportkunde nominates its gas day, and the operator that
    // received a nomination sends the NOMRES it owes.
    CommandDescriptor {
        name: "gabi.nominierung.senden",
        permitted_roles: &[Marktrolle::Tk],
        primary_pid: pid(70030),
        workflow: Some("gabi-gas-nomination"),
        payload: Payload::Keys(&[
            "empfaenger",
            "gastag",
            "korrigiert",
            "nomination_ref",
            "positionen",
            "pruefidentifikator",
        ]),
        dispatch: cmd_gabi_nominierung_senden,
    },
    CommandDescriptor {
        name: "gabi.nominierung.beantworten",
        permitted_roles: &[Marktrolle::Nb, Marktrolle::Mgv],
        primary_pid: pid(70036),
        workflow: Some("gabi-gas-nomination"),
        payload: Payload::Keys(&[
            "bestaetigte_positionen",
            "entscheidung",
            "gastag",
            "nomination_sender",
            "nomres_ref",
            "positionen",
            "pruefidentifikator",
            "responder",
        ]),
        dispatch: cmd_gabi_nominierung_beantworten,
    },
    // ── GaBi Gas Mehr-/Mindermengen (DVGW SSQNOT) ──────────────────────────────
    // NB an MGV: the Netzbetreiber reports its Netzkonto's Mehr-/Mindermenge
    // for an Abrechnungszeitraum.
    CommandDescriptor {
        name: "gabi.mehrmindermengen.melden",
        permitted_roles: &[Marktrolle::Nb],
        primary_pid: pid(70095),
        workflow: Some("gabi-gas-mehr-mindermengen"),
        payload: Payload::Keys(&[
            "marktgebietsverantwortlicher",
            "mehrmenge_kwh",
            "message_ref",
            "mindermenge_kwh",
            "netzkonto",
            "verfahren",
            "zeitraum_bis",
            "zeitraum_von",
        ]),
        dispatch: cmd_gabi_mehrmindermengen_melden,
    },
    // ── MABIS Bilanzkreisabrechnung ────────────────────────────────────────────
    CommandDescriptor {
        name: "mabis.abrechnung.einleiten",
        permitted_roles: &[Marktrolle::Bkv],
        primary_pid: pid(13003),
        workflow: Some("mabis-billing"),
        payload: Payload::Keys(&[
            "absender_mp_id",
            "biko_id",
            "bilanzierungsmonat",
            "mabis_zp_id",
            "message_ref",
            "pid",
            "version",
            "zeitreihe",
        ]),
        dispatch: cmd_mabis_abrechnung_einleiten,
    },
    CommandDescriptor {
        name: "mabis.abrechnung.daten-einreichen",
        permitted_roles: &[Marktrolle::Lf, Marktrolle::Nb, Marktrolle::Bkv],
        primary_pid: None,
        workflow: Some("mabis-billing"),
        payload: Payload::Body,

        dispatch: cmd_mabis_abrechnung_daten_einreichen,
    },
    CommandDescriptor {
        name: "mabis.summenzeitreihe.uebermitteln",
        permitted_roles: &[Marktrolle::Nb, Marktrolle::Uenb],
        primary_pid: pid(13003),
        workflow: Some("mabis-billing"),
        payload: Payload::Keys(&[
            "balancing_period",
            "bilanzierungsgebiet_id",
            "intervals",
            "mabis_zp_id",
            "obis_code",
            "pruefidentifikator",
            "receiver_mp_id",
            "sender_mp_id",
            "series",
            "version",
        ]),
        dispatch: cmd_mabis_summenzeitreihe_uebermitteln,
    },
    CommandDescriptor {
        name: "mabis.abrechnung.begleichen",
        permitted_roles: &[Marktrolle::Bkv, Marktrolle::Uenb],
        primary_pid: pid(13003),
        workflow: Some("mabis-billing"),
        payload: Payload::Keys(&["bilanzierungsmonat", "lauf", "mabis_zp_id"]),
        dispatch: cmd_mabis_abrechnung_begleichen,
    },
    CommandDescriptor {
        name: "mabis.profile.issue",
        permitted_roles: &[Marktrolle::Nb],
        primary_pid: pid(13010),
        workflow: Some("mabis-profile"),
        payload: Payload::Body,

        dispatch: cmd_mabis_profile_issue,
    },
    // BKV an NB: the Zuordnungsermächtigung 55071 / 55072 (MaBiS Kap. 10.2 /
    // 10.3); no Antwort follows.
    CommandDescriptor {
        name: "mabis.zuordnungsermaechtigung.uebermitteln",
        permitted_roles: &[Marktrolle::Bkv],
        primary_pid: pid(55071),
        workflow: Some("mabis-zp-lifecycle"),
        payload: Payload::Body,

        dispatch: cmd_mabis_zuordnungsermaechtigung_uebermitteln,
    },
    CommandDescriptor {
        name: "mabis.zp.request",
        permitted_roles: &[Marktrolle::Nb, Marktrolle::Uenb],
        primary_pid: pid(55062),
        workflow: Some("mabis-zp-lifecycle"),
        payload: Payload::Body,

        dispatch: cmd_mabis_zp_request,
    },
    CommandDescriptor {
        name: "mabis.list.order",
        permitted_roles: &[
            Marktrolle::Lf,
            Marktrolle::Nb,
            Marktrolle::Bkv,
            Marktrolle::Uenb,
        ],
        primary_pid: None,
        workflow: Some("mabis-anforderung"),
        payload: Payload::Body,

        dispatch: cmd_mabis_list_order,
    },
    CommandDescriptor {
        name: "mabis.aggregation.order",
        permitted_roles: &[Marktrolle::Bkv],
        primary_pid: pid(17207),
        workflow: Some("mabis-anforderung"),
        payload: Payload::Body,

        dispatch: cmd_mabis_aggregation_order,
    },
    // ── MaBiS Clearingverfahren — the two reply legs of a Clearingliste ───────
    //
    // Both answer the same Prüfidentifikator; the cluster is what differs, and
    // which one is owed follows from the whole-list Prüfschritte rather than
    // from the caller's choice of command.
    CommandDescriptor {
        name: "mabis.liste.korrigieren",
        permitted_roles: &[Marktrolle::Lf, Marktrolle::Nb],
        primary_pid: None,
        workflow: Some("mabis-listenabgleich"),
        payload: Payload::Keys(&[
            "anforderungsart",
            "listennummer",
            "pid",
            "positionen",
            "sender_mp_id",
            "sender_rolle",
        ]),
        dispatch: cmd_mabis_liste_korrigieren,
    },
    CommandDescriptor {
        name: "mabis.liste.ablehnen",
        permitted_roles: &[Marktrolle::Lf, Marktrolle::Nb],
        primary_pid: None,
        workflow: Some("mabis-listenabgleich"),
        payload: Payload::Keys(&[
            "abonnement_bestellt",
            "anforderungsart",
            "innerhalb_clearingphase",
            "listennummer",
            "mabis_zp_passt",
            "pid",
            "sender_mp_id",
            "sender_rolle",
            "version_zugelassen",
            "zeitraum_plausibel",
        ]),
        dispatch: cmd_mabis_liste_ablehnen,
    },
    CommandDescriptor {
        name: "mabis.liste.senden",
        permitted_roles: &[Marktrolle::Nb, Marktrolle::Uenb],
        primary_pid: None,
        workflow: Some("mabis-listenabgleich"),
        payload: Payload::Keys(&[
            "anforderungsart",
            "anfrage_referenz",
            "bilanzierungsmonat",
            "listennummer",
            "mabis_zp_id",
            "mitglieder",
            "pid",
            "receiver_mp_id",
            "zeitreihen_version",
        ]),
        dispatch: cmd_mabis_liste_senden,
    },
];

/// Resolve and validate the effective Marktrolle for a command.
///
/// Thin boundary wrapper: looks the command up in `COMMAND_REGISTRY`, parses
/// the asserted/configured role strings into typed [`Marktrolle`] values and
/// delegates the licensing policy to [`mako_engine::marktrolle::resolve_role`]
/// (single-permitted → inferred with any assertion ignored; multi-permitted →
/// assertion required + membership; cross-check against the startup
/// `--marktrollen` list, where an empty list rejects everything).
///
/// Returns the resolved Marktrolle code (e.g. `"LF"`) on success.
///
/// # Errors
///
/// See [`CommandError`] — the HTTP/MCP-visible error texts are unchanged.
pub fn validate_command(
    command: &str,
    asserted: Option<&str>,
    configured: &[String],
) -> Result<String, CommandError> {
    let permitted = COMMAND_REGISTRY
        .iter()
        .find(|d| d.name == command)
        .map(|d| d.permitted_roles)
        .ok_or(CommandError::UnknownCommand)?;

    // An asserted code that is not a known Marktrolle can never be in the
    // permitted set. For single-role commands the assertion is ignored anyway;
    // for multi-role commands it is a RoleNotPermitted — same as before typing.
    let command_role = |s: &str| match s {
        "UNB" | "UENB" => Some(Marktrolle::Uenb),
        _ => Marktrolle::from_code(s),
    };
    let asserted_role = match asserted.map(command_role) {
        None => None,
        Some(Some(r)) => Some(r),
        Some(None) => {
            if permitted.len() == 1 {
                None
            } else {
                return Err(CommandError::RoleNotPermitted);
            }
        }
    };

    // Unknown configured strings are dropped: they could never have matched a
    // permitted BDEW code before typing either.
    let configured_roles: DeploymentRoles =
        configured.iter().filter_map(|s| command_role(s)).collect();

    resolve_role(permitted, asserted_role, &configured_roles)
        .map(|role| role.as_code().to_owned())
        .map_err(|e| match e {
            LicensingError::MarktrolleRequired => CommandError::MarktrolleRequired,
            LicensingError::RoleNotPermitted => CommandError::RoleNotPermitted,
            LicensingError::RoleNotConfigured => CommandError::RoleNotConfigured,
        })
}

// ── Primary PID lookup ────────────────────────────────────────────────────────

/// Returns the primary Prüfidentifikator for a command name.
///
/// Used to populate the Cedar `CommandResource.pid` attribute so that
/// operator ABAC policies can restrict specific API keys to specific PIDs.
/// Returns `None` for unknown commands and for commands that carry no single
/// outbound PID (e.g. REST-only replay sinks or multi-PID ORDERS flows);
/// Cedar call sites map that to the policy-visible `0` sentinel.
///
/// Data is read from [`COMMAND_REGISTRY`] so there is no third parallel data
/// structure to maintain.
pub(crate) fn command_primary_pid(command: &str) -> Option<Pruefidentifikator> {
    COMMAND_REGISTRY
        .iter()
        .find(|d| d.name == command)
        .and_then(|d| d.primary_pid)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Every command name a service dispatches over `POST /api/v1/commands`
    /// (the shared list in `mako_markt::commands`) must be registered here.
    ///
    /// The drift guard for the `processd` → `makod` boundary: a name no registry
    /// entry matches is an HTTP 422 on every auto-STP answer it carries.
    #[test]
    fn all_service_dispatched_commands_are_registered() {
        for name in mako_markt::commands::DISPATCHED_BY_SERVICES {
            assert!(
                COMMAND_REGISTRY.iter().any(|d| d.name == *name),
                "command {name:?} is dispatched by a service (mako_markt::commands) \
                 but not registered in COMMAND_REGISTRY"
            );
        }
    }

    /// The service reference's command table must list every registry entry.
    ///
    /// It is what an integrator reads to find a command name; a name that is
    /// only in the code is a command nobody can discover.
    #[test]
    fn every_command_is_in_the_service_reference() {
        let doc = std::fs::read_to_string(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../../site/content/docs/services/makod.md"
        ))
        .expect("site/content/docs/services/makod.md");
        let missing: Vec<&str> = COMMAND_REGISTRY
            .iter()
            .map(|d| d.name)
            .filter(|n| !doc.contains(&format!("`{n}`")))
            .collect();
        assert!(
            missing.is_empty(),
            "these commands are registered but absent from the \"Command registry\" table \
             in site/content/docs/services/makod.md: {missing:?}"
        );
    }

    /// …and the table must list no command the registry does not have.
    ///
    /// The other direction, and the one that outlives a deletion: a command
    /// removed from the registry leaves its documentation behind, and an
    /// integrator following the table gets a 422 from a name the reference
    /// still describes with roles, PIDs and a payload. Six `wim.gas.*` rows
    /// survived the WiM Strom/Gas unification that way.
    ///
    /// Scoped to the table rows (`| \`name\` |`) so prose may still discuss a
    /// command family, and to the prefixes that name a `makod` command so the
    /// scan does not pick up agent procedures or MCP server keys.
    #[test]
    fn the_service_reference_names_no_command_the_registry_lacks() {
        let doc = std::fs::read_to_string(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../../site/content/docs/services/makod.md"
        ))
        .expect("site/content/docs/services/makod.md");
        const FAMILIES: &[&str] = &[
            "gpke.",
            "geli.",
            "wim.",
            "mabis.",
            "gabi.",
            "invoic.",
            "redispatch.",
        ];
        let mut ghosts: Vec<String> = Vec::new();
        for line in doc.lines() {
            let trimmed = line.trim_start();
            let Some(rest) = trimmed.strip_prefix("| `") else {
                continue;
            };
            let Some(end) = rest.find('`') else { continue };
            let name = &rest[..end];
            if !FAMILIES.iter().any(|f| name.starts_with(f)) {
                continue;
            }
            if !COMMAND_REGISTRY.iter().any(|d| d.name == name) {
                ghosts.push(name.to_owned());
            }
        }
        ghosts.sort_unstable();
        ghosts.dedup();
        assert!(
            ghosts.is_empty(),
            "the command table in site/content/docs/services/makod.md documents commands \
             `makod` does not register, so a caller following it gets a 422: {ghosts:?}"
        );
    }

    /// Registry names must be unique — `dispatch_command` and
    /// `validate_command` both take the first match.
    #[test]
    fn registry_names_are_unique() {
        let mut seen = std::collections::HashSet::new();
        for d in COMMAND_REGISTRY {
            assert!(seen.insert(d.name), "duplicate registry entry {:?}", d.name);
        }
    }

    /// PID 31004 Stornorechnung is dispatched under the **Sparte-neutral**
    /// Every outbound INVOIC command is reachable by the role that issues it.
    ///
    /// The role a caller asserts is checked against the deployment's licensed
    /// roles for any command permitted to more than one — so a descriptor that
    /// names the wrong role does not merely mislabel the sender, it locks the
    /// issuing party out of its own invoice. Two cases here are inverted from
    /// the obvious one: PID 31009 is issued by the **MSB**, and the three gas
    /// invoices are issued by a **GNB**.
    #[test]
    fn every_outbound_invoic_permits_the_role_that_issues_it() {
        let roles = |name: &str| {
            COMMAND_REGISTRY
                .iter()
                .find(|d| d.name == name)
                .unwrap_or_else(|| panic!("{name} must be registered"))
                .permitted_roles
        };

        // PID 31009 — the Messstellenbetreiber is the sender in all seven of
        // its Anwendungsfälle (PID overview 4.0). A `--marktrollen MSB`
        // deployment must be able to send it.
        assert_eq!(roles("wim.msb-rechnung.stellen"), &[Marktrolle::Msb]);

        // The gas invoices: a gas network operator is licensed as GNB.
        for name in [
            "invoic.nne-abschlag.stellen",
            "invoic.nne.stellen",
            "invoic.sonstige-leistung.stellen",
        ] {
            assert!(
                roles(name).contains(&Marktrolle::Gnb),
                "{name} carries a gas invoice and must permit the GNB role"
            );
        }
    }

    /// The storno commands are `invoic.stornorechnung.*`, bound to PID 31004 and
    /// reachable by both Strom (NB) and Gas (GNB) receivers. PID 31004 is
    /// Sparte-neutral (INVOIC AHB Kap. 3.1.2), so a `wim.gas.*` name would mislabel
    /// every Strom storno as Gas.
    #[test]
    fn storno_command_is_sparte_neutral() {
        for name in [
            "invoic.stornorechnung.annehmen",
            "invoic.stornorechnung.ablehnen",
        ] {
            let d = COMMAND_REGISTRY
                .iter()
                .find(|d| d.name == name)
                .unwrap_or_else(|| panic!("{name} must be registered"));
            assert_eq!(d.primary_pid, pid(31004), "{name} must bind PID 31004");
            assert!(
                d.permitted_roles.contains(&Marktrolle::Nb)
                    && d.permitted_roles.contains(&Marktrolle::Gnb),
                "{name} must permit both Strom (Nb) and Gas (Gnb) receivers"
            );
        }
        assert!(
            !COMMAND_REGISTRY
                .iter()
                .any(|d| d.name.starts_with("wim.gas.stornorechnung")),
            "a Gas-only storno command name would mislabel every Strom storno"
        );
    }
}
