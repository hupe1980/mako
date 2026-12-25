//! The `de.mako.engine.process.initiated` contract for an **LF-answered Vorgang**.
//!
//! Nine inbound Prüfidentifikatoren put a supplier in the answering seat, split
//! across two Festlegungen — GPKE Strom (`mako-gpke`) and GeLi Gas
//! (`mako-geli-gas`) — but answered by **one** decision path in `processd`.
//! The workflows differ per Sparte; the facts their notification must carry do
//! not, because [`mako_pruefung`]'s trees branch on the same five `SG4`
//! elements whichever Festlegung the message came from.
//!
//! So the contract lives here rather than in either workflow crate: both depend
//! on `mako-engine` already, and a payload built twice is a payload that drifts.
//! A Gas payload without the Transaktionsgrundergänzung escalates every Gas walk
//! at Prüfschritt 10.
//!
//! [`mako_pruefung`]: https://docs.rs/mako-pruefung
//!
//! # Absent is not null
//!
//! [`LfVorgangsdaten::process_initiated`] omits a field the message did not
//! carry instead of writing `null`. A consumer that tests *presence* — and
//! `DTM+471` is exactly such a test, because its presence **is** the answer to
//! `E_0614` Prüfschritt 60 — reads `Some(Value::Null)` as „present", and every
//! Kündigung then looks like one „zum nächstmöglichen Termin": the branch that
//! may not be refused for Vertragsbindung.

use crate::outbox::PendingOutbox;
use crate::types::{MaLo, MarktpartnerCode, Pruefidentifikator};

/// A confirmed future assignment displaced by an earlier supplier start.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct DisplacedSupplier {
    /// Earlier Anmeldung whose confirmed assignment matches this LFZ.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub original_application: Option<crate::ids::ProcessId>,
    /// LFZ receiving the Aufhebung.
    pub supplier: crate::types::MarktpartnerCode,
    /// Marktlokation or specific Tranche of the confirmed assignment.
    pub location: crate::types::MaLo,
    /// True for a named Tranche (Strom LOC+Z21).
    pub tranche: bool,
    /// Originally confirmed start, YYYY-MM-DD.
    pub start: String,
}

/// The LFZ notices owed by one confirmed Anmeldung and their common sending deadline.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct DisplacedAssignments {
    /// Each recipient and original start, frozen at confirmation.
    pub assignments: Vec<DisplacedSupplier>,
    /// End of the published sending window.
    #[serde(with = "time::serde::rfc3339")]
    pub due_at: time::OffsetDateTime,
}

/// Exclusive supply end and its reason (UTILMD AHB Strom 2.2, chap. 8.2, pp. 65–66; Gas 1.2, chap. 5.6, pp. 44–46).
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct FixedSupplyTerm {
    /// German civil day at which supply ends, YYYYMMDD.
    pub end: String,
    /// E01 or E03, carried in STS+7 on Strom and STS+Z17 on Gas.
    pub reason: String,
}

/// Whom the LFA confirmed a termination to.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BestaetigtGegenueber {
    /// `SG4 DTM+Z05` „gegenüber Kunde bestätigtes Kündigungsdatum".
    Kunde,
    /// `SG4 DTM+Z06` „gegenüber Lieferant bestätigtes Kündigungsdatum".
    Lieferant,
}

/// The contract facts an Ablehnung Kündigung (55018, 44018) states beside its
/// code. processd writes them, makod's command door reads them, and
/// [`Self::pruefe`] is the one rule on which code states which.
#[derive(Debug, Clone, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct Kuendigungsangaben {
    /// The end of supply the LFA has already confirmed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bestaetigtes_ende: Option<time::Date>,
    /// Whom it was confirmed to.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bestaetigt_gegenueber: Option<BestaetigtGegenueber>,
    /// `SG4 DTM+157` — the date the contract can still be terminated to on the
    /// day the answer goes out (Hinweis `[581]`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub abweichender_termin: Option<time::Date>,
    /// `SG4 DTM+Z01`. A Frist to a Termin (`03MT`) runs to
    /// [`Self::abweichender_termin`], which `SG4 DTM+Z10` restates.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub kuendigungsfrist: Option<crate::payload::Kuendigungsfrist>,
}

impl Kuendigungsangaben {
    /// The keys, as commands and the approval queue name them.
    pub const ENDE: [&'static str; 2] = ["bestaetigtes_ende", "bestaetigt_gegenueber"];
    /// See [`Self::ENDE`].
    pub const KUENDBARKEIT: [&'static str; 2] = ["abweichender_termin", "kuendigungsfrist"];

    /// The facts the answer to `request_pid` under `code` must state.
    ///
    /// Strom: the confirmed end beside `A04`/`A05`/`A13`/`A14` (`[351]`), the
    /// next possible date and the Frist beside `A05`/`A06`/`A14`/`A15`
    /// (`[352]`) — UTILMD AHB Strom 2.2 Kap. 8.1, S. 59–61. Gas: the confirmed
    /// end beside `Z34` (`[15]`), date and Frist beside `Z12` (`[16]`) —
    /// UTILMD AHB Gas 1.2 Kap. 5.3, S. 30–32.
    #[must_use]
    pub fn pflicht(request_pid: u32, code: &str) -> Vec<&'static str> {
        let (ende, kuendbarkeit) = match request_pid {
            55_016 => (
                matches!(code, "A04" | "A05" | "A13" | "A14"),
                matches!(code, "A05" | "A06" | "A14" | "A15"),
            ),
            44_016 => (code == "Z34", code == "Z12"),
            _ => (false, false),
        };
        let mut felder = Vec::new();
        if ende {
            felder.extend(Self::ENDE);
        }
        if kuendbarkeit {
            felder.extend(Self::KUENDBARKEIT);
        }
        felder
    }

    /// Keep what the answer under `code` states and drop the rest. A Gas `Z12`
    /// keeps a confirmed end it does not have to state (Soll, `[17]`).
    #[must_use]
    pub fn fuer(mut self, request_pid: u32, code: &str) -> Self {
        let pflicht = Self::pflicht(request_pid, code);
        // Half a pair says nothing the segment could carry.
        let soll = (request_pid, code) == (44_016, "Z12")
            && self.bestaetigtes_ende.is_some()
            && self.bestaetigt_gegenueber.is_some();
        if !soll && !pflicht.contains(&Self::ENDE[0]) {
            self.bestaetigtes_ende = None;
            self.bestaetigt_gegenueber = None;
        }
        if !pflicht.contains(&Self::KUENDBARKEIT[0]) {
            self.abweichender_termin = None;
            self.kuendigungsfrist = None;
        }
        self
    }

    /// The facts of [`Self::pflicht`] this holds none of.
    #[must_use]
    pub fn fehlt(&self, request_pid: u32, code: &str) -> Vec<&'static str> {
        Self::pflicht(request_pid, code)
            .into_iter()
            .filter(|f| match *f {
                "bestaetigtes_ende" => self.bestaetigtes_ende.is_none(),
                "bestaetigt_gegenueber" => self.bestaetigt_gegenueber.is_none(),
                "abweichender_termin" => self.abweichender_termin.is_none(),
                _ => self.kuendigungsfrist.is_none(),
            })
            .collect()
    }

    /// Whether the answer to `request_pid` under `code` may go out with these
    /// facts.
    ///
    /// # Errors
    ///
    /// Names the missing or surplus fact, or a Strom Frist to the end of a
    /// month, quarter, half-year or year whose date is no Monatserster
    /// (`[85]`/`[87]`).
    pub fn pruefe(&self, request_pid: u32, code: &str) -> Result<(), String> {
        let column = if request_pid == 44_016 {
            "UTILMD AHB Gas 1.2 Kap. 5.3, S. 30–32"
        } else {
            "UTILMD AHB Strom 2.2 Kap. 8.1, S. 59–61"
        };
        let fehlt = self.fehlt(request_pid, code);
        if !fehlt.is_empty() {
            return Err(format!(
                "an Ablehnung Kündigung with {code} states {} ({column})",
                fehlt.join(", ")
            ));
        }
        if self.clone().fuer(request_pid, code) != *self {
            return Err(format!(
                "an Ablehnung Kündigung with {code} does not carry every contract fact stated \
                 beside it ({column})"
            ));
        }
        if let (55_016, Some(termin), Some(frist)) = (
            request_pid,
            self.abweichender_termin,
            &self.kuendigungsfrist,
        ) && frist.endet_mit_monat()
            && termin.day() != 1
        {
            return Err(format!(
                "the Kündigungsfrist {} runs to the end of a month, so abweichender_termin is a \
                 Monatserster, not {termin} ({column}, [85], [87])",
                frist.as_str()
            ));
        }
        Ok(())
    }

    /// Write the facts into the outbound payload.
    pub fn trage_ein(&self, payload: &mut crate::payload::UtilmdPayload) {
        if let (Some(ende), Some(gegenueber)) = (self.bestaetigtes_ende, self.bestaetigt_gegenueber)
        {
            let ende = Some(ende.to_string());
            match gegenueber {
                BestaetigtGegenueber::Kunde => payload.kunde_bestaetigtes_ende = ende,
                BestaetigtGegenueber::Lieferant => payload.lieferant_bestaetigtes_ende = ende,
            }
        }
        if let Some(termin) = self.abweichender_termin {
            payload.process_date = Some(termin.to_string());
            payload.dtm_qualifier = Some("157".to_owned());
            payload.kuendigungstermin = self
                .kuendigungsfrist
                .as_ref()
                .filter(|f| f.nennt_termin())
                .map(|_| crate::payload::Kuendigungstermin::am(termin));
        }
        payload.kuendigungsfrist.clone_from(&self.kuendigungsfrist);
    }
}

/// The `SG4` facts an LF-answered Vorgang carries beyond its Lokations-ID.
///
/// Every LF tree branches on at least one of them, so a
/// `de.mako.engine.process.initiated` that omits them cannot be walked: the
/// Transaktionsgrundergänzung picks the code range, the Transaktionsgrund picks
/// the branch, `DTM+154` starts `E_0624`'s own Frist and `DTM+471` decides
/// whether `E_0614` may refuse for Vertragsbindung at all.
///
/// Kept in one type so the Strom and Gas workflows cannot drift apart on what
/// they publish, and so a new fact is added once.
#[derive(Debug, Clone, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(default)]
pub struct LfVorgangsdaten {
    /// LF statements from 44001 that the GNB must restate on 44002 (UTILMD AHB Gas 1.2, chapter 5.6, pp. 46–65).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub gas_anmeldung: Option<Box<GasAnmeldefakten>>,
    /// `SG4 STS+7` DE 9013 element 2 — `Z33`, `ZQ7`, `ZT0`, `E01`, `E03`, …
    pub transaktionsgrund: Option<String>,
    /// `SG4 STS+7` DE 9013 element 3 — `ZW3` / `ZW4` / `ZW5` / `ZAP`.
    pub transaktionsgrund_ergaenzung: Option<String>,
    /// `SG4 IDE+24` DE 7402 — the sender's Vorgangsnummer.
    ///
    /// The answer references it in `SG4 RFF+TN`; it is never reused as the
    /// answer's own `IDE+24`, which the MIG requires to be globally unique.
    pub vorgangsnummer: Option<String>,
    /// `SG4 DTM+154` — ÜT der Lieferanmeldung des LFN, on a 55010.
    ///
    /// `E_0624` Prüfschritt 5 measures its own Frist from it and answers `A43`
    /// when the NB asked too late.
    pub uet_lieferanmeldung: Option<String>,
    /// `SG4 DTM+471` — „Ende zum nächstmöglichen Termin", on a 55016 / 44016.
    ///
    /// Present **instead of** `DTM+93`. `E_0614` Prüfschritt 60 branches on
    /// which of the two arrived, and only the fixed date may be refused for
    /// Vertragsbindung — so this field's *presence* is load-bearing and it is
    /// omitted, never nulled, when the message carried a fixed date.
    pub naechstmoeglicher_termin: Option<String>,
    /// `SG4 DTM+158` — the Bilanzierungsbeginn, `YYYYMMDD`, on a Gas 44013.
    ///
    /// The Bestätigung EoG 44014 restates it: UTILMD AHB Gas 1.2 Kap. 5.9
    /// makes `DTM+158` Muss there wherever `DTM+93` is absent (Bedingung
    /// `[18]`), and the answering LF has no other source for the date.
    pub bilanzierungsbeginn: Option<String>,
    /// A Gas 44008 repeats the original DTM+159 (UTILMD AHB Gas 1.2 ch. 5.4, p. 37).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub balancing_end: Option<String>,
    /// `SG12 NAD+Z09` `C080` — „Kunde des LF", the customer name the request
    /// carries, joined from the composite's up-to-five DE 3036 components.
    ///
    /// `E_0624` Prüfschritt 50 („Ist der Kunde aus der Anfrage zur Beendigung
    /// der Zuordnung identisch mit dem Kunden beim LFA?") is answerable only
    /// from this: the UTILMD AHB marks the segment **Muss** on a 55010 whose
    /// Transaktionsgrundergänzung is `ZW4`/`ZAP` (Bedingung `[279]`), and
    /// Bedingung `[572]` says what it is — „Kundenname aus Anmeldung Lieferant
    /// neu". Without it the whole Ein-/Auszug arm (`A32`/`A33`/`A34`)
    /// escalates, which is a large share of all switches.
    pub kunde_name: Option<String>,
    /// `SG12 NAD+Z09` `C080` DE 3045 — the Namensformat: `Z01` Struktur von
    /// Personennamen, `Z02` Struktur der Firmenbezeichnung.
    ///
    /// It says how to read [`Self::kunde_name`]: five interchangeable
    /// components are a person (Nachname, Vorname, …) under `Z01` and a company
    /// name under `Z02`, and a comparison that ignores the difference matches a
    /// person against a company.
    pub kunde_namensformat: Option<String>,
    /// `SG12 NAD+VY` DE 3039 — the **Neulieferant**'s MP-ID (Bedingung `[567]`).
    ///
    /// The 55010 is the only message that names the LFN to the LFA before the
    /// switch completes; it is what reconciles an Anfrage against a Kündigung
    /// the LFA already answered.
    pub lfn_mp_id: Option<String>,
    /// `SG4 DTM+206` — the Geräteausbauzeitpunkt of a 55007 under `Z33`
    /// (Bedingung `[79]`), `YYYYMMDD`. The LF's 55008 restates it: the same
    /// Bedingung makes it Muss there.
    pub geraeteausbaudatum: Option<String>,
}

/// Facts supplied by the LF on its Gas 44001.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct GasAnmeldefakten {
    /// Original SG4 DTM+93 and STS+Z17 end reason.
    pub fixed_term: Option<FixedSupplyTerm>,
    /// The LF's groups restated on the confirmation.
    pub stammdaten: crate::payload::Stammdaten,
}

impl LfVorgangsdaten {
    /// The `de.mako.engine.process.initiated` notification for an inbound Vorgang.
    ///
    /// Without it `processd`'s LF module never sees the message: `makod`
    /// delivers a CloudEvent only for an outbox entry, and an APERAK is a
    /// technical acknowledgement, not a business notification.
    ///
    /// `extra` merges Sparte-specific facts that other consumers need — the
    /// Gas Bilanzierungsmethode, Fallgruppe and Gasqualität `marktd` folds into
    /// the Marktlokation. Keys it does not set are left alone, so an `extra`
    /// can never silently drop a fact a tree branches on.
    ///
    /// # Panics
    ///
    /// Never in practice: the panic guards the `json!` literal below, which is
    /// an object by construction.
    #[must_use]
    pub fn process_initiated(
        &self,
        pid: Pruefidentifikator,
        malo_id: &MaLo,
        sender: &MarktpartnerCode,
        receiver: &MarktpartnerCode,
        process_date: &str,
        extra: &serde_json::Value,
    ) -> PendingOutbox {
        let mut payload = serde_json::json!({
            "pid":           pid.as_u32(),
            "malo_id":       malo_id.as_str(),
            "sender":        sender.as_str(),
            "receiver":      receiver.as_str(),
            // On the Gas LF's Anmeldung and Abmeldung the addressed GNB owns the supply record.
            "grid_operator": if matches!(pid.as_u32(), 44_001 | 44_004) {receiver.as_str()} else {sender.as_str()},
            "process_date":  process_date,
            "termin":        process_date,
        });

        // Absent, not null — see the module docs.
        let obj = payload.as_object_mut().expect("json! built an object");
        let mut set = |key: &str, value: &Option<String>| {
            if let Some(v) = value {
                obj.insert(key.to_owned(), serde_json::Value::String(v.clone()));
            }
        };
        set("transaktionsgrund", &self.transaktionsgrund);
        set(
            "transaktionsgrund_ergaenzung",
            &self.transaktionsgrund_ergaenzung,
        );
        set("vorgangsnummer", &self.vorgangsnummer);
        set("uet_lieferanmeldung", &self.uet_lieferanmeldung);
        set("naechstmoeglicher_termin", &self.naechstmoeglicher_termin);
        set("bilanzierungsbeginn", &self.bilanzierungsbeginn);
        set("balancing_end", &self.balancing_end);
        set("kunde_name", &self.kunde_name);
        set("kunde_namensformat", &self.kunde_namensformat);
        set("lfn_mp_id", &self.lfn_mp_id);
        set("geraeteausbaudatum", &self.geraeteausbaudatum);

        if let Some(term) = self
            .gas_anmeldung
            .as_deref()
            .and_then(|f| f.fixed_term.as_ref())
        {
            obj.insert("fixed_term".into(), serde_json::json!(term));
        }
        if let Some(extra) = extra.as_object() {
            for (k, v) in extra {
                obj.entry(k.clone()).or_insert_with(|| v.clone());
            }
        }

        PendingOutbox::new("ProcessInitiated", receiver.as_str(), payload)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn outbox(vorgang: &LfVorgangsdaten, extra: &serde_json::Value) -> serde_json::Value {
        vorgang
            .process_initiated(
                Pruefidentifikator::new(55_016).expect("valid PID"),
                &MaLo::new("51238696012"),
                &MarktpartnerCode::new("9900357000004"),
                &MarktpartnerCode::new("9900000000001"),
                "20260901",
                extra,
            )
            .payload
            .clone()
    }

    /// A fact the message did not carry is **absent**, not `null`. `DTM+471`'s
    /// presence is the answer to `E_0614` Prüfschritt 60, so a `null` there
    /// reads as „Kündigung zum nächstmöglichen Termin" — the branch that may
    /// never be refused for Vertragsbindung.
    #[test]
    fn a_missing_fact_is_absent_rather_than_null() {
        let p = outbox(&LfVorgangsdaten::default(), &serde_json::Value::Null);
        for key in [
            "transaktionsgrund",
            "transaktionsgrund_ergaenzung",
            "vorgangsnummer",
            "uet_lieferanmeldung",
            "naechstmoeglicher_termin",
            "bilanzierungsbeginn",
            "balancing_end",
            "kunde_name",
            "kunde_namensformat",
            "lfn_mp_id",
        ] {
            assert!(p.get(key).is_none(), "{key} must be absent, got {p:#}");
        }
    }

    /// Every fact the trees branch on reaches the payload.
    #[test]
    fn every_branching_fact_is_carried() {
        let p = outbox(
            &LfVorgangsdaten {
                gas_anmeldung: None,
                transaktionsgrund: Some("E03".into()),
                transaktionsgrund_ergaenzung: Some("ZW4".into()),
                vorgangsnummer: Some("NNV1234".into()),
                uet_lieferanmeldung: Some("20260820".into()),
                naechstmoeglicher_termin: Some("20261231".into()),
                bilanzierungsbeginn: Some("20261201".into()),
                balancing_end: Some("20270101".into()),
                kunde_name: Some("Mustermann Erika".into()),
                kunde_namensformat: Some("Z01".into()),
                lfn_mp_id: Some("9900357000004".into()),
                geraeteausbaudatum: Some("20261130".into()),
            },
            &serde_json::Value::Null,
        );
        assert_eq!(p["geraeteausbaudatum"], "20261130");
        assert_eq!(p["transaktionsgrund"], "E03");
        assert_eq!(p["transaktionsgrund_ergaenzung"], "ZW4");
        assert_eq!(p["vorgangsnummer"], "NNV1234");
        assert_eq!(p["uet_lieferanmeldung"], "20260820");
        assert_eq!(p["naechstmoeglicher_termin"], "20261231");
        assert_eq!(p["bilanzierungsbeginn"], "20261201");
        assert_eq!(p["balancing_end"], "20270101");
        assert_eq!(p["kunde_name"], "Mustermann Erika");
        assert_eq!(p["kunde_namensformat"], "Z01");
        assert_eq!(p["lfn_mp_id"], "9900357000004");
    }

    /// Sparte-specific facts ride along, and cannot displace a fact a tree
    /// branches on.
    #[test]
    fn extras_are_merged_without_overwriting() {
        let p = outbox(
            &LfVorgangsdaten {
                transaktionsgrund: Some("E03".into()),
                ..LfVorgangsdaten::default()
            },
            &serde_json::json!({
                "bilanzierungsmethode": "SLP",
                "gasqualitaet":         "H-Gas",
                "transaktionsgrund":    "SHOULD-NOT-WIN",
            }),
        );
        assert_eq!(p["bilanzierungsmethode"], "SLP");
        assert_eq!(p["gasqualitaet"], "H-Gas");
        assert_eq!(p["transaktionsgrund"], "E03");
    }

    /// The notification is addressed to us — the party that must answer.
    #[test]
    fn the_notification_is_addressed_to_the_answering_party() {
        let ob = LfVorgangsdaten::default().process_initiated(
            Pruefidentifikator::new(55_007).expect("valid PID"),
            &MaLo::new("51238696012"),
            &MarktpartnerCode::new("9900357000004"),
            &MarktpartnerCode::new("9900000000001"),
            "20260901",
            &serde_json::Value::Null,
        );
        assert_eq!(&*ob.recipient, "9900000000001");
        assert_eq!(ob.payload["grid_operator"], "9900357000004");
    }
}
