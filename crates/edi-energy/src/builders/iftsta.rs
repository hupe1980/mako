//! [`IftstaBuilder`] — fluent type-safe builder for IFTSTA messages.

use std::marker::PhantomData;

use edifact::OwnedSegment;

use crate::AgencyCode;
use crate::{Error, Release};

use super::{Set, Unset};

#[derive(Debug, Clone)]
struct IftstaBuilderInner {
    release: Release,
    sender_id: Option<String>,
    receiver_id: Option<String>,
    sender_agency: Option<AgencyCode>,
    receiver_agency: Option<AgencyCode>,
    message_ref: String,
    document_code: String,
    document_id: Option<String>,
    document_date: Option<String>,
    // WiM status (SG14/SG15) — only emitted when set (e.g. 21042 Umsetzungsstatus).
    pruefidentifikator: Option<u32>,
    sts_category: Option<String>,
    sts_reason: Option<String>,
    sts_pruefschritt: Option<String>,
    sts_codeliste: Option<String>,
    meldepunkt: Option<String>,
    marktlokation: Option<String>,
    preisreferenz: Option<(&'static str, String)>,
    leistungsbeginn: Option<String>,
    vorgangsnummer: Option<String>,
    business_reference: Option<(&'static str, String)>,
    vertragsende: Option<String>,
    referenz_nachricht: Option<String>,
    referenz_vorgang: Option<String>,
    fertigstellung: Option<String>,
    freitext: Option<String>,
}

/// Fluent builder for `IFTSTA` (International Multimodal Status Report) messages.
///
/// # Type-state
///
/// [`build`](IftstaBuilder::build) is only available once both
/// [`sender`](IftstaBuilder::sender) and [`receiver`](IftstaBuilder::receiver)
/// have been called.
///
/// # Example
///
/// ```rust,no_run
/// use edi_energy::Release;
/// use edi_energy::builders::IftstaBuilder;
///
/// let msg = IftstaBuilder::new(Release::new("2.0g"))
///     .sender("4012345000023")
///     .receiver("9900357000004")
///     .document_id("00021000")
///     .build()?;
///
/// assert_eq!(msg.sender().unwrap().party_id.as_deref(), Some("4012345000023"));
/// # Ok::<(), edi_energy::Error>(())
/// ```
#[derive(Debug, Clone)]
#[must_use = "Builder must be consumed via .build() or .serialize()"]
pub struct IftstaBuilder<S = Unset, R = Unset> {
    _ph: PhantomData<fn() -> (S, R)>,
    inner: IftstaBuilderInner,
}

impl IftstaBuilder<Unset, Unset> {
    /// Create a builder targeting the given EDI@Energy release.
    pub fn new(release: Release) -> Self {
        Self {
            _ph: PhantomData,
            inner: IftstaBuilderInner {
                release,
                sender_id: None,
                receiver_id: None,
                sender_agency: None,
                receiver_agency: None,
                message_ref: "1".to_owned(),
                document_code: "Z03".to_owned(),
                document_id: None,
                document_date: None,
                pruefidentifikator: None,
                sts_category: None,
                sts_reason: None,
                sts_pruefschritt: None,
                sts_codeliste: None,
                meldepunkt: None,
                marktlokation: None,
                preisreferenz: None,
                leistungsbeginn: None,
                vorgangsnummer: None,
                business_reference: None,
                vertragsende: None,
                referenz_nachricht: None,
                referenz_vorgang: None,
                fertigstellung: None,
                freitext: None,
            },
        }
    }
}

impl<S, R> IftstaBuilder<S, R> {
    fn transition<S2, R2>(self) -> IftstaBuilder<S2, R2> {
        IftstaBuilder {
            _ph: PhantomData,
            inner: self.inner,
        }
    }

    /// Set the message sender's market-participant identifier.
    pub fn sender(mut self, id: impl Into<String>) -> IftstaBuilder<Set, R> {
        self.inner.sender_id = Some(id.into());
        self.transition()
    }

    /// Set the message recipient's market-participant identifier.
    pub fn receiver(mut self, id: impl Into<String>) -> IftstaBuilder<S, Set> {
        self.inner.receiver_id = Some(id.into());
        self.transition()
    }

    /// Override the agency code for the sender's party identifier.
    ///
    /// Leave unset and the agency is derived from the MP-ID itself —
    /// [`AgencyCode::for_mp_id`]: `99…` → BDEW `293`, `98…` → DVGW `332`, any
    /// other 13-digit code → GS1 `9`. Override only for a party whose
    /// registered code list differs from what its number implies.
    pub fn sender_agency(mut self, agency: crate::AgencyCode) -> Self {
        self.inner.sender_agency = Some(agency);
        self
    }

    /// Override the agency code for the receiver's party identifier.
    ///
    /// Derived from the MP-ID when unset — see
    /// [`sender_agency`](Self::sender_agency).
    pub fn receiver_agency(mut self, agency: crate::AgencyCode) -> Self {
        self.inner.receiver_agency = Some(agency);
        self
    }

    /// Set the BGM document identifier (Dokumentennummer).
    pub fn document_id(mut self, id: impl Into<String>) -> Self {
        self.inner.document_id = Some(id.into());
        self
    }

    /// Override the BGM document type code.  Defaults to `"Z03"`.
    pub fn document_code(mut self, code: impl Into<String>) -> Self {
        self.inner.document_code = code.into();
        self
    }

    /// Override the message reference number.  Defaults to `"1"`.
    pub fn message_ref(mut self, reference: impl Into<String>) -> Self {
        self.inner.message_ref = reference.into();
        self
    }

    /// Set the document date for DTM+137 — the UTC instant `CCYYMMDDHHMM`
    /// (format 303, optionally `+00`); a bare `CCYYMMDD` is refused with
    /// [`Error::DtmNotAnInstant`](crate::Error::DtmNotAnInstant).
    pub fn document_date(mut self, date: impl Into<String>) -> Self {
        self.inner.document_date = Some(date.into());
        self
    }

    /// Set the `WiM` Prüfidentifikator, emitted as SG15 `RFF+Z13:<pid>`
    /// (e.g. `21042` — `WiM` / Umsetzungsstatus). Also stamped on the parsed
    /// message so `detect_pruefidentifikator()` and AHB validation resolve it.
    pub fn pruefidentifikator(mut self, pid: u32) -> Self {
        self.inner.pruefidentifikator = Some(pid);
        self
    }

    /// Set the SG15 `STS` status: DE9015 category + DE4405 reason
    /// (e.g. `("Z21", "105")` = „Bestellung / beendet" for UC 4.4).
    pub fn status(mut self, category: impl Into<String>, reason: impl Into<String>) -> Self {
        self.inner.sts_category = Some(category.into());
        self.inner.sts_reason = Some(reason.into());
        self
    }

    /// Set the SG15 `STS` Prüfschritt code (DE 9013) and the Codeliste it comes
    /// from (DE 1131).
    ///
    /// Both together, never one alone: an Antwortcode means different things in
    /// different Entscheidungsbäume, so DE 1131 is what makes DE 9013 readable.
    /// The Ersteinbau iMS answers (21030/21031) carry `E_0233` here — the
    /// Zustimmung cluster on 21030, the Ablehnung cluster on 21031 (IFTSTA AHB
    /// 2.1 Kap. 6.7, Bedingungen `[47]`/`[48]`).
    pub fn pruefschritt(mut self, code: impl Into<String>, codeliste: impl Into<String>) -> Self {
        self.inner.sts_pruefschritt = Some(code.into());
        self.inner.sts_codeliste = Some(codeliste.into());
        self
    }

    /// Set the SG15 `STS` DE 9013 alone, where the Anwendungsfall fixes the
    /// code and names no Codeliste — the 21013 „Statusmeldung MSBN / MSBA /
    /// LF" carries `STS+Z10+Z13+E17` (IFTSTA AHB 2.1 Kap. 6.2).
    pub fn status_code(mut self, code: impl Into<String>) -> Self {
        self.inner.sts_pruefschritt = Some(code.into());
        self.inner.sts_codeliste = None;
        self
    }

    /// Set the SG14 `LOC+172` Meldepunkt — the Zählpunktbezeichnung of the
    /// Messlokation.
    ///
    /// `172` is the only DE 3227 value IFTSTA defines, in both Sparten, and the
    /// Ersteinbau Anwendungsfälle mark the segment Muss (IFTSTA AHB 2.1
    /// Kap. 6.7, Hinweis `[505]`).
    pub fn meldepunkt(mut self, zaehlpunkt: impl Into<String>) -> Self {
        self.inner.meldepunkt = Some(zaehlpunkt.into());
        self
    }

    /// Set the SG15 `RFF+AVE` — the Marktlokations-ID.
    ///
    /// Muss on a 21029 whose receiver holds the role LF (Bedingung `[20]`): the
    /// supplier is told about a Messlokation it knows only through its
    /// Marktlokation.
    pub fn marktlokation(mut self, malo_id: impl Into<String>) -> Self {
        self.inner.marktlokation = Some(malo_id.into());
        self
    }

    /// Set the supplier notice's SG15 RFF+Z17 (Preisschlüsselstamm).
    pub fn preisschluesselstamm(mut self, code: impl Into<String>) -> Self {
        self.inner.preisreferenz = Some(("Z17", code.into()));
        self
    }

    /// Set the supplier notice's SG15 RFF+Z45 (Artikel-ID).
    pub fn artikel_id(mut self, code: impl Into<String>) -> Self {
        self.inner.preisreferenz = Some(("Z45", code.into()));
        self
    }

    /// Set the SG15 `DTM+76` Lieferdatum/-zeit, geplant (`CCYYMMDD`).
    ///
    /// The planned Umstellungszeitpunkt of an Ersteinbau. DE 2379 is `102`
    /// here, not the `303` the rest of the message uses — the AHB names the
    /// format per date, and `[496]` requires it to be later than `DTM+137`.
    pub fn leistungsbeginn(mut self, date: impl Into<String>) -> Self {
        self.inner.leistungsbeginn = Some(date.into());
        self
    }

    /// Set the SG14 `CNI+<n>` Vorgangsnummer (mandatory for `WiM` status messages).
    pub fn vorgangsnummer(mut self, n: impl Into<String>) -> Self {
        self.inner.vorgangsnummer = Some(n.into());
        self
    }

    /// Set the SG15 `RFF+AGI:<ref>` Beantragungsnummer — the Belegnummer of the
    /// original Bestellung (ORDERS BGM) this status refers to.
    pub fn order_reference(mut self, reference: impl Into<String>) -> Self {
        self.inner.business_reference = Some(("AGI", reference.into()));
        self
    }

    /// Set SG15 `RFF+AAV` to the original REQOTE document number.
    pub fn request_reference(mut self, reference: impl Into<String>) -> Self {
        self.inner.business_reference = Some(("AAV", reference.into()));
        self
    }

    /// Set the SG15 `DTM+93` Datum Vertragsende — format `303`, so the UTC
    /// instant `CCYYMMDDHHMM` at which the German Vertragsende day begins
    /// (`2200`/`2300` UTC of the day before in Strom); a bare `YYYYMMDD` is
    /// refused rather than padded to UTC midnight.
    pub fn vertragsende(mut self, date: impl Into<String>) -> Self {
        self.inner.vertragsende = Some(date.into());
        self
    }

    /// Set the SG15 `RFF+ACW` Referenz Nachrichtennummer — the `BGM` DE 1004
    /// of the IFTSTA this one answers (IFTSTA MIG 2.1, Nr 00021).
    pub fn referenz_nachricht(mut self, dokumentennummer: impl Into<String>) -> Self {
        self.inner.referenz_nachricht = Some(dokumentennummer.into());
        self
    }

    /// Set the SG15 `RFF+ADY` Referenz Vorgangsnummer — the `CNI` DE 1490 of
    /// the Vorgang in that IFTSTA (IFTSTA MIG 2.1, Nr 00022).
    pub fn referenz_vorgang(mut self, vorgangsnummer: impl Into<String>) -> Self {
        self.inner.referenz_vorgang = Some(vorgangsnummer.into());
        self
    }

    /// Set the SG15 `DTM+293` Fertigstellungsdatum/-zeit — format `303`, the
    /// UTC instant `CCYYMMDDHHMM` the reported takeover begins (IFTSTA AHB 2.1
    /// Kap. 6.2: 21010 / 21012).
    pub fn fertigstellung(mut self, instant: impl Into<String>) -> Self {
        self.inner.fertigstellung = Some(instant.into());
        self
    }

    /// Set the `SG25` Sendungsposition with its `FTX+ACB` free text — `GID+1`
    /// and the text, which 21047 requires beside `A99` (IFTSTA AHB 2.1 Kap.
    /// 7.7, `[148]`; IFTSTA MIG 2.1 Nr 00131/00132).
    pub fn freitext(mut self, text: impl Into<String>) -> Self {
        self.inner.freitext = Some(text.into());
        self
    }

    fn segments(&self) -> Result<Vec<OwnedSegment>, Error> {
        let dtm_val = self
            .inner
            .document_date
            .as_deref()
            .map_or_else(super::now_ccyymmddhhmm, str::to_owned);

        // `BGM` DE 1004 is the Dokumentennummer — the message reference unless
        // one is given.
        let doc_id = self
            .inner
            .document_id
            .as_deref()
            .unwrap_or(&self.inner.message_ref);
        let mut w = super::message_builder(
            &self.inner.message_ref,
            "IFTSTA",
            "18A",
            &self.inner.release,
        )?;
        emit_seg!(w, "BGM", &self.inner.document_code, doc_id);
        // `DTM+137` Dokumentendatum. Every EDI@Energy AHB gives DE 2379 as
        // `303` (`CCYYMMDDHHMMZZZ`) with condition `[931]` fixing the zone to
        // `+00`; `[494]` requires the stamp to be the creation moment or
        // earlier. There is no Anwendungsfall in any AHB that takes `102`.
        emit_comp!(
            w,
            "DTM",
            ["137", &super::ccyymmddhhmm_utc("137", &dtm_val)?, "303"]
        );
        // IFTSTA is the one message type whose MIG lists the Empfänger before
        // the Absender: `SG1 NAD+MR` is Nr 00004 and `SG1 NAD+MS` Nr 00005
        // (IFTSTA MIG 2.1 Nachrichtenstruktur), and the Nachrichtenstruktur is
        // the order on the wire.
        if let Some(id) = &self.inner.receiver_id {
            emit_comp!(
                w,
                "NAD",
                ["MR"],
                [id, "", super::agency_for(self.inner.receiver_agency, id)?]
            );
        }
        if let Some(id) = &self.inner.sender_id {
            emit_comp!(
                w,
                "NAD",
                ["MS"],
                [id, "", super::agency_for(self.inner.sender_agency, id)?]
            );
        }

        // ── SG14 CNI — Vorgangsnummer ────────────────────────────────────────
        if let Some(vn) = &self.inner.vorgangsnummer {
            emit_seg!(w, "CNI", vn);
        }
        // ── SG14 LOC+172 — Meldepunkt ────────────────────────────────────────
        //
        // Between `CNI` and the SG15 group, which is where the AHB's segment
        // numbering puts it (`SG14 LOC` 00018, before `SG15 STS` 00034).
        if let Some(zp) = &self.inner.meldepunkt {
            emit_comp!(w, "LOC", ["172"], [zp]);
        }
        // ── SG15 STS — DE9015 category, DE4405 reason, DE9013 Prüfschritt,
        //    DE1131 Codeliste ──────────────────────────────────────────────────
        // `C555` is the second element and DE 4405 its first component, so the
        // reason rides `STS+Z21+105`, not `STS+Z21+:105` (IFTSTA MIG 2.1
        // example `STS+Z21+Z13+A01:E_0526'`).
        if let (Some(cat), Some(reason)) = (&self.inner.sts_category, &self.inner.sts_reason) {
            match (&self.inner.sts_pruefschritt, &self.inner.sts_codeliste) {
                (Some(code), Some(liste)) => {
                    emit_comp!(w, "STS", [cat], [reason], [code, liste]);
                }
                (Some(code), None) => emit_comp!(w, "STS", [cat], [reason], [code]),
                _ => emit_comp!(w, "STS", [cat], [reason]),
            }
        }
        // ── SG15 RFF+Z13 — Prüfidentifikator ─────────────────────────────────
        if let Some(pid) = self.inner.pruefidentifikator {
            let pid_str = pid.to_string();
            emit_comp!(w, "RFF", ["Z13", &pid_str]);
        }
        // ── SG15 RFF+ACW / RFF+ADY — the IFTSTA and Vorgang answered ─────────
        if let Some(r) = &self.inner.referenz_nachricht {
            emit_comp!(w, "RFF", ["ACW", r]);
        }
        if let Some(r) = &self.inner.referenz_vorgang {
            emit_comp!(w, "RFF", ["ADY", r]);
        }
        // ── SG15 RFF+AVE — Referenz auf die Marktlokation ────────────────────
        if let Some(malo) = &self.inner.marktlokation {
            emit_comp!(w, "RFF", ["AVE", malo]);
        }
        if let Some((qualifier, code)) = &self.inner.preisreferenz {
            emit_comp!(w, "RFF", [*qualifier, code]);
        }
        if let Some((qualifier, reference)) = &self.inner.business_reference {
            emit_comp!(w, "RFF", [*qualifier, reference]);
        }
        // ── SG15 DTM+293 — Fertigstellungsdatum/-zeit ────────────────────────
        if let Some(t) = &self.inner.fertigstellung {
            emit_comp!(
                w,
                "DTM",
                ["293", &super::ccyymmddhhmm_utc("293", t)?, "303"]
            );
        }
        // ── SG15 DTM+76 — Lieferdatum/-zeit, geplant ─────────────────────────
        //
        // `102` `CCYYMMDD`, which is what the AHB names for this date alone.
        if let Some(geplant) = &self.inner.leistungsbeginn {
            emit_comp!(w, "DTM", ["76", geplant, "102"]);
        }
        // ── SG15 DTM+93 — Datum Vertragsende (Beendigung) ───────────────────
        //
        // IFTSTA AHB 2.1 gives DE 2379 as `303` here, like every other date in
        // the message; `[931]` fixes the zone to `+00`.
        if let Some(ende) = &self.inner.vertragsende {
            emit_comp!(
                w,
                "DTM",
                ["93", &super::ccyymmddhhmm_utc("93", ende)?, "303"]
            );
        }

        // ── SG25 GID+1 / FTX+ACB — the Sendungsposition's free text ─────────
        if let Some(text) = &self.inner.freitext {
            emit_seg!(w, "GID", "1");
            super::write_text(&mut w, "ACB", text)?;
        }

        w.finish().map_err(Error::write)
    }
    /// Build and serialize the message to EDIFACT bytes.
    ///
    /// # Errors
    ///
    /// Returns an [`Error`] if serialization fails.
    pub fn serialize(self) -> Result<Vec<u8>, Error> {
        edifact::segments_to_bytes(&self.segments()?).map_err(Error::write)
    }
}

impl IftstaBuilder<Set, Set> {
    /// Build a typed [`crate::messages::iftsta::IftstaMessage`].
    ///
    /// # Errors
    ///
    /// Returns an [`Error`] if message construction fails.
    pub fn build(self) -> Result<crate::messages::iftsta::IftstaMessage, Error> {
        let segments = self.segments()?;
        let pruefidentifikator = self.inner.pruefidentifikator;
        Ok(crate::messages::iftsta::IftstaMessage::from_parts(
            segments,
            self.inner.message_ref,
            self.inner.release.as_str(),
            pruefidentifikator,
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::EdiEnergyMessage;

    /// `SG25 FTX+ACB` gives a text five components of `an..512`; one that does
    /// not fit is refused, never cut.
    #[test]
    fn a_free_text_is_split_into_its_components_or_refused() {
        let mit = |text: String| {
            IftstaBuilder::new(Release::new("2.1"))
                .sender("9900000000001")
                .receiver("9900000000002")
                .document_code("Z33")
                .document_id("00021039")
                .pruefidentifikator(21039)
                .status("Z37", "Z13")
                .vorgangsnummer("1")
                .freitext(text)
                .serialize()
        };
        let wire = String::from_utf8(mit("x".repeat(600)).expect("fits")).unwrap();
        assert!(
            wire.contains(&format!(
                "FTX+ACB+++{}:{}'",
                "x".repeat(512),
                "x".repeat(88)
            )),
            "{wire}"
        );
        assert!(mit("x".repeat(2560)).is_ok());
        assert!(mit("x".repeat(2561)).is_err());
    }

    /// UC 4.4 „Beendigung durch MSB" (IFTSTA 21042) builds a message that
    /// carries the Prüfidentifikator (SG15 RFF+Z13), the STS Z21/105 status,
    /// the Vorgangsnummer (SG14 CNI) and passes AHB validation.
    #[test]
    fn builds_a_conformant_21042_beendigung() {
        let msg = IftstaBuilder::new(Release::new("2.0g"))
            .sender("4012345000023")
            .receiver("9900555000005")
            .document_code("Z09")
            .document_id("00021042")
            .pruefidentifikator(21042)
            .status("Z21", "105")
            .vorgangsnummer("1")
            .order_reference("BEST-4711")
            .vertragsende("202607312200")
            .build()
            .expect("build 21042");

        assert_eq!(msg.detect_pruefidentifikator().unwrap().as_u32(), 21042);

        // The wire form carries the mandatory WiM status segments.
        let wire = String::from_utf8(msg.serialize().expect("serialize")).unwrap();
        assert!(
            wire.contains("RFF+Z13:21042"),
            "PID in SG15 RFF+Z13: {wire}"
        );
        assert!(
            wire.contains("STS+Z21+105"),
            "STS Z21/105 „beendet\": {wire}"
        );
        assert!(wire.contains("CNI+1"), "Vorgangsnummer SG14 CNI: {wire}");
        assert!(
            wire.contains("RFF+AGI:BEST-4711"),
            "order ref SG15 RFF+AGI: {wire}"
        );

        let report = msg.validate().unwrap();
        assert!(
            report.is_valid(),
            "21042 must be AHB-conformant: {report}\n{:#?}",
            report.errors()
        );
    }
}
