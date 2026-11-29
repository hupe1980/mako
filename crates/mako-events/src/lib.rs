//! Compile-time catalog of every CloudEvents `type` used across the mako
//! workspace.
//!
//! One `pub const` per event type, organized in bounded-context modules.
//! Emitters and subscribers reference these constants instead of inline
//! string literals, so a rename is a one-line change and drift between
//! producer and consumer is a compile error rather than a silent mismatch.
//!
//! # Conventions
//!
//! - Every type is `de.mako.<domain>.<fact>` and entirely lowercase.
//!   `de.mako` says whose contract the type is — a bare `de.<domain>` is a
//!   name any other system may publish under too — and the domain is the one
//!   glob a subscriber of that emitter names: `de.mako.engine.*` is `makod`,
//!   `de.mako.vertrag.*` is `vertragd`. `every_type_is_de_mako_domain_fact`
//!   enforces it.
//! - Segments are separated by `.`, and a multi-word segment joins its words
//!   with `-` — never `_`. German domain nouns keep their established spelling
//!   (participles like `beliefert`, compound nouns like `nb-contract`).
//!   `segments_use_hyphen_not_underscore` enforces this.
//! - A namespace names its facts in one language. `de.mako.vertrag.*` is German
//!   throughout (`gekuendigt`, `preisgarantie-hinterlegt`); `de.mako.engine.*`,
//!   `de.mako.gabi.*` and `de.mako.accounting.*` are technical or English-domain and stay
//!   English. `german_namespaces_use_german_participles` enforces the German
//!   set. This is about the *participle*, not the noun — and it does not mean
//!   `.updated` and `.geaendert` are interchangeable: in `de.mako.markt.*` they name
//!   different facts (any master-data write vs. a regulated GPKE
//!   Stammdatenänderung carrying its patch).
//! - `⚠ phantom:` in a doc comment means **no service in this workspace emits
//!   this type**. That is the whole claim, and it is the one
//!   `unreferenced_constants_are_marked_phantom` checks. It says nothing about
//!   whether anything *subscribes*: some phantoms are subscriptions placed ahead
//!   of their emitter, others are neither emitted nor consumed, and each
//!   constant's own doc comment says which and why. A phantom is a recorded gap,
//!   not a promise — an external consumer may match on it, but this platform
//!   will not make it fire.
//!
//! Glob subscription patterns (e.g. `de.mako.engine.*` in `agentd` trigger
//! configs) are not part of this catalog — only concrete types are. The
//! canonical pattern matcher every subscription mechanism uses is
//! [`matches()`](matches()).
//!
//! # Scope (why `mako-events`, not `mako-common`)
//!
//! This crate deliberately stays a single-purpose leaf: constants and logic
//! *about CloudEvents types* (the catalog, the naming convention, the
//! pattern matcher) and nothing else. A general `mako-common`/`mako-core`
//! grab-bag would become a dependency magnet — every crate depends on it,
//! every change rebuilds the workspace, and unrelated helpers accrete
//! without an owner. Shared logic already has purpose-named homes:
//! domain runtime in `mako-engine`, service framework in `mako-service`,
//! master-data types in `mako-markt`. New shared code goes to the crate
//! whose purpose it serves; a new purpose gets a new purpose-named crate.

#![deny(unsafe_code)]

/// Core MaKo process lifecycle + EDIFACT transport events (`de.mako.engine.*`).
///
/// Emitted by `makod` toward the ERP adapter / event bus; consumed by
/// `processd`, `edmd`, `invoicd`, `marktd`, `vertragd` and `agentd`.
pub mod mako {
    /// A MaKo market process was started (first outbound message built).
    pub const PROCESS_INITIATED: &str = "de.mako.engine.process.initiated";
    /// The counterparty answered and the process still has work to complete.
    pub const PROCESS_ANSWERED: &str = "de.mako.engine.process.answered";
    /// Happy path finished — the process reached its terminal success state.
    pub const PROCESS_COMPLETED: &str = "de.mako.engine.process.completed";
    /// Unrecoverable failure — the process was cancelled/failed.
    pub const PROCESS_FAILED: &str = "de.mako.engine.process.failed";
    /// APERAK acknowledged the outbound message.
    pub const APERAK_ACCEPTED: &str = "de.mako.engine.aperak.accepted";
    /// APERAK rejected the outbound message (carries BDEW ERC code).
    pub const APERAK_REJECTED: &str = "de.mako.engine.aperak.rejected";
    /// The business Antwortfrist of a Wechselprozess lapsed unanswered —
    /// not an APERAK delivery window, which makod alerts on itself.
    pub const ANTWORTFRIST_ABGELAUFEN: &str = "de.mako.engine.antwortfrist.abgelaufen";
    /// CONTRL received for an outbound interchange.
    pub const CONTRL_RECEIVED: &str = "de.mako.engine.contrl.received";
    /// MaLo identified during Lieferantenwechsel (GPKE identification step).
    pub const MALO_IDENTIFIED: &str = "de.mako.engine.malo.identified";
    /// The LFA answered the NB's Anfrage zur Beendigung der Zuordnung — or its
    /// 09:00 window lapsed, which the Festlegung reads as a Zustimmung.
    ///
    /// Its own type rather than a `PROCESS_*` one because it is an **input to a
    /// different process**: `processd` resumes the *Anmeldung* decision on it,
    /// walking `E_0623` Prüfschritte 30–50 with the answer. `data` carries
    /// `malo_id`, `anmeldung_process_id`, `lfa_mp_id`, `zustimmung`,
    /// `fristablauf`, and — when the LFA named them — `antwortcode`, `grund`
    /// and the Fall-b `zuordnungsende`.
    pub const ABMELDEANFRAGE_BEANTWORTET: &str = "de.mako.engine.abmeldeanfrage.beantwortet";
    /// Outbound EDIFACT interchange handed to the webhook EDIFACT sender.
    ///
    /// Emitted **only** by `WebhookEdifactSender`, the development / ERP
    /// integration transport used when there is no AS4 infrastructure; the
    /// production `BdewAs4Sender` path does not emit it. The CloudEvent is the
    /// delivery envelope carrying the interchange, not a notification about it.
    pub const EDIFACT_OUTBOUND: &str = "de.mako.engine.edifact.outbound";
    /// An inbound message was refused into the dead-letter queue, or an
    /// outbound one was given up after its delivery budget. makod writes it in
    /// the same transaction as the dead-letter record, so every record has one.
    /// `data` carries `dead_letter_id`, `reason` (the category label),
    /// `detail`, `rejected_at` and — where the message named them — `pid`,
    /// `message_ref`, `message_type`, `sender` and `receiver`.
    pub const DEAD_LETTER_RECORDED: &str = "de.mako.engine.dead-letter.recorded";
    // Design note: there are deliberately NO per-process outcome types
    // (`de.mako.gpke.lieferbeginn.bestaetigt` and friends). Process outcomes
    // are the generic `PROCESS_*`/`APERAK_*` family — the process family
    // rides in `data.workflow`, and `vertragd` matches outcome *suffixes*
    // (`.bestaetigt`/`.abgelehnt`/`.completed`/…) so a future fine-grained
    // emitter would be consumed without code changes. Minting per-process
    // constants here without an emitter would institutionalize fiction.
    /// §20 NZV Netzzugang: aggregated Übermittlungsbedarf toward the NB.
    pub const NETZZUGANG_UEBERMITTLUNGSBEDARF: &str =
        "de.mako.engine.netzzugang.uebermittlungsbedarf";
    /// A test delivery to one webhook endpoint, sent on request by any service
    /// that hosts `mako_service::subscriptions` and signed like a real one, so
    /// a receiver that verifies it verifies every delivery. `data` carries
    /// `endpoint_id` and `message`.
    pub const WEBHOOK_TEST: &str = "de.mako.webhook.test";
}

/// Market master-data events (`de.mako.markt.*`), emitted by `marktd`.
pub mod markt {
    /// Marktlokation stammdaten changed.
    pub const MALO_UPDATED: &str = "de.mako.markt.malo.updated";
    /// A UTILMD Stammdatenänderung (GPKE Teil 4 / GeLi Gas) was applied to a
    /// MaLo's typed columns — carries the applied `patch` for ERP audit.
    pub const MALO_STAMMDATEN_GEAENDERT: &str = "de.mako.markt.malo.stammdaten-geaendert";
    /// Object-generic Stammdatenänderung applied to a non-MaLo master-data object
    /// (MeLo/NeLo/Tranche). The subject is the object's location id; the payload
    /// carries the `objekt` marker.
    pub const STAMMDATEN_GEAENDERT: &str = "de.mako.markt.stammdaten.geaendert";
    /// Messlokation stammdaten changed.
    pub const MELO_UPDATED: &str = "de.mako.markt.melo.updated";
    /// Marktpartner record changed.
    pub const PARTNER_UPDATED: &str = "de.mako.markt.partner.updated";
    /// Netzbetreiber contract (Lieferanten-Rahmenvertrag) changed.
    pub const NB_CONTRACT_UPDATED: &str = "de.mako.markt.nb-contract.updated";
    /// MSB-Rahmenvertrag (NB ↔ MSB, either Sparte) changed.
    pub const MSB_RAHMENVERTRAG_UPDATED: &str = "de.mako.markt.msb-rahmenvertrag.updated";
    /// Device (Gerät) configuration changed.
    pub const GERAET_KONFIGURATION_UPDATED: &str = "de.mako.markt.geraet.konfiguration.updated";
    /// Steuerbare-Ressource Konfigurationsprodukt changed (§14a).
    pub const SR_KONFIGURATIONSPRODUKT_UPDATED: &str =
        "de.mako.markt.sr.konfigurationsprodukt.updated";
    /// §20 NZV Netzzugang application state changed.
    pub const NETZZUGANG_ANTRAG_UPDATED: &str = "de.mako.markt.netzzugang.antrag.updated";
    /// Einwilligung (consent) granted.
    pub const EINWILLIGUNG_ERTEILT: &str = "de.mako.markt.einwilligung.erteilt";
    /// Einwilligung (consent) revoked.
    pub const EINWILLIGUNG_WIDERRUFEN: &str = "de.mako.markt.einwilligung.widerrufen";
    /// Versorgung state changed (generic transition).
    pub const VERSORGUNG_CHANGED: &str = "de.mako.markt.versorgung.changed";
    /// ⚠ phantom: no emitter. Versorgung entered `BELIEFERT` (supply active).
    ///
    /// Superseded before it was ever wired. `marktd` announces **every**
    /// Versorgung transition — the EDIFACT-driven one in `event_ingest` and the
    /// REST one in `handlers::versorgung` alike — as [`VERSORGUNG_CHANGED`]
    /// carrying `data.lieferstatus`, so reaching `Beliefert` is already on the
    /// bus and a second type for one particular value of that field would put
    /// the same fact on two types. The family keeps exactly two status-specific
    /// types beside the generic one, and both earn it by carrying a payload the
    /// generic event does not: [`VERSORGUNG_GAP_DETECTED`] (no announced
    /// successor) and [`VERSORGUNG_EOG_BEGONNEN`] (`eog_art`, `eog_seit`).
    /// `Beliefert` carries nothing extra.
    ///
    /// Kept rather than deleted: it is *redundant*, not *wrong*. It names a fact
    /// the bus already carries, so its presence misleads nobody, and the
    /// catalogue is a published contract where withdrawing a declared type
    /// breaks a consumer matching on it for no gain. A phantom whose emission
    /// would itself be a defect gets deleted instead — that is why there is no
    /// generic `de.mako.eeg.settlement.berechnet` (see the [`crate::eeg`] module).
    pub const VERSORGUNG_BELIEFERT: &str = "de.mako.markt.versorgung.beliefert";
    /// Supply gap detected: a MaLo became `Unbeliefert` with no announced
    /// successor — the NB must activate Ersatz-/Grundversorgung (§38 EnWG).
    /// Consumed by the `processd` EoG gap-closure automation.
    pub const VERSORGUNG_GAP_DETECTED: &str = "de.mako.markt.versorgung.gap-detected";
    /// Statutory fallback supply began (Ersatz- or Grundversorgung);
    /// `data.eog_art` carries the regime, `data.eog_seit` the start date.
    pub const VERSORGUNG_EOG_BEGONNEN: &str = "de.mako.markt.versorgung.eog-begonnen";
    /// §38 Abs. 4 EnWG: a running Ersatzversorgung approaches its 3-month
    /// maximum. Emitted by the `processd` EoG timer.
    pub const VERSORGUNG_ERSATZ_AUSLAUFEND: &str = "de.mako.markt.versorgung.ersatz-auslaufend";
    /// PRICAT price catalog published.
    pub const PRICAT_PUBLISHED: &str = "de.mako.markt.pricat.published";
    /// MMMA import batch succeeded.
    pub const MMMA_IMPORT_SUCCESS: &str = "de.mako.markt.mmma.import.success";
    /// MMMA import batch failed.
    pub const MMMA_IMPORT_FAILED: &str = "de.mako.markt.mmma.import.failed";
}

/// Billing events (`de.mako.billing.*`), emitted by `billingd`.
pub mod billing {
    /// Invoice (Rechnung) created. A credit note / Stornorechnung is the same
    /// event with `data.is_correction = true` and a negated amount — there is
    /// deliberately no separate `gutschrift` type (one signed document stream is
    /// cleaner for the double-entry ledger, and avoids a double-booking hazard).
    pub const RECHNUNG_ERSTELLT: &str = "de.mako.billing.rechnung.erstellt";
    /// Monthly Abrechnungsinformation (§40 EnWG) generated.
    pub const ABRECHNUNGSINFORMATION_MONATLICH: &str =
        "de.mako.billing.abrechnungsinformation.monatlich";
    /// XRechnung for a B2G recipient is ready for dispatch.
    pub const XRECHNUNG_B2G_READY: &str = "de.mako.billing.xrechnung.b2g.ready";
}

/// INVOIC receipt/payment events (`de.mako.invoic.*`), emitted by `invoicd`.
pub mod invoic {
    /// Inbound INVOIC disputed (REMADV Ablehnung path).
    pub const RECEIPT_DISPUTED: &str = "de.mako.invoic.receipt.disputed";
    /// Inbound INVOIC settled (REMADV Zahlungsavis).
    pub const RECEIPT_SETTLED: &str = "de.mako.invoic.receipt.settled";
    /// Outbound INVOIC payment overdue (no REMADV in time).
    pub const PAYMENT_OVERDUE: &str = "de.mako.invoic.payment.overdue";
}

/// EEG/KWKG settlement events (`de.mako.eeg.*`), emitted by `einsd`.
///
/// `agentd` additionally subscribes to the globs `de.mako.eeg.*`,
/// `de.mako.eeg.anlage.*`, `de.mako.eeg.verguetung.*`, `de.mako.eeg.marktpraemie.*` and
/// `de.mako.eeg.compliance.*` (no concrete `de.mako.eeg.compliance.*` type exists).
/// There is deliberately no `de.mako.eeg.*` catch-all subscription.
///
/// There is also deliberately **no generic `de.mako.eeg.settlement.berechnet`**. A
/// settlement announces itself as exactly one of [`eeg::VERGUETUNG_BERECHNET`] or
/// [`eeg::MARKTPRAEMIE_BERECHNET`], chosen in `einsd::handlers::enqueue_settlement_ce`
/// from the plant's Vergütungsmodell — and that choice *is* the payout gate:
/// `accountingd` credits the Massenkontokorrent and issues the pain.001 on those
/// two types and no other. Every entry point (REST, batch, the monthly worker
/// and the MCP `trigger_settle` tool) goes through that one function, so a third
/// type could only ever be a second announcement of a payout already announced.
pub mod eeg {
    /// Einspeisevergütung settlement computed (feed-in tariff schemes).
    pub const VERGUETUNG_BERECHNET: &str = "de.mako.eeg.verguetung.berechnet";
    /// Marktprämie settlement computed (Direktvermarktung schemes).
    pub const MARKTPRAEMIE_BERECHNET: &str = "de.mako.eeg.marktpraemie.berechnet";
    /// Monthly auto-settle batch trigger. Emitted by einsd's auto-settle worker
    /// (`emit_batch_due_ce`); subscribed by agentd's `einsd-batch-agent`.
    pub const SETTLEMENT_BATCH_DUE: &str = "de.mako.eeg.settlement.batch-due";
    /// EEG-Anlage Förderung ends within the warning window.
    pub const ANLAGE_FOERDERUNG_AUSLAUFEND: &str = "de.mako.eeg.anlage.foerderung-auslaufend";
    /// EEG-Anlage MaStR registration confirmed.
    pub const ANLAGE_MASTR_REGISTRIERT: &str = "de.mako.eeg.anlage.mastr-registriert";
    /// §21b Veräußerungsform switched.
    pub const VERAEUSSERUNGSFORM_GEWECHSELT: &str = "de.mako.eeg.veraeusserungsform.gewechselt";
}

/// FI-CA subledger events (`de.mako.accounting.*`), emitted by `accountingd`.
pub mod accounting {
    /// Dunning notice (Mahnung) issued.
    pub const MAHNUNG_ISSUED: &str = "de.mako.accounting.mahnung.issued";
    /// Abschlag (installment) posted.
    pub const ABSCHLAG_POSTED: &str = "de.mako.accounting.abschlag.posted";
    /// Payment due notification.
    pub const PAYMENT_DUE: &str = "de.mako.accounting.payment.due";
    /// Bank statement payment imported and matched.
    pub const PAYMENT_IMPORTED: &str = "de.mako.accounting.payment.imported";
    /// Refund (Erstattung) due to the customer.
    pub const ERSTATTUNG_FAELLIG: &str = "de.mako.accounting.erstattung.faellig";
    /// § 40b Abs. 1 EnWG — the annual reconciliation for one Marktlokation is
    /// committed.
    ///
    /// Emitted **unconditionally**, on every settlement, whatever it came to.
    /// [`ERSTATTUNG_FAELLIG`] is not a substitute: it fires only on a refund and
    /// only where an ERP webhook is configured, so a Nachzahlung and an
    /// exactly-balanced year would announce nothing.
    ///
    /// Carries the settlement, its components and the recalibrated monthly
    /// Abschlag, so a consumer reacting to the annual cycle needs no second
    /// call.
    pub const JAHRESABSCHLUSS_ABGESCHLOSSEN: &str =
        "de.mako.accounting.jahresabschluss.abgeschlossen";
    /// Late-payment interest (§288 BGB) charged.
    pub const INTEREST_CHARGED: &str = "de.mako.accounting.interest.charged";
    /// EEG payout rejected (e.g. missing bank data).
    pub const EEG_PAYOUT_REJECTED: &str = "de.mako.accounting.eeg.payout.rejected";
    /// §41f Abs. 1 EnWG — Sperrandrohung: disconnection threatened after an
    /// unresolved Mahnstufe-3 dunning case, opening the 4-Wochen-Frist.
    pub const SPERRANDROHUNG: &str = "de.mako.accounting.sperrandrohung";
    /// §41f Abs. 5 EnWG — Sperrankündigung: the concrete disconnection date is
    /// announced 8 Werktage in advance (after the 4-Wochen Androhung Frist).
    pub const SPERRANKUENDIGUNG: &str = "de.mako.accounting.sperrankuendigung";
    /// §41f Abs. 1 EnWG — Sperrauftrag: **ORDERS 17115** dispatched to the
    /// Netzbetreiber once the Androhung (4 Wochen) and Ankündigung (8 Werktage)
    /// Fristen have elapsed, the Abs. 3 arrears gates still hold, and no
    /// Abwendungsvereinbarung / Unverhältnismäßigkeit halted the sequence. The
    /// event announces the market message; it does not carry it.
    pub const SPERRAUFTRAG: &str = "de.mako.accounting.sperrauftrag";
    /// §41f Abs. 7 EnWG — Entsperrauftrag: **ORDERS 17117** dispatched once the
    /// grounds for the interruption are gone (the arrears were settled). The
    /// statute makes the restoration *unverzüglich* and unconditional on being
    /// asked, so this follows automatically from the case settling.
    pub const ENTSPERRAUFTRAG: &str = "de.mako.accounting.entsperrauftrag";
    /// §41g Abs. 1 S. 2 EnWG — the Grundversorger's offer of an
    /// Abwendungsvereinbarung: due within one week of the customer demanding it
    /// after the Androhung, and at the latest together with the Ankündigung.
    /// Carries the interest-free instalment terms (§41g Abs. 1 S. 7–9).
    pub const ABWENDUNG_ANGEBOTEN: &str = "de.mako.accounting.abwendung.angeboten";
    /// §41g Abs. 1 S. 11 EnWG — an accepted Abwendungsvereinbarung was broken.
    /// The supplier may resume the interruption, but must re-observe §41f
    /// Abs. 1 S. 2 and issue a **fresh** Ankündigung (§41f Abs. 5).
    pub const ABWENDUNG_GEBROCHEN: &str = "de.mako.accounting.abwendung.gebrochen";
    /// SEPA direct-debit return (Bankrücklastschrift) — emitted by
    /// `accountingd` when a camt.053/054 booking carries a return reason code
    /// or debits the account, and subscribed by agentd's `payment-agent`.
    pub const BANKRUECKLAST: &str = "de.mako.accounting.bankruecklast";
    /// A pain.002 rejected a submitted direct-debit collection: the money will
    /// never arrive, so the receivable stays open and the mandate needs
    /// attention (`AC01` wrong IBAN, `MD01` no mandate, `AM04` no funds).
    ///
    /// Distinct from [`BANKRUECKLAST`], which is a collection that *settled*
    /// and was then returned — a different reconciliation, and a different
    /// R-transaction fee.
    pub const SEPA_COLLECTION_REJECTED: &str = "de.mako.accounting.sepa.collection-rejected";
    /// The creditor gave a settled collection back via pain.007.
    pub const SEPA_REVERSAL_ISSUED: &str = "de.mako.accounting.sepa.reversal-issued";
    /// A camt.055 recall was sent for a submitted pain.008: the creditor is
    /// asking the bank to stop a collection **before** it settles.
    ///
    /// Distinct from [`SEPA_REVERSAL_ISSUED`], which gives back a collection
    /// that already settled — a different message, a different moment, and a
    /// different reconciliation.
    pub const SEPA_RECALL_REQUESTED: &str = "de.mako.accounting.sepa.recall-requested";
    /// The bank answered a camt.055 with a camt.029. The outcome is `ACCR`
    /// (stopped), `RJCR` (the collection stands), `PDCR` (still open) or `PACR`
    /// (some of the named transactions).
    pub const SEPA_RECALL_RESOLVED: &str = "de.mako.accounting.sepa.recall-resolved";
    /// Verification of Payee reported something other than a match for an
    /// outgoing credit transfer. Mandatory for euro credit transfers since
    /// 9 October 2025: executing after a `RVNM` no-match shifts liability to
    /// the payer, so this is a decision an operator has to make.
    pub const PAYEE_VERIFICATION_MISMATCH: &str = "de.mako.accounting.payee.verification-mismatch";
}

/// MaBiS/Netzbilanzierung INVOIC events (`de.mako.netzbilanz.*`), emitted by
/// `netzbilanzd`.
pub mod netzbilanz {
    /// A Netzbetreiber invoice was settled and stored as a draft.
    pub const INVOIC_DRAFTED: &str = "de.mako.netzbilanz.invoic.drafted";
    /// The invoice was handed to `makod` for EDIFACT dispatch.
    pub const INVOIC_DISPATCHED: &str = "de.mako.netzbilanz.invoic.dispatched";
    /// A draft is still undispatched past its window.
    pub const INVOIC_DISPATCH_OVERDUE: &str = "de.mako.netzbilanz.invoic.dispatch-overdue";
    /// The counterparty confirmed payment (REMADV 33001, the only Bestätigung).
    pub const INVOIC_PAID: &str = "de.mako.netzbilanz.invoic.paid";
    /// The counterparty rejected the invoice (REMADV 33002/33003/33004).
    pub const INVOIC_DISPUTED: &str = "de.mako.netzbilanz.invoic.disputed";
    /// Kostenblatt computed.
    pub const KOSTENBLATT_COMPUTED: &str = "de.mako.netzbilanz.kostenblatt.computed";
    /// Kostenblatt submission deadline approaching.
    pub const KOSTENBLATT_DEADLINE_APPROACHING: &str =
        "de.mako.netzbilanz.kostenblatt.deadline-approaching";
}

/// Meter-reading / energy-data events (`de.mako.messwert.*`), emitted by `edmd`.
///
/// Named for the Messwert, not for the daemon that happens to store it.
pub mod messwert {
    /// Hampel grade C/F, or any V-rule finding, on newly ingested readings.
    pub const READING_QUALITY_WARNING: &str = "de.mako.messwert.reading.quality.warning";
    /// Direct iMSys/SMGW push stored.
    pub const READING_DIRECT_STORED: &str = "de.mako.messwert.reading.direct.stored";
    /// An Ablesesteuerung reading order was created.
    pub const READING_ORDER_CREATED: &str = "de.mako.messwert.reading.order.created";
    /// A reading order was completed with its reading.
    pub const READING_ORDER_COMPLETED: &str = "de.mako.messwert.reading.order.completed";
    /// Ablesesteuerung reading order failed.
    pub const READING_ORDER_FAILED: &str = "de.mako.messwert.reading.order.failed";
    /// Expected reading confirmation overdue.
    pub const READING_CONFIRMATION_OVERDUE: &str = "de.mako.messwert.reading.confirmation.overdue";
    /// A measuring point has stopped delivering, or is delivering too little of
    /// the settlement window to bill.
    ///
    /// The counterpart to [`READING_QUALITY_WARNING`], which can only fire on
    /// data that *arrived*. Silence produces no ingest and therefore no
    /// validation, so without this a head-end that simply stops is invisible
    /// until a settlement run comes up short — by which point the window in
    /// which the values could still have been re-read has closed
    /// (§ 60 Abs. 1 MsbG — the duty is to transmit „zu den Zeitpunkten …,
    /// die diese … vorgeben", which is what a stalled head-end breaches;
    /// Abs. 2 is a Soll-rule about processing inside the Smart-Meter-Gateway).
    pub const READING_DELIVERY_OVERDUE: &str = "de.mako.messwert.reading.delivery.overdue";
    /// A measuring point that was overdue is delivering again.
    pub const READING_DELIVERY_RESUMED: &str = "de.mako.messwert.reading.delivery.resumed";
    /// §14a SMGW/CLS compliance issue **opened** (§ 25 MsbG monitoring duty).
    ///
    /// Fires on the transition into a fault, not on every sweep that still sees
    /// it — see `cls_compliance_issues`.
    pub const CLS_COMPLIANCE_ISSUE: &str = "de.mako.messwert.cls.compliance-issue";
    /// A §14a SMGW/CLS compliance issue a later sweep no longer finds.
    pub const CLS_COMPLIANCE_RESOLVED: &str = "de.mako.messwert.cls.compliance-resolved";
    /// An **ESA Typ-2** subscription has stopped delivering.
    ///
    /// Distinct from [`READING_DELIVERY_OVERDUE`], which watches the
    /// authoritative Typ-1 stream: a Typ-2 gap breaches the §60 Abs. 1 MsbG
    /// delivery duty toward one Energieserviceanbieter and reaches no billing
    /// run that could come up short, so nothing else would notice it. Mixing
    /// the two would also cross the Typ-1/Typ-2 separation the whole store
    /// split exists to keep (Codeliste der Konfigurationen 1.4 Kap. 4.6).
    pub const ESA_TYP2_DELIVERY_OVERDUE: &str = "de.mako.messwert.esa.typ2.delivery.overdue";
    /// An ESA Typ-2 subscription that was overdue is delivering again.
    pub const ESA_TYP2_DELIVERY_RESUMED: &str = "de.mako.messwert.esa.typ2.delivery.resumed";
    /// SMGW certificate approaching expiry — tiered advance warning at 90 / 30 /
    /// 7 days before `valid_to`, once per tier per certificate.
    ///
    /// The ladder is operational, not statutory: BSI TR-03109-4 binds
    /// certificate runtimes while the Root-CP fixes the renewal lead time and
    /// the Zertifikatswechsel overlap. An expired certificate silently ends §14a
    /// Fernsteuerbarkeit.
    pub const SMGW_CERT_EXPIRY_WARNING: &str = "de.mako.messwert.smgw.cert.expiry-warning";
}

/// Product & tariff catalog events (`de.mako.tarif.*`), emitted by `productd`.
pub mod tarif {
    /// Product created/updated in the catalog.
    pub const PRODUCT_UPDATED: &str = "de.mako.tarif.product.updated";
    /// B2B Angebot accepted — vertragd auto-creates the Rahmenvertrag.
    pub const ANGEBOT_ANGENOMMEN: &str = "de.mako.tarif.angebot.angenommen";
    /// ⚠ phantom: B2B quote expired. Subscribed by agentd (`productd-agent`),
    /// emitted by nothing — `productd` expires an Angebot in place without
    /// announcing it.
    pub const ANGEBOT_ABGELAUFEN: &str = "de.mako.tarif.angebot.abgelaufen";
    /// ⚠ phantom: EPEX D-1 prices not imported by 18:00 CET. Subscribed by
    /// agentd (`productd-agent`), emitted by nothing — no worker watches the
    /// import window.
    pub const EPEX_MISSING: &str = "de.mako.tarif.epex.missing";
}

/// Contract lifecycle events (`de.mako.vertrag.*`), emitted by `vertragd`.
///
/// `agentd` additionally subscribes to the glob `de.mako.vertrag.*`.
pub mod vertrag {
    /// All components NB-confirmed — billing may start.
    pub const AKTIV: &str = "de.mako.vertrag.aktiv";
    /// The grid operator confirmed one component's Anmeldung: supply begins
    /// on its Lieferbeginn. Per component, with the caller's references.
    pub const LIEFERBEGINN_BESTAETIGT: &str = "de.mako.vertrag.lieferbeginn.bestaetigt";
    /// The grid operator refused one component's Anmeldung, with the
    /// Antwortcode and the Codeliste it is defined in.
    pub const LIEFERBEGINN_ABGELEHNT: &str = "de.mako.vertrag.lieferbeginn.abgelehnt";
    /// An Ersatzversorgung contract was written (§ 38 EnWG) — from the
    /// Netzbetreiber's 55013/44013 or through the API.
    pub const ERSATZVERSORGUNG_BEGONNEN: &str = "de.mako.vertrag.ersatzversorgung.begonnen";
    /// The Netzbetreiber ended this supplier's Zuordnung (55037/44037); the
    /// component's Lieferende is the Zuordnungsende.
    pub const ZUORDNUNG_BEENDET: &str = "de.mako.vertrag.zuordnung.beendet";
    /// A new supplier's Kündigung reached this deployment as the old supplier
    /// (55016/44016) — weeks before the Netzbetreiber ends the Zuordnung.
    pub const KUENDIGUNG_NEULIEFERANT_EINGEGANGEN: &str =
        "de.mako.vertrag.kuendigung-neulieferant.eingegangen";
    /// The previous supplier confirmed the Kündigung sent on the customer's
    /// behalf (55017/44017).
    pub const KUENDIGUNG_VORVERSORGER_BESTAETIGT: &str =
        "de.mako.vertrag.kuendigung-vorversorger.bestaetigt";
    /// The previous supplier refused it (55018/44018), with the Antwortcode and
    /// the reaction taken.
    pub const KUENDIGUNG_VORVERSORGER_ABGELEHNT: &str =
        "de.mako.vertrag.kuendigung-vorversorger.abgelehnt";
    /// Lieferende dispatched (Rahmenvertrag cascade, per child).
    pub const GEKUENDIGT: &str = "de.mako.vertrag.gekuendigt";
    /// Kündigung accepted; the Lieferende and the Schlussablesung are
    /// enqueued. Carries the § 41 Abs. 8 Nr. 2 EnWG Textform confirmation the
    /// supplier owes the customer — the document is produced downstream, the
    /// instruction to produce it commits with the termination.
    ///
    /// A cascade Kündigung over a Rahmenvertrag emits [`GEKUENDIGT`] per child
    /// instead, because the framework contract is what was terminated.
    pub const KUENDIGUNG: &str = "de.mako.vertrag.kuendigung";
    /// Kündigung withdrawn before Lieferende.
    pub const KUENDIGUNG_WIDERRUFEN: &str = "de.mako.vertrag.kuendigung-widerrufen";
    /// Product change applied immediately.
    pub const TARIFWECHSEL: &str = "de.mako.vertrag.tarifwechsel";
    /// Future-dated product change stored.
    pub const TARIFWECHSEL_GEPLANT: &str = "de.mako.vertrag.tarifwechsel-geplant";
    /// Price guarantee stored/replaced.
    pub const PREISGARANTIE_HINTERLEGT: &str = "de.mako.vertrag.preisgarantie-hinterlegt";
    /// § 41 Abs. 5 EnWG price-change notice. Sent as soon as the change is
    /// scheduled — Satz 2 is a floor, not a ceiling — and carrying the regime
    /// that applied plus the Satz 4 Sonderkündigungsrecht.
    pub const PREISAENDERUNG_ANKUENDIGUNG: &str = "de.mako.vertrag.preisaenderung.ankuendigung";
    /// 30 days before auto-renewal.
    pub const AUTOERNEUERUNG_ANKUENDIGUNG: &str = "de.mako.vertrag.autoerneuerung.ankuendigung";
    /// 30 days before vertragsende / preisgarantie_bis.
    pub const ABLAUF_ANKUENDIGUNG: &str = "de.mako.vertrag.ablauf.ankuendigung";
    /// Supply has actually ended: every commodity has passed its Lieferende and
    /// the contract is `ABGELAUFEN`. Distinct from [`GEKUENDIGT`], which is the
    /// day the termination was *accepted* — months earlier for a notice period
    /// that long, and with supply and invoicing running throughout. This is the
    /// event a Schlussrechnung and the § 147 AO retention clock hang off.
    pub const ABGESCHLOSSEN: &str = "de.mako.vertrag.abgeschlossen";
    /// An online order was received and its Bestellnachweis stored
    /// (`POST /api/v1/bestellungen`). `subject` is the partner's own
    /// `bestellreferenz`, so a front end correlates without polling.
    pub const BESTELLUNG_EINGEGANGEN: &str = "de.mako.vertrag.bestellung.eingegangen";
    /// An online order became a contract — at the click under
    /// `[policy] vertragsschluss = "mit_bestellung"`, at the operator's
    /// acceptance under `"mit_annahme"`. Carries the `vertrag_id` and the
    /// Vertragsschluss instant; `subject` is the `bestellreferenz`.
    pub const BESTELLUNG_ANGENOMMEN: &str = "de.mako.vertrag.bestellung.angenommen";
    /// The operator refused an order under `mit_annahme`. Carries the
    /// operator's `grund`; `subject` is the `bestellreferenz`.
    pub const BESTELLUNG_ABGELEHNT: &str = "de.mako.vertrag.bestellung.abgelehnt";
    /// A consumer's Widerruf (§ 355 BGB) was recorded — timely or not. Carries
    /// `rechtzeitig`, the Frist it was decided against, its `wirkung`
    /// (`STORNIERT`, `LIEFERENDE`, `BESTELLUNG_GESCHLOSSEN`) and
    /// `wertersatz_geschuldet` (§ 357a Abs. 2 Satz 1 BGB), which `billingd`
    /// reads; `subject` is the `bestellreferenz`.
    pub const WIDERRUF_EINGEGANGEN: &str = "de.mako.vertrag.widerruf.eingegangen";
}

/// Virtual-power-plant events (`de.mako.vpp.*`).
pub mod vpp {
    /// VPP dispatch confirmed (ERP event type, emitted via mako-engine).
    pub const DISPATCH_CONFIRMED: &str = "de.mako.vpp.dispatch.confirmed";
    /// VPP settlement computed (emitted by `billingd`).
    pub const SETTLEMENT_BERECHNET: &str = "de.mako.vpp.settlement.berechnet";
}

/// Agent runtime events (`de.mako.agent.*`), emitted by `agentd`.
pub mod agent {
    /// An agent run reached a terminal state and produced a decision.
    ///
    /// Carries the run's outcome — `completed`, `failed`, `suspended`,
    /// `exhausted`, `quarantined`, `replanning`, `cancelled` or
    /// `not-admitted` — so a subscriber sees a run awaiting human approval as
    /// readily as a successful one. Beside it: `run_id` (the journal key, which
    /// `GET /api/v1/oversight/runs/{run_id}` takes), `waiting_for` (present only
    /// when suspended — an approval, a message, an instant) and `tokens`.
    ///
    /// There is no separate dead-letter event: a run that fails is resumable
    /// from its journal rather than a message that has nowhere left to go.
    pub const DECISION_MADE: &str = "de.mako.agent.decision.made";
}

/// GaBi Gas balancing events (`de.mako.gabi.*`), defined in `mako-gabi-gas`.
///
/// # What is emitted
///
/// Four types, all through the same path: a `mako-gabi-gas` workflow enqueues a
/// `PendingOutbox` entry whose `message_type` string
/// `makod::core::erp_adapter::map_message_type_to_erp_event` maps to an
/// `ErpEventType`, and `OutboxErpWorker` delivers that as a CloudEvent.
/// [`gabi::ALOCAT_MISSING`] comes from `gabi-gas-allocation`; [`gabi::NOMINATION_CURTAILED`],
/// [`gabi::NOMINATION_REJECTED`] and [`gabi::NOMRES_MISSING`] from `gabi-gas-nomination`.
///
/// # What is not: the success path is silent
///
/// All four are failures. GaBi Gas announces **nothing** when a gas day goes
/// right — and unlike every other domain here, it has no generic fallback
/// either: `mako-gabi-gas` never enqueues a `ProcessInitiated` or
/// `ProcessCompleted` entry, so its ALOCAT and NOMINT/NOMRES streams put no
/// `de.mako.engine.process.*` event on the bus for a subscriber to fall back on. A BKV
/// watching `de.mako.gabi.*` sees a curtailment and never sees a confirmation.
///
/// That is a feature gap, not dead vocabulary, and the ten phantom constants
/// below are the shape it would take. What each still needs:
///
/// | Constant | Where it would come from | What is missing |
/// |---|---|---|
/// | [`gabi::NOMINATION_CONFIRMED`] | `nomination::ReceiveNomres`, the `NomresAcceptance::Accepted` arm — the one arm of four that builds an empty outbox while its three siblings enqueue | only the wiring: the state and the payload are already in hand |
/// | [`gabi::ALLOCATION_COMPLETED`] | `allocation::ReceiveAlocat` with `AllocationVersion::Final`, the moment `AllocationState::is_settled` turns true and the gas day's imbalance becomes settleable | only the wiring |
/// | [`gabi::CORRECTION_CREATED`] | the same arm with `AllocationVersion::Correction(n)` (§ 46 KoV XV) | only the wiring |
/// | [`gabi::NOMINATION_CREATED`] | `nomination::SendNomint`, beside the NOMINT it already puts on the wire | only the wiring |
/// | [`gabi::IMBALANCE_CALCULATED`] | `GasImbalanceSaldo::calculate` exists and is tested, but nothing calls it | a process. Nomination and allocation are separate streams keyed differently, so no single workflow holds both sides of one gas day |
/// | [`gabi::GAS_QUALITY_VIOLATION`] | `GasBeschaffenheit::validate` (DVGW G 260 ranges) exists and is tested, but nothing calls it | an inbound source. Gasbeschaffenheitsdaten arrive on MSCONS 13007, which is a `mako-geli-gas` PID — no GaBi Gas message carries a Brennwert to check |
/// | [`gabi::MEASUREMENT_RECEIVED`] | MSCONS 13013, the Gas Allokationsliste | nothing, and it should stay unemitted: `gabi-gas-mmma` is a PID registration with no workflow of its own, and `makod` delegates 13013 to `GpkeAllokationslisteWorkflow`. The fact is already announced under `gpke-allokationsliste` |
/// | [`gabi::INVOIC_MMM_RECEIVED`] (31007/31008), [`gabi::INVOIC_KAPAZITAET_RECEIVED`] (31010) | the shared `mako_invoic::InvoicWorkflow` | nothing, and these should stay unemitted: that machine already enqueues `ProcessInitiated` carrying `data.workflow = "gabi-gas-invoic"` and `data.pid`, so both facts are on the bus. A `de.mako.gabi.*` twin would name them a second time and would require the family-generic machine to grow a per-family hook |
/// | [`gabi::FINAL_ALOCAT_DEADLINE`] | — | nothing: it duplicates [`gabi::ALOCAT_MISSING`], which is what the § 47 Ziffer 1 window closing unsettled already means |
///
/// Wiring the first four is a three-file change and none of the files is this
/// one: a `PendingOutbox` in `mako-gabi-gas`, an `ErpEventType` variant plus its
/// `cloud_event_type()` arm in `mako-engine`, and a `map_message_type_to_erp_event`
/// arm in `makod`. Nothing fires until all three land — an unmapped
/// `message_type` is skipped by `OutboxErpWorker`, silently.
///
/// # Nothing subscribes either
///
/// `gabi-gas-agent` triggers only on [`gabi::ALOCAT_MISSING`], and agentd pins the
/// absence of an imbalance pattern. So an emitter for any of the ten has to
/// arrive with a subscriber, or it swaps one silence for another.
pub mod gabi {
    /// ⚠ phantom: no emitter.
    pub const MEASUREMENT_RECEIVED: &str = "de.mako.gabi.measurement.received";
    /// ⚠ phantom: no emitter.
    pub const ALLOCATION_COMPLETED: &str = "de.mako.gabi.allocation.completed";
    /// ⚠ phantom: no emitter.
    pub const NOMINATION_CREATED: &str = "de.mako.gabi.nomination.created";
    /// ⚠ phantom: no emitter.
    pub const NOMINATION_CONFIRMED: &str = "de.mako.gabi.nomination.confirmed";
    /// The FNB/MGV confirmed **less** than was nominated.
    ///
    /// Emitted by `makod` from `gabi-gas-nomination` when the NOMRES states a
    /// quantity below the nomination's. The BKV's portfolio is short by the
    /// difference until it re-nominates or buys the gap, so the `data` payload
    /// carries `gas_day`, `nominated_kwh`, `confirmed_kwh` and `curtailed_kwh`
    /// beside the parties.
    pub const NOMINATION_CURTAILED: &str = "de.mako.gabi.nomination.curtailed";
    /// The FNB/MGV refused the nomination.
    ///
    /// Emitted by `makod` from `gabi-gas-nomination`; the `data` payload
    /// carries `gas_day`, `reason` and the parties. Nothing flows on this
    /// nomination, so the BKV must re-nominate.
    pub const NOMINATION_REJECTED: &str = "de.mako.gabi.nomination.rejected";
    /// The `KoV` NOMRES window closed with no answer on file.
    ///
    /// Emitted by `makod` when the `gabi-gas-nomination` deadline fires: the
    /// nomination's status is unknown at gas-day start, which is an operator
    /// call rather than something to assume either way.
    pub const NOMRES_MISSING: &str = "de.mako.gabi.nomres.missing";
    /// ⚠ phantom: no emitter.
    pub const IMBALANCE_CALCULATED: &str = "de.mako.gabi.imbalance.calculated";
    /// ⚠ phantom: no emitter.
    pub const CORRECTION_CREATED: &str = "de.mako.gabi.correction.created";
    /// ⚠ phantom: no emitter.
    pub const INVOIC_MMM_RECEIVED: &str = "de.mako.gabi.invoic.mmm.received";
    /// ⚠ phantom: no emitter.
    pub const INVOIC_KAPAZITAET_RECEIVED: &str = "de.mako.gabi.invoic.kapazitaet.received";
    /// The § 47 Ziffer 1 KoV XV final-allocation window closed with no binding final
    /// ALOCAT on file, so the gas day's imbalance cannot be settled.
    ///
    /// Emitted by `makod` from the `gabi-gas-allocation` deadline via
    /// `ErpEventType::GabiFinalAllocationOverdue`. The `data` payload carries
    /// `gas_day`, `deadline_label`, `sender_eic`, `receiver_eic` and
    /// `pruefidentifikator` — the key the emitter actually writes
    /// (`mako_gabi_gas::allocation`). The operator's action is to open a
    /// Clearingfall with the FNB/MGV.
    pub const ALOCAT_MISSING: &str = "de.mako.gabi.alocat.missing";
    /// ⚠ phantom: no emitter.
    pub const GAS_QUALITY_VIOLATION: &str = "de.mako.gabi.quality.violation";
    /// ⚠ phantom: no emitter.
    pub const FINAL_ALOCAT_DEADLINE: &str = "de.mako.gabi.alocat.final.deadline";
}

/// Process-observability events (`de.mako.obs.*`).
///
/// Produced by the sweep workers of `processd`'s process read model
/// (`services/processd/src/obs/worker.rs`) and consumed by `agentd`
/// (`compliance-agent`, `deadline-alert-agent`).
pub mod obs {
    /// §20 EnWG STP parity-gap alert: the completion-rate gap between affiliate-
    /// and non-affiliate-initiated Anmeldungen exceeds the configured threshold.
    /// Emitted by processd's parity sweep; consumed by agentd (`compliance-agent`).
    pub const STP_PARITY_ALERT: &str = "de.mako.obs.stp.parity.alert";
    /// A tracked process is approaching its regulatory response deadline (within
    /// the warn window). Emitted per process by processd's deadline sweep; consumed
    /// by agentd (`deadline-alert-agent`).
    pub const DEADLINE_APPROACHING: &str = "de.mako.obs.deadline.approaching";
}

/// Sperr/Entsperr execution events (`de.mako.sperr.*`), emitted by `processd`'s
/// Sperrauftrag queue (NB role).
///
/// These are the **NB side**: the grid operator's record of a Sperr- or
/// Entsperrauftrag it received (ORDERS 17115/17117) and physically carried out.
/// They are not the LF's §41f notices — those are `de.mako.accounting.sperr*`.
///
/// Consumed by agentd's `sperrd-agent`, which watches the execution SLA and the
/// IFTSTA 21039 dispatch.
pub mod sperr {
    /// A Sperr-/Entsperrauftrag entered the field-service queue — either from an
    /// inbound ORDERS 17115/17117 or from an operator creating one directly.
    pub const AUFTRAG_EINGEGANGEN: &str = "de.mako.sperr.auftrag.eingegangen";
    /// The day a pending order may be carried out has arrived: its requested
    /// date, or at once for an order that names none. Announced once per
    /// order, with the Treffpunkt and the window.
    pub const AUFTRAG_FAELLIG: &str = "de.mako.sperr.auftrag.faellig";
    /// The field team carried the order out. The IFTSTA 21039 reporting
    /// `STS+Z37/Z38 → Z14 erfolgreich` has been handed to `makod`.
    pub const AUSGEFUEHRT: &str = "de.mako.sperr.ausgefuehrt";
    /// The order could not be carried out (`Z13 gescheitert`) — meter access
    /// denied, safety block, address not found. Carries the EBD Prüfschritt code
    /// so the LF learns *why* instead of waiting out its ORDRSP deadline.
    pub const FEHLGESCHLAGEN: &str = "de.mako.sperr.fehlgeschlagen";
    /// A Sperrversuch did not succeed but the order stays in the queue: GPKE
    /// Teil 2 Kap. 3.5.1.2 Nr. 5 gives the NB **two** Sperrversuche within one
    /// Sperrauftrag, and only the second turns into `FEHLGESCHLAGEN`.
    pub const VERSUCH_GESCHEITERT: &str = "de.mako.sperr.versuch.gescheitert";
    /// A pending order was withdrawn before execution (operator action, or an
    /// inbound ORDCHG 39000 Stornierung). No IFTSTA is dispatched.
    pub const STORNIERT: &str = "de.mako.sperr.storniert";
    /// A pending order is past the window GPKE Teil 2 Kap. 3.5.1.2 Nr. 1 gives the
    /// NB for the physical act — 6 Werktage after the frühestmöglicher
    /// Sperrtermin. Announced once per order.
    pub const AUSFUEHRUNG_UEBERFAELLIG: &str = "de.mako.sperr.ausfuehrung.ueberfaellig";
    /// An execution was reported for an order withdrawn before the report
    /// arrived. The supply was interrupted whatever the queue says, so the
    /// report is kept and a person resolves it; no IFTSTA is dispatched.
    pub const AUSFUEHRUNG_NACH_STORNO: &str = "de.mako.sperr.ausfuehrung.nach-storno";
    /// An order is terminal in `processd`'s Sperrauftrag queue but its IFTSTA 21039 has still not
    /// reached `makod` after the retry budget. Until it does, the LF's
    /// `gpke-sperrung-lf` process cannot close — this is the one state in the
    /// service that needs a human.
    pub const IFTSTA_AUSSTEHEND: &str = "de.mako.sperr.iftsta.ausstehend";
}

/// MaBiS Summenzeitreihe submission events (`de.mako.mabis.*`), emitted by
/// `netzbilanzd`.
///
/// Both are failure signals: a healthy submission cycle is silent, because the
/// scheduled Erstaufschlag run filing on time is the normal case and an event
/// per success would be noise nobody subscribes to.
pub mod mabis {
    /// A Summenzeitreihe aggregation or BIKO submission failed
    /// (BK6-24-174 Anlage 3 Kap. 3.10). Carries the run id, the
    /// Bilanzierungsgebiet, the period, the phase and `attempt_count` — after
    /// three attempts the scheduler stops retrying and a human has to look.
    pub const SUBMISSION_FAILED: &str = "de.mako.mabis.submission.failed";
    /// A negative Prüfmitteilung opened a Korrekturbedarf (Kap. 9.8.1): the BIKO
    /// or a BKV objected to a filed Summenzeitreihe, and a corrected version
    /// must be submitted within the Clearing window.
    pub const KORREKTURBEDARF_OPENED: &str = "de.mako.mabis.korrekturbedarf.opened";
}

/// Every concrete CloudEvents type in the catalog.
#[must_use]
pub fn all() -> &'static [&'static str] {
    &[
        // de.mako.engine.*
        mako::PROCESS_INITIATED,
        mako::PROCESS_ANSWERED,
        mako::PROCESS_COMPLETED,
        mako::PROCESS_FAILED,
        mako::APERAK_ACCEPTED,
        mako::APERAK_REJECTED,
        mako::ANTWORTFRIST_ABGELAUFEN,
        mako::CONTRL_RECEIVED,
        mako::MALO_IDENTIFIED,
        mako::ABMELDEANFRAGE_BEANTWORTET,
        mako::EDIFACT_OUTBOUND,
        mako::DEAD_LETTER_RECORDED,
        mako::NETZZUGANG_UEBERMITTLUNGSBEDARF,
        mako::WEBHOOK_TEST,
        // de.mako.markt.*
        markt::MALO_UPDATED,
        markt::MALO_STAMMDATEN_GEAENDERT,
        markt::STAMMDATEN_GEAENDERT,
        markt::MELO_UPDATED,
        markt::PARTNER_UPDATED,
        markt::NB_CONTRACT_UPDATED,
        markt::MSB_RAHMENVERTRAG_UPDATED,
        markt::GERAET_KONFIGURATION_UPDATED,
        markt::SR_KONFIGURATIONSPRODUKT_UPDATED,
        markt::NETZZUGANG_ANTRAG_UPDATED,
        markt::EINWILLIGUNG_ERTEILT,
        markt::EINWILLIGUNG_WIDERRUFEN,
        markt::VERSORGUNG_CHANGED,
        markt::VERSORGUNG_BELIEFERT,
        markt::VERSORGUNG_GAP_DETECTED,
        markt::VERSORGUNG_EOG_BEGONNEN,
        markt::VERSORGUNG_ERSATZ_AUSLAUFEND,
        markt::PRICAT_PUBLISHED,
        markt::MMMA_IMPORT_SUCCESS,
        markt::MMMA_IMPORT_FAILED,
        // de.mako.billing.*
        billing::RECHNUNG_ERSTELLT,
        billing::ABRECHNUNGSINFORMATION_MONATLICH,
        billing::XRECHNUNG_B2G_READY,
        // de.mako.invoic.*
        invoic::RECEIPT_DISPUTED,
        invoic::RECEIPT_SETTLED,
        invoic::PAYMENT_OVERDUE,
        // de.mako.eeg.*
        eeg::VERGUETUNG_BERECHNET,
        eeg::MARKTPRAEMIE_BERECHNET,
        eeg::SETTLEMENT_BATCH_DUE,
        eeg::ANLAGE_FOERDERUNG_AUSLAUFEND,
        eeg::ANLAGE_MASTR_REGISTRIERT,
        eeg::VERAEUSSERUNGSFORM_GEWECHSELT,
        // de.mako.accounting.*
        accounting::MAHNUNG_ISSUED,
        accounting::ABSCHLAG_POSTED,
        accounting::PAYMENT_DUE,
        accounting::PAYMENT_IMPORTED,
        accounting::ERSTATTUNG_FAELLIG,
        accounting::INTEREST_CHARGED,
        accounting::EEG_PAYOUT_REJECTED,
        accounting::JAHRESABSCHLUSS_ABGESCHLOSSEN,
        accounting::SPERRANDROHUNG,
        accounting::SPERRANKUENDIGUNG,
        accounting::SPERRAUFTRAG,
        accounting::ENTSPERRAUFTRAG,
        accounting::ABWENDUNG_ANGEBOTEN,
        accounting::ABWENDUNG_GEBROCHEN,
        accounting::BANKRUECKLAST,
        accounting::SEPA_COLLECTION_REJECTED,
        accounting::SEPA_REVERSAL_ISSUED,
        accounting::SEPA_RECALL_REQUESTED,
        accounting::SEPA_RECALL_RESOLVED,
        accounting::PAYEE_VERIFICATION_MISMATCH,
        // de.mako.netzbilanz.*
        netzbilanz::INVOIC_DRAFTED,
        netzbilanz::INVOIC_DISPATCHED,
        netzbilanz::INVOIC_DISPATCH_OVERDUE,
        netzbilanz::INVOIC_PAID,
        netzbilanz::INVOIC_DISPUTED,
        netzbilanz::KOSTENBLATT_COMPUTED,
        netzbilanz::KOSTENBLATT_DEADLINE_APPROACHING,
        // de.mako.messwert.*
        messwert::READING_QUALITY_WARNING,
        messwert::READING_DIRECT_STORED,
        messwert::READING_ORDER_CREATED,
        messwert::READING_ORDER_COMPLETED,
        messwert::READING_ORDER_FAILED,
        messwert::READING_CONFIRMATION_OVERDUE,
        messwert::READING_DELIVERY_OVERDUE,
        messwert::READING_DELIVERY_RESUMED,
        messwert::ESA_TYP2_DELIVERY_OVERDUE,
        messwert::ESA_TYP2_DELIVERY_RESUMED,
        messwert::CLS_COMPLIANCE_ISSUE,
        messwert::CLS_COMPLIANCE_RESOLVED,
        messwert::SMGW_CERT_EXPIRY_WARNING,
        // de.mako.tarif.*
        tarif::PRODUCT_UPDATED,
        tarif::ANGEBOT_ANGENOMMEN,
        tarif::ANGEBOT_ABGELAUFEN,
        tarif::EPEX_MISSING,
        // de.mako.vertrag.*
        vertrag::ABGESCHLOSSEN,
        vertrag::AKTIV,
        vertrag::LIEFERBEGINN_BESTAETIGT,
        vertrag::LIEFERBEGINN_ABGELEHNT,
        vertrag::ERSATZVERSORGUNG_BEGONNEN,
        vertrag::ZUORDNUNG_BEENDET,
        vertrag::KUENDIGUNG_VORVERSORGER_BESTAETIGT,
        vertrag::KUENDIGUNG_VORVERSORGER_ABGELEHNT,
        vertrag::KUENDIGUNG_NEULIEFERANT_EINGEGANGEN,
        vertrag::GEKUENDIGT,
        vertrag::KUENDIGUNG,
        vertrag::KUENDIGUNG_WIDERRUFEN,
        vertrag::TARIFWECHSEL,
        vertrag::TARIFWECHSEL_GEPLANT,
        vertrag::PREISGARANTIE_HINTERLEGT,
        vertrag::PREISAENDERUNG_ANKUENDIGUNG,
        vertrag::AUTOERNEUERUNG_ANKUENDIGUNG,
        vertrag::ABLAUF_ANKUENDIGUNG,
        vertrag::BESTELLUNG_EINGEGANGEN,
        vertrag::BESTELLUNG_ANGENOMMEN,
        vertrag::BESTELLUNG_ABGELEHNT,
        vertrag::WIDERRUF_EINGEGANGEN,
        // de.mako.vpp.*
        vpp::DISPATCH_CONFIRMED,
        vpp::SETTLEMENT_BERECHNET,
        // de.mako.agent.*
        agent::DECISION_MADE,
        // de.mako.gabi.*
        gabi::MEASUREMENT_RECEIVED,
        gabi::ALLOCATION_COMPLETED,
        gabi::NOMINATION_CREATED,
        gabi::NOMINATION_CURTAILED,
        gabi::NOMINATION_REJECTED,
        gabi::NOMRES_MISSING,
        gabi::NOMINATION_CONFIRMED,
        gabi::IMBALANCE_CALCULATED,
        gabi::CORRECTION_CREATED,
        gabi::INVOIC_MMM_RECEIVED,
        gabi::INVOIC_KAPAZITAET_RECEIVED,
        gabi::ALOCAT_MISSING,
        gabi::GAS_QUALITY_VIOLATION,
        gabi::FINAL_ALOCAT_DEADLINE,
        // de.mako.obs.*
        obs::STP_PARITY_ALERT,
        obs::DEADLINE_APPROACHING,
        // de.mako.sperr.*
        sperr::AUFTRAG_EINGEGANGEN,
        sperr::AUFTRAG_FAELLIG,
        sperr::VERSUCH_GESCHEITERT,
        sperr::AUSFUEHRUNG_UEBERFAELLIG,
        sperr::AUSFUEHRUNG_NACH_STORNO,
        sperr::AUSGEFUEHRT,
        sperr::FEHLGESCHLAGEN,
        sperr::STORNIERT,
        sperr::IFTSTA_AUSSTEHEND,
        // de.mako.mabis.*
        mabis::SUBMISSION_FAILED,
        mabis::KORREKTURBEDARF_OPENED,
    ]
}

/// The canonical event-type pattern matcher, shared by every subscription
/// mechanism in the workspace (marktd webhook subscriptions, agentd trigger
/// patterns).
///
/// Semantics: `*` matches any (possibly empty) sequence, `?` matches exactly
/// one character, everything else is literal. A bare `*` matches everything.
/// Trailing-`*` prefix patterns (`de.mako.engine.*`) therefore behave exactly like
/// the historical marktd prefix matcher, and mid-pattern globs
/// (`de.*.rechnung.*`) work too.
///
/// There is deliberately ONE implementation: before 2026-07 marktd and agentd
/// each carried their own with silently different semantics (exact+prefix vs
/// full glob).
#[must_use]
pub fn matches(pattern: &str, event_type: &str) -> bool {
    if pattern == "*" {
        return true;
    }
    let p: Vec<char> = pattern.chars().collect();
    let v: Vec<char> = event_type.chars().collect();
    let mut pi = 0usize;
    let mut vi = 0usize;
    let mut star_pi: Option<usize> = None;
    let mut star_vi = 0usize;

    while vi < v.len() {
        if pi < p.len() && (p[pi] == '?' || p[pi] == v[vi]) {
            pi += 1;
            vi += 1;
        } else if pi < p.len() && p[pi] == '*' {
            star_pi = Some(pi);
            star_vi = vi;
            pi += 1;
        } else if let Some(sp) = star_pi {
            pi = sp + 1;
            star_vi += 1;
            vi = star_vi;
        } else {
            return false;
        }
    }
    while pi < p.len() && p[pi] == '*' {
        pi += 1;
    }
    pi == p.len()
}

#[cfg(test)]
mod matcher_tests {
    use super::matches;

    #[test]
    fn exact_and_bare_star() {
        assert!(matches(
            super::mako::PROCESS_INITIATED,
            super::mako::PROCESS_INITIATED
        ));
        assert!(!matches(
            super::mako::PROCESS_INITIATED,
            super::mako::PROCESS_COMPLETED
        ));
        assert!(matches("*", "de.anything.at.all"));
    }

    #[test]
    fn trailing_star_is_prefix_match() {
        // The historical marktd subscription semantics.
        assert!(matches(
            "de.mako.engine.*",
            "de.mako.engine.process.initiated"
        ));
        assert!(matches("de.mako.markt.*", "de.mako.markt.malo.updated"));
        assert!(!matches("de.mako.engine.*", "de.mako.markt.malo.updated"));
        // Prefix boundary is character-wise:
        // `starts_with(trim_end_matches('*'))`.
        assert!(matches(
            "de.mako.engine.process.*",
            "de.mako.engine.process.failed"
        ));
    }

    #[test]
    fn mid_glob_and_question_mark() {
        assert!(matches(
            "de.mako.*.rechnung.erstellt",
            "de.mako.billing.rechnung.erstellt"
        ));
        assert!(matches(
            "de.mako.e?g.verguetung.berechnet",
            "de.mako.eeg.verguetung.berechnet"
        ));
        assert!(!matches(
            "de.mako.e?g.verguetung.berechnet",
            "de.mako.eeeg.verguetung.berechnet"
        ));
    }

    #[test]
    fn empty_pattern_matches_only_empty() {
        assert!(matches("", ""));
        assert!(!matches("", "de.x"));
    }
}

#[cfg(test)]
mod tests {
    use super::all;

    /// Every type is `de.mako.<domain>.<fact>`: `de.mako` says whose contract
    /// it is, and the domain is the one glob a subscriber of that emitter
    /// names. A type under a bare `de.<domain>` collides with whatever another
    /// system publishes under the same word.
    #[test]
    fn every_type_is_de_mako_domain_fact() {
        for ty in all() {
            let mut segments = ty.split('.');
            assert_eq!(
                (segments.next(), segments.next()),
                (Some("de"), Some("mako")),
                "{ty} must start with `de.mako.`"
            );
            assert!(
                segments.count() >= 2,
                "{ty} must name a domain and a fact after `de.mako.`"
            );
        }
    }

    /// **Every declared type is in the catalogue.**
    ///
    /// `all()` is what a subscriber is checked against, what an inventory
    /// counts, and what a doc table is generated from. A `pub const` missing
    /// from it is a published type nothing can subscribe to: `agentd`'s
    /// subscription guard refuses a pattern that matches no catalogue entry, so
    /// a specialist that should watch it *cannot be wired* — and the refusal
    /// names the pattern, which reads like a typo rather than like a gap here.
    /// The phantom check asks the opposite question — *is this referenced
    /// anywhere* — and cannot see a constant that is emitted and uncatalogued.
    #[test]
    fn every_declared_constant_is_in_the_catalogue() {
        let src = include_str!("lib.rs");
        let catalog = src.split("#[cfg(test)]").next().expect("catalog section");

        let lines: Vec<&str> = catalog.lines().collect();
        let declared: Vec<String> = lines
            .iter()
            .enumerate()
            .filter_map(|(i, line)| {
                let rest = line.trim().strip_prefix("pub const ")?;
                // rustfmt moves a long value onto the next line.
                let joined = match lines.get(i + 1) {
                    Some(next) if !rest.contains("= \"") => format!("{rest} {}", next.trim()),
                    _ => rest.to_owned(),
                };
                let (_, value) = joined.split_once("= \"")?;
                value.split('"').next().map(str::to_owned)
            })
            .filter(|v| v.starts_with("de."))
            .collect();

        assert!(
            declared.len() > 80,
            "parsed only {} constants — the parser broke, not the catalog",
            declared.len()
        );

        let missing: Vec<&String> = declared
            .iter()
            .filter(|v| !all().contains(&v.as_str()))
            .collect();
        assert!(
            missing.is_empty(),
            "these event types are declared and absent from `all()`, so nothing can \
             subscribe to them and no inventory counts them: {missing:#?}"
        );
    }

    /// A constant nothing references must say so.
    ///
    /// `⚠ phantom:` marks a type the catalog declares but no service emits, so
    /// any constant not named anywhere outside this crate must carry it. The
    /// reverse does not hold: being *named* outside this crate is not being
    /// emitted (`de.mako.eeg.compliance.*` is subscribed by agentd with no emitter),
    /// so a marked constant this test would not demand is legitimate.
    #[test]
    fn unreferenced_constants_are_marked_phantom() {
        let src = include_str!("lib.rs");
        let catalog = src.split("#[cfg(test)]").next().expect("catalog section");

        // Every `pub const NAME: &str = "value";` with its module and the doc
        // block above it.
        let lines: Vec<&str> = catalog.lines().collect();
        let mut entries: Vec<Entry> = Vec::new();
        let mut module = String::new();
        for (i, line) in lines.iter().enumerate() {
            let trimmed = line.trim();
            if let Some(rest) = trimmed.strip_prefix("pub mod ") {
                module = rest.trim_end_matches(" {").trim().to_owned();
                continue;
            }
            let Some(rest) = trimmed.strip_prefix("pub const ") else {
                continue;
            };
            let Some(name) = rest.split(':').next() else {
                continue;
            };
            // rustfmt moves a long value onto the next line.
            let joined = match lines.get(i + 1) {
                Some(next) if !rest.contains("= \"") => format!("{rest} {}", next.trim()),
                _ => rest.to_owned(),
            };
            let Some(value) = joined
                .split_once("= \"")
                .and_then(|(_, v)| v.split('"').next())
            else {
                continue;
            };
            // Walk back over *this* constant's own doc block only. A fixed
            // lookback window spans into the previous entry's comment, and in
            // `gabi` every neighbour carries the marker — so a constant whose
            // own marker is missing would still read as marked.
            let mut phantom = false;
            for prev in lines[..i].iter().rev() {
                let t = prev.trim();
                if t.starts_with("///") {
                    if t.contains("⚠ phantom:") {
                        phantom = true;
                    }
                } else if !t.is_empty() {
                    break;
                }
            }
            entries.push(Entry {
                module: module.clone(),
                name: name.trim().to_owned(),
                value: value.to_owned(),
                phantom,
            });
        }
        assert!(
            entries.len() > 80,
            "parsed only {} constants — the parser broke, not the catalog",
            entries.len()
        );

        // Concatenate every other Rust source in the workspace.
        let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .parent()
            .and_then(std::path::Path::parent)
            .expect("workspace root");
        let mut blob = String::new();
        for dir in ["crates", "services"] {
            collect_rs(&root.join(dir), &mut blob);
        }

        let unmarked: Vec<&str> = entries
            .iter()
            .filter(|e| !e.phantom && !e.is_referenced(&blob, &entries))
            .map(|e| e.name.as_str())
            .collect();

        assert!(
            unmarked.is_empty(),
            "these constants are referenced nowhere outside `mako-events` but carry no \
             `⚠ phantom:` marker:\n  {unmarked:?}\n\
             Either wire an emitter, or document the gap with `⚠ phantom:` so the \
             catalog does not imply the event exists."
        );
    }

    /// One catalogue constant as the phantom guard parses it.
    struct Entry {
        module: String,
        name: String,
        value: String,
        phantom: bool,
    }

    impl Entry {
        /// Is this constant named anywhere outside `mako-events`?
        ///
        /// The bare constant name is **not** enough on its own when two modules
        /// declare the same one. `vpp::SETTLEMENT_BERECHNET` is emitted by
        /// `billingd`; a search for the string `SETTLEMENT_BERECHNET` therefore
        /// hit, and reported the long-dead `eeg::SETTLEMENT_BERECHNET` — which
        /// no service emitted and no glob matched — as live. The marker it
        /// should have carried was never demanded, so the catalog declared a
        /// settlement type that could not fire, with a doc comment naming an
        /// emitter that emits something else.
        ///
        /// So a name shared by two modules must be found *qualified*
        /// (`eeg::SETTLEMENT_BERECHNET`) or by its wire value. A unique name
        /// still matches bare, because that is how most call sites spell it
        /// after a grouped `use`.
        fn is_referenced(&self, blob: &str, all: &[Entry]) -> bool {
            if blob.contains(&self.value)
                || blob.contains(&format!("{}::{}", self.module, self.name))
            {
                return true;
            }
            let unique = all.iter().filter(|e| e.name == self.name).count() == 1;
            unique && blob.contains(&self.name)
        }
    }

    /// Append every `.rs` file under `dir` (skipping this crate) to `out`.
    fn collect_rs(dir: &std::path::Path, out: &mut String) {
        let Ok(entries) = std::fs::read_dir(dir) else {
            return;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            if path.is_dir() {
                if path.file_name().is_some_and(|n| n == "mako-events") {
                    continue;
                }
                collect_rs(&path, out);
            } else if path.extension().is_some_and(|e| e == "rs")
                && let Ok(s) = std::fs::read_to_string(&path)
            {
                out.push_str(&s);
            }
        }
    }

    /// Namespaces whose domain vocabulary is German keep German participles.
    ///
    /// `de.mako.vertrag.*` names every contract-lifecycle fact in the contract's own
    /// language (`gekuendigt`, `kuendigung-widerrufen`), so an English
    /// participle on a German noun makes a subscriber guess which language each
    /// fact uses. Technical or English-domain namespaces (`de.mako.engine.*`,
    /// `de.mako.gabi.*`, `de.mako.accounting.*`) stay English.
    #[test]
    fn german_namespaces_use_german_participles() {
        /// Namespaces whose events are named in German.
        const GERMAN_NAMESPACES: &[&str] = &["vertrag"];
        /// English participles that have an established German form already in
        /// use elsewhere in the catalog.
        const ENGLISH_PARTICIPLES: &[&str] = &[
            "updated",
            "changed",
            "created",
            "deleted",
            "stored",
            "replaced",
            "cancelled",
            "canceled",
            "renewed",
            "expired",
            "planned",
        ];

        for ty in all() {
            let Some(ns) = ty.split('.').nth(2) else {
                continue;
            };
            if !GERMAN_NAMESPACES.contains(&ns) {
                continue;
            }
            for bad in ENGLISH_PARTICIPLES {
                assert!(
                    !ty.ends_with(&format!("-{bad}")) && !ty.ends_with(&format!(".{bad}")),
                    "{ty}: `de.mako.{ns}.*` names its facts in German — use the German \
                     participle instead of {bad:?} (e.g. `preisgarantie-hinterlegt`, \
                     not `preisgarantie-updated`)"
                );
            }
        }
    }

    #[test]
    fn segments_use_hyphen_not_underscore() {
        for ty in all() {
            assert!(
                !ty.contains('_'),
                "{ty} must join multi-word segments with `-`, not `_`"
            );
            for segment in ty.split('.') {
                assert!(
                    !segment.is_empty(),
                    "{ty} must not contain an empty segment"
                );
                assert!(
                    !segment.starts_with('-') && !segment.ends_with('-'),
                    "{ty}: segment {segment:?} must not start or end with `-`"
                );
                assert!(
                    segment
                        .bytes()
                        .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-'),
                    "{ty}: segment {segment:?} must match [a-z0-9-]+"
                );
            }
        }
    }

    /// No two catalog entries may differ only by separator or case.
    #[test]
    fn no_two_types_normalise_to_the_same_name() {
        let mut seen: std::collections::HashMap<String, &str> = std::collections::HashMap::new();
        for ty in all() {
            let key = ty.replace(['-', '_'], "").to_lowercase();
            if let Some(prev) = seen.insert(key, ty) {
                assert_eq!(prev, *ty, "{prev} and {ty} collide after normalisation");
            }
        }
    }

    #[test]
    fn every_type_is_lowercase() {
        for ty in all() {
            assert_eq!(
                *ty,
                ty.to_lowercase(),
                "{ty} must be entirely lowercase (CloudEvents type convention)"
            );
        }
    }

    #[test]
    fn every_type_has_valid_segments() {
        for ty in all() {
            assert!(
                !ty.contains(' ') && !ty.contains('*'),
                "{ty} must be a concrete type — no whitespace, no globs"
            );
            for segment in ty.split('.') {
                assert!(!segment.is_empty(), "{ty} has an empty `.` segment");
                assert!(
                    segment
                        .chars()
                        .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || "-_".contains(c)),
                    "{ty}: segment `{segment}` has characters outside [a-z0-9_-]"
                );
            }
        }
    }

    #[test]
    fn no_duplicates() {
        let types = all();
        let mut seen = std::collections::BTreeSet::new();
        for ty in types {
            assert!(seen.insert(*ty), "duplicate catalog entry: {ty}");
        }
    }
}
