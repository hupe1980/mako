//! `redispatch-xml` — Redispatch 2.0 XML/XSD format parsing and validation
//! for the German electricity grid (§§ 13, 13a, 14 EnWG).
//!
//! # Domain background
//!
//! **Redispatch 2.0** entered into force on **1 October 2021** via the
//! Netzausbaubeschleunigungsgesetz (NABEG) and requires all German grid
//! operators to coordinate congestion management across transmission and
//! distribution networks. It covers:
//!
//! - All renewable-energy (EE) and combined heat-and-power (KWK) plants
//!   with ≥ 100 kW installed capacity
//! - All installations permanently remote-controllable by a grid operator
//!   (e.g. via Smart-Meter-Gateway)
//!
//! # Format family
//!
//! The crate reads and writes nine CIM/IEC 62325 XML document types.
//!
//! | Document type | XSD version | Latest revision |
//! |---|---|---|
//! | `ActivationDocument` | 1.1f | Fehlerkorrektur 2026-02-19; AWT 1.1g binds from 2027-04-01 |
//! | `PlannedResourceScheduleDocument` | 1.0f | Fehlerkorrektur 2026-02-19 |
//! | `AcknowledgementDocument` | 1.0g | 2025-10-01 |
//! | `Stammdaten` | 1.4b | Fehlerkorrektur 2026-02-19 |
//! | `StatusRequest_MarketDocument` | 1.1 | 2025-04-01 |
//! | `Unavailability_MarketDocument` | 1.1b | Fehlerkorrektur 2025-04-16 |
//! | `Kaskade` | 1.0 | Fehlerkorrektur 2026-02-19 |
//! | `NetworkConstraintDocument` | 1.1b | 2025-04-01 |
//! | `Kostenblatt` | 1.0d | Fehlerkorrektur 2025-04-16 |
//!
//! These are **not** EDIFACT. IFTSTA status messages for the Redispatch 2.0
//! workflow are handled separately by the `edi-energy` crate.
//!
//! ## Validation
//!
//! [`validation`] checks required elements, cardinalities and semantic constraints.
//! To validate against an XSD, use the published BDEW schema with an external processor.
//!
//! # Market roles
//!
//! | Role | Abbrev. | Role code | Description |
//! |------|---------|-----------|-------------|
//! | Netzbetreiber (ÜNB, VNB, Anschlussnetzbetreiber ANB) | NB | `A18` | Grid operator |
//! | Einsatzverantwortlicher | EIV | `A27` | Plans and dispatches a steuerbare Ressource |
//! | Data Provider | DP | `A39` | Receives and forwards; the ANB unless it hands the role to a third party |
//! | Betreiber der technischen Ressource | BTR | `A21` | Installs, operates and maintains a technical resource |
//! | Bilanzkreisverantwortlicher | BKV | `A08` | Balance responsible party |
//! | Lieferant | LF | `Z01` | Supplier |
//!
//! Role names and the DP default from BK6-23-241, Anlage `BilAReM` Kap. 1
//! (Begriffe); the codes from the Anwendungstabellen.
//!
//! # Quick start
//!
//! ```rust,no_run
//! use redispatch_xml::{parse, Document};
//!
//! let xml: &[u8] = b"<ActivationDocument xmlns=\"urn:entsoe.eu:wgedi:errp:activationdocument:5:0\">...</ActivationDocument>";
//! match parse(xml) {
//!     Ok(Document::Activation(doc)) => println!("Got ACO/ACR/AAR: {:?}", doc.document_type),
//!     Ok(other) => println!("Other document type: {:?}", other.document_type()),
//!     Err(e) => eprintln!("Parse error: {e}"),
//! }
//! ```
//!
//! # Regulatory references
//!
//! - **§§ 13, 13a, 14 EnWG** — statutory basis for grid congestion management
//! - **NABEG 2019** — introduced Redispatch 2.0, effective 1 October 2021
//! - **BNetzA BK6-20-059/060/061** — three BNetzA rulings governing billing
//!   balance, grid operator coordination, and information provision
//! - **BDEW XML-Datenformate Redispatch 2.0** — XSD schemas and application
//!   guidelines published on [bdew-mako.de](https://www.bdew-mako.de)

#![forbid(unsafe_code)]

pub mod documents;
pub mod error;
mod parse;
mod serialize;
pub mod types;
pub mod validation;

// ── Top-level re-exports ──────────────────────────────────────────────────────

pub use documents::{
    AcknowledgementDocument, ActivationDocument, DocumentType, Kaskade, Kostenblatt,
    NetworkConstraintDocument, PlannedResourceScheduleDocument, Stammdaten,
    StatusRequestMarketDocument, UnavailabilityMarketDocument,
};
pub use error::RedispatchXmlError;
pub use parse::{Document, detect, parse, parse_and_validate, parse_as};
pub use serialize::{serialize, serialize_as};
pub use validation::{ValidationResult, ValidationWarning, validate};
