//! [`OrdrespBuilder`] — fluent type-safe builder for ORDRSP messages.

use std::marker::PhantomData;

use edifact::{MessageBuilder, OwnedSegment};

use crate::AgencyCode;
use crate::{Error, Release};

use super::{Set, Unset};

#[derive(Debug, Clone)]
struct OrdrespBuilderInner {
    release: Release,
    sender_id: Option<String>,
    receiver_id: Option<String>,
    sender_agency: Option<AgencyCode>,
    receiver_agency: Option<AgencyCode>,
    message_ref: String,
    document_id: Option<String>,
    document_date: Option<String>,
    pruefidentifikator: Option<u32>,
    /// BGM DE 1001. Defaults to `7`; the ESA answers use `Z57`.
    document_code: Option<String>,
    /// SG1 references as `(1153 qualifier, 1154 value)`. Additive: an ESA
    /// answer carries the correlation reference *and* `RFF+Z13`.
    references: Vec<(String, String)>,
    /// `IMD+7081` Abonnement code — Muss on 19011/19012.
    abonnement: Option<String>,
    // Additive ESA-Antwort (PID 19011-19014) content — ORDRSP carries no LOC.
    /// SG2 `AJT` as `(4465 Prüfschritt-Code, 1082 EBD)`.
    adjustment: Option<String>,
    /// SG2 `AJT` DE 1082 — the Entscheidungsbaum the Prüfschritt comes from.
    adjustment_ebd: Option<String>,
    adjustment_reason: Option<String>,
    /// SG2 `FTX` with free text — `(DE 4451 qualifier, C108 text)`.
    adjustment_text: Option<(String, String)>,
    item_description: bool,
    line_item: bool,
    /// `SG8 CUX` and `SG27` — the individual Sperrkosten.
    individual_costs: Option<IndividualCosts>,
    /// `DTM+203` Ausführungsdatum — a `303` instant.
    execution_date: Option<String>,
    /// `DTM+Z02` verschobener Abmeldetermin — a `303` instant.
    verschobener_abmeldetermin: Option<String>,
    behebungszeitpunkt: Option<String>,
    /// `SG6 CTA+IC` name and its `COM`s as `(DE 3148 address, DE 3155 code)`.
    contact: Option<(String, Vec<(String, String)>)>,
    /// `SG3 NAD+VY` — the MP-ID of a beteiligter Marktpartner.
    involved_party: Option<String>,
    /// `SG3 NAD+Z22` — Name und Lieferadresse für Altgeräte.
    delivery_address: Option<Lieferadresse>,
}

/// `SG3 NAD+Z22` „Lieferadresse für Altgeräte": a company name and a postal
/// address, `NAD+Z22+++<Name>:::::Z02+<Straße>+<Ort>++<PLZ>+<Land>`.
#[derive(Debug, Clone)]
struct Lieferadresse {
    name: String,
    strasse: String,
    ort: String,
    plz: String,
    land: String,
}

/// `SG27 LIN+1` with `FTX+ABO`, and with a price range `SG8 CUX+2:EUR:9` ahead
/// of it and `MOA+Z02` / `MOA+Z03` after `UNS+S`.
#[derive(Debug, Clone)]
struct IndividualCosts {
    text: String,
    range: Option<(String, String)>,
}

/// Fluent builder for `ORDRSP` (Purchase Order Response) messages.
///
/// Wire type string: `ORDRSP:D:10A:UN:{release}`.
///
/// # Type-state
///
/// [`build`](OrdrespBuilder::build) is only available once both
/// [`sender`](OrdrespBuilder::sender) and [`receiver`](OrdrespBuilder::receiver)
/// have been called.
///
/// # Example
///
/// ```rust,no_run
/// use edi_energy::Release;
/// use edi_energy::builders::OrdrespBuilder;
///
/// let msg = OrdrespBuilder::new(Release::new("1.4b"))
///     .sender("9900357000004")
///     .receiver("4012345000023")
///     .document_id("ORDRSP20251001001")
///     .build()?;
///
/// assert_eq!(msg.assoc_code(), "1.4b");
/// # Ok::<(), edi_energy::Error>(())
/// ```
#[derive(Debug, Clone)]
#[must_use = "Builder must be consumed via .build() or .serialize()"]
pub struct OrdrespBuilder<S = Unset, R = Unset> {
    _ph: PhantomData<fn() -> (S, R)>,
    inner: OrdrespBuilderInner,
}

impl OrdrespBuilder<Unset, Unset> {
    /// Create a builder targeting the given EDI@Energy release.
    pub fn new(release: Release) -> Self {
        Self {
            _ph: PhantomData,
            inner: OrdrespBuilderInner {
                release,
                sender_id: None,
                receiver_id: None,
                sender_agency: None,
                receiver_agency: None,
                message_ref: "1".to_owned(),
                document_id: None,
                document_date: None,
                pruefidentifikator: None,
                document_code: None,
                references: Vec::new(),
                abonnement: None,
                adjustment: None,
                adjustment_ebd: None,
                adjustment_reason: None,
                adjustment_text: None,
                item_description: false,
                line_item: false,
                individual_costs: None,
                execution_date: None,
                verschobener_abmeldetermin: None,
                behebungszeitpunkt: None,
                contact: None,
                involved_party: None,
                delivery_address: None,
            },
        }
    }
}

impl<S, R> OrdrespBuilder<S, R> {
    fn transition<S2, R2>(self) -> OrdrespBuilder<S2, R2> {
        OrdrespBuilder {
            _ph: PhantomData,
            inner: self.inner,
        }
    }

    /// Set the message sender's market-participant identifier.
    pub fn sender(mut self, id: impl Into<String>) -> OrdrespBuilder<Set, R> {
        self.inner.sender_id = Some(id.into());
        self.transition()
    }

    /// Set the message recipient's market-participant identifier.
    pub fn receiver(mut self, id: impl Into<String>) -> OrdrespBuilder<S, Set> {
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

    /// Set the BGM document identifier.
    pub fn document_id(mut self, id: impl Into<String>) -> Self {
        self.inner.document_id = Some(id.into());
        self
    }

    /// Override the message reference number. Defaults to `"1"`.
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

    /// Set the answer’s Prüfidentifikator in `SG1 RFF+Z13`.
    pub fn pruefidentifikator(mut self, pid: u32) -> Self {
        self.inner.pruefidentifikator = Some(pid);
        self
    }

    /// Add an SG1 reference `RFF+<qual>:<value>`. Additive.
    pub fn reference(mut self, qualifier: impl Into<String>, value: impl Into<String>) -> Self {
        self.inner.references.push((qualifier.into(), value.into()));
        self
    }

    /// Set the BGM DE 1001 document code. Defaults to `7`.
    ///
    /// The ESA Wertebestellung answers use `Z57` („Übermittlung von Werten an
    /// ESA“, ORDRSP AHB 1.1b Kap. 4.15).
    pub fn document_code(mut self, code: impl Into<String>) -> Self {
        self.inner.document_code = Some(code.into());
        self
    }

    /// Set the `IMD+7081` Abonnement code (`Z01`/`Z02`/`Z03`).
    ///
    /// **Muss** on ORDRSP 19011/19012; it echoes the ORDERS being answered and
    /// selects the EBD the `AJT` cites.
    pub fn abonnement(mut self, code: impl Into<String>) -> Self {
        self.inner.abonnement = Some(code.into());
        self
    }

    /// Set the SG2 adjustment — emits `AJT+<4465 Prüfschritt>+<1082 EBD>`.
    ///
    /// **Muss** on every ESA answer PID: DE 4465 carries the Prüfschritt code
    /// and DE 1082 the Entscheidungsbaum it belongs to (`E_0254`, `E_0256`,
    /// `E_0257`). Without the EBD the receiver cannot resolve what the code
    /// means — the same numeric code lives in several trees.
    pub fn adjustment(mut self, code: impl Into<String>, ebd: impl Into<String>) -> Self {
        self.inner.adjustment = Some(code.into());
        self.inner.adjustment_ebd = Some(ebd.into());
        self
    }

    /// Set the SG2 adjustment reason — emits `FTX+<code>` after the AJT.
    ///
    /// The MIG caps this FTX at two elements, so the reason is carried as the
    /// coded 4451 qualifier (`∈ {AAP, ABO, Z27, Z28, Z33}`), not free text.
    pub fn adjustment_reason(mut self, ftx_qualifier: impl Into<String>) -> Self {
        self.inner.adjustment_reason = Some(ftx_qualifier.into());
        self
    }

    /// Set the SG2 free-text answer — emits `FTX+<4451>+++<C108>` after the
    /// `AJT`, the text split into the MIG's five `an..512` components.
    ///
    /// The Ablehnung Anfrage Sperrung 19119 makes `FTX+AAP` „Antwort (Freier
    /// Text)" Muss beside `A02`/`A03` (ORDRSP AHB 1.1b Kap. 4.3.1, S. 18,
    /// Bedingungen `[33]`/`[43]`), because the tree requires the problem
    /// named. Text beyond 2 560 characters is cut.
    pub fn adjustment_text(
        mut self,
        ftx_qualifier: impl Into<String>,
        text: impl Into<String>,
    ) -> Self {
        self.inner.adjustment_text = Some((ftx_qualifier.into(), text.into()));
        self
    }

    /// Emit a minimal item description `IMD+A` (the AHB requires the segment).
    pub fn item_description(mut self) -> Self {
        self.inner.item_description = true;
        self
    }

    /// Emit an SG27 line item `LIN+1` (the AHB requires one for PID 19011).
    pub fn line_item(mut self) -> Self {
        self.inner.line_item = true;
        self
    }

    /// State the individual Sperrkosten of a 19116 answered with `A09` — the
    /// line item `LIN+1` with their description in `FTX+ABO` and, where the NB
    /// can name a non-binding price in EUR, the `(Mindestbetrag, Höchstbetrag)`
    /// in `MOA+Z02` / `MOA+Z03` under `CUX+2:EUR:9` (ORDRSP AHB 1.1b
    /// Kap. 4.3.1).
    pub fn individual_costs(
        mut self,
        text: impl Into<String>,
        range: Option<(String, String)>,
    ) -> Self {
        self.inner.individual_costs = Some(IndividualCosts {
            text: text.into(),
            range,
        });
        self
    }

    /// Set `DTM+203` Ausführungsdatum — a UTC instant `CCYYMMDDHHMM` (format
    /// `303`, optionally `+00`), Muss on the Geräteübernahme answers 19001/19002
    /// (ORDRSP AHB 1.1b Kap. 4.9.2).
    pub fn execution_date(mut self, instant: impl Into<String>) -> Self {
        self.inner.execution_date = Some(instant.into());
        self
    }

    /// Set `DTM+Z02` verschobener Abmeldetermin — a UTC instant `CCYYMMDDHHMM`
    /// (format `303`), Muss on the Weiterverpflichtung answers 19003/19004
    /// (ORDRSP AHB 1.1b Kap. 4.11, S. 48, Nr 00005).
    pub fn verschobener_abmeldetermin(mut self, instant: impl Into<String>) -> Self {
        self.inner.verschobener_abmeldetermin = Some(instant.into());
        self
    }

    /// Set `DTM+292` geplanter Behebungszeitpunkt — a UTC instant
    /// `CCYYMMDDHHMM` (format `303`), Muss on a 19130 with `A06` (ORDRSP AHB
    /// 1.1b Kap. 4.7, S. 37, Nr 00006).
    pub fn behebungszeitpunkt(mut self, instant: impl Into<String>) -> Self {
        self.inner.behebungszeitpunkt = Some(instant.into());
        self
    }

    /// Set the `SG6` Ansprechpartner of the sender — emits `CTA+IC+:<name>`
    /// and one `COM+<address>:<code>` per channel (`EM`, `TE`, `FX`, `AJ`,
    /// `AL`), after `NAD+MS`.
    pub fn contact<I, A, C>(mut self, name: impl Into<String>, channels: I) -> Self
    where
        I: IntoIterator<Item = (A, C)>,
        A: Into<String>,
        C: Into<String>,
    {
        self.inner.contact = Some((
            name.into(),
            channels
                .into_iter()
                .map(|(a, c)| (a.into(), c.into()))
                .collect(),
        ));
        self
    }

    /// Set `SG3 NAD+VY` „andere zugehörige Partei" — a beteiligter
    /// Marktpartner named by MP-ID; DE 3055 follows the MP-ID.
    pub fn involved_party(mut self, mp_id: impl Into<String>) -> Self {
        self.inner.involved_party = Some(mp_id.into());
        self
    }

    /// Set `SG3 NAD+Z22` „Lieferadresse für Altgeräte" — company name (DE 3045
    /// `Z02`), street, city, postcode (empty where the country has none) and
    /// ISO country code.
    pub fn delivery_address(
        mut self,
        name: impl Into<String>,
        strasse: impl Into<String>,
        ort: impl Into<String>,
        plz: impl Into<String>,
        land: impl Into<String>,
    ) -> Self {
        self.inner.delivery_address = Some(Lieferadresse {
            name: name.into(),
            strasse: strasse.into(),
            ort: ort.into(),
            plz: plz.into(),
            land: land.into(),
        });
        self
    }

    /// `SG3` — `NAD+MS` with its `SG6 CTA`/`COM`, `NAD+MR`, `NAD+VY` and
    /// `NAD+Z22`, in the MIG's order.
    fn emit_parties(&self, w: &mut MessageBuilder) -> Result<(), Error> {
        // ── SG3: parties ─────────────────────────────────────────────────────
        if let Some(id) = &self.inner.sender_id {
            emit_comp!(
                w,
                "NAD",
                ["MS"],
                [id, "", super::agency_for(self.inner.sender_agency, id)?]
            );
        }
        // `SG6 CTA`/`COM` belong to the sender's `SG3`.
        if let Some((name, channels)) = &self.inner.contact {
            emit_comp!(w, "CTA", ["IC"], ["", name]);
            for (address, code) in channels {
                emit_comp!(w, "COM", [address, code]);
            }
        }
        if let Some(id) = &self.inner.receiver_id {
            emit_comp!(
                w,
                "NAD",
                ["MR"],
                [id, "", super::agency_for(self.inner.receiver_agency, id)?]
            );
        }
        if let Some(id) = &self.inner.involved_party {
            emit_comp!(w, "NAD", ["VY"], [id, "", super::agency_for(None, id)?]);
        }
        if let Some(a) = &self.inner.delivery_address {
            w.write_composites(
                "NAD",
                &[
                    &["Z22"][..],
                    &[""][..],
                    &[""][..],
                    &[a.name.as_str(), "", "", "", "", "Z02"][..],
                    &[a.strasse.as_str()][..],
                    &[a.ort.as_str()][..],
                    &[""][..],
                    &[a.plz.as_str()][..],
                    &[a.land.as_str()][..],
                ],
            )
            .map_err(Error::write)?;
        }
        Ok(())
    }

    fn segments(&self) -> Result<Vec<OwnedSegment>, Error> {
        let dtm_val = self
            .inner
            .document_date
            .as_deref()
            .map_or_else(super::now_ccyymmddhhmm, str::to_owned);

        // DE 1004 carries the Dokumentennummer.
        let bgm_1004 = self
            .inner
            .document_id
            .as_deref()
            .unwrap_or(&self.inner.message_ref);
        let mut w = super::message_builder(
            &self.inner.message_ref,
            "ORDRSP",
            "10A",
            &self.inner.release,
        )?;
        emit_seg!(
            w,
            "BGM",
            self.inner.document_code.as_deref().unwrap_or("7"),
            bgm_1004
        );
        // `DTM+137` Dokumentendatum. Every EDI@Energy AHB gives DE 2379 as
        // `303` (`CCYYMMDDHHMMZZZ`) with condition `[931]` fixing the zone to
        // `+00`; `[494]` requires the stamp to be the creation moment or
        // earlier. There is no Anwendungsfall in any AHB that takes `102`.
        emit_comp!(
            w,
            "DTM",
            ["137", &super::ccyymmddhhmm_utc("137", &dtm_val)?, "303"]
        );
        if let Some(instant) = &self.inner.execution_date {
            emit_comp!(
                w,
                "DTM",
                ["203", &super::ccyymmddhhmm_utc("203", instant)?, "303"]
            );
        }
        if let Some(instant) = &self.inner.verschobener_abmeldetermin {
            emit_comp!(
                w,
                "DTM",
                ["Z02", &super::ccyymmddhhmm_utc("Z02", instant)?, "303"]
            );
        }
        if let Some(instant) = &self.inner.behebungszeitpunkt {
            emit_comp!(
                w,
                "DTM",
                ["292", &super::ccyymmddhhmm_utc("292", instant)?, "303"]
            );
        }
        // Abonnement — `IMD++<7081>` (DE 7081 sits in C272, element 2).
        if let Some(code) = &self.inner.abonnement {
            emit_comp!(w, "IMD", [""], [code]);
        } else if self.inner.item_description {
            // Free-form indicator, for the non-ESA answer PIDs.
            emit_comp!(w, "IMD", ["A"]);
        }
        // ── SG1: references ──────────────────────────────────────────────────
        // The MIG lists the Referenz places (`RFF+AAG`, `RFF+ON`, `RFF+AAV`)
        // before the Prüfidentifikator's.
        for (q, v) in &self.inner.references {
            emit_comp!(w, "RFF", [q, v]);
        }
        if let Some(pid) = self.inner.pruefidentifikator {
            emit_comp!(w, "RFF", ["Z13", &pid.to_string()]);
        }
        // ── SG2: adjustment (Prüfschritt + EBD) + coded reason ───────────────
        if let Some(code) = &self.inner.adjustment {
            // DE 1082 only where the column lists a Codeliste (19013 marks
            // DE 4465 alone).
            if let Some(ebd) = self
                .inner
                .adjustment_ebd
                .as_deref()
                .filter(|e| !e.is_empty())
            {
                emit_comp!(w, "AJT", [code], [ebd]);
            } else {
                emit_comp!(w, "AJT", [code]);
            }
        }
        if let Some(code) = &self.inner.adjustment_reason {
            emit_comp!(w, "FTX", [code]);
        }
        if let Some((qualifier, text)) = &self.inner.adjustment_text {
            super::write_text(&mut w, qualifier, text)?;
        }
        self.emit_parties(&mut w)?;
        // ── SG27: line item ──────────────────────────────────────────────────
        if self.inner.line_item {
            emit_seg!(w, "LIN", "1");
        }
        if let Some(costs) = &self.inner.individual_costs {
            if costs.range.is_some() {
                emit_comp!(w, "CUX", ["2", "EUR", "9"]);
            }
            emit_seg!(w, "LIN", "1");
            super::write_text(&mut w, "ABO", &costs.text)?;
        }
        emit_seg!(w, "UNS", "S");
        // The range is part of the summary section (ORDRSP MIG 1.4c, Zähler 2410).
        if let Some((min, max)) = self
            .inner
            .individual_costs
            .as_ref()
            .and_then(|c| c.range.as_ref())
        {
            emit_comp!(w, "MOA", ["Z02", min]);
            emit_comp!(w, "MOA", ["Z03", max]);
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

impl OrdrespBuilder<Set, Set> {
    /// Build a typed [`crate::messages::ordrsp::OrdrespMessage`].
    ///
    /// # Errors
    ///
    /// Returns an [`Error`] if message construction fails.
    pub fn build(self) -> Result<crate::messages::ordrsp::OrdrespMessage, Error> {
        let segments = self.segments()?;
        Ok(crate::messages::ordrsp::OrdrespMessage::from_parts(
            segments,
            self.inner.message_ref,
            self.inner.release.as_str(),
            None,
        ))
    }
}
