// Cedar ABAC policies for accountingd (Massenkontokorrent / customer ledger, LF role)
//
// Context fields:
//   context.principal_tenant  — mako_tenant JWT claim
//   context.principal_roles   — mako_roles JWT claim
//   context.resource_tenant   — owning tenant of the target data row
//   context.principal_advisory — true for an advisory (agent) key; see the
//                                `advisory-is-read-only` forbid at the end
//
// Authentication says who is calling; this says what they may do with the most
// sensitive data the platform holds. Reads are split three ways because a
// customer's balance, their IBAN, and the whole book's aging list leak very
// different things.
//
// Actions
// -------
//   "read-account"       — GET  a customer's account, balance, Kontokorrent,
//                          Kontoauszug, open items, Vorauszahlung, payment plans,
//                          interest charges, business-partner aggregates
//   "read-banking"       — GET  a SEPA mandate or Zahlungsinformation, the
//                          collection entries of a run. Split from
//                          "read-account" because these expose the IBAN and the
//                          instructions that move money.
//   "read-eeg-payouts"   — GET  the EEG payout orders and a payout's pain.001 XML,
//                          MCP `list_eeg_payouts` — the Netzbetreiber's payments
//   "read-books"         — GET  the trial balance, aging, the dunning list, the
//                          period seals and the audit proofs. Book-level reads
//                          that span the whole tenant rather than one customer.
//   "write-account"      — PUT  account master data, Abschlag, Vorauszahlung,
//                          Zahlungsinformation, business-partner link
//   "sync-verbraucher"   — PUT  an account's § 13 BGB Verbraucher status. Held
//                          to vertragd's service principal (the
//                          `[[oidc.service_keys]]` entry named `vertragd`): the
//                          contract is the status's one source, and the status
//                          decides the § 288 Abs. 2 BGB rate and the Abs. 5
//                          Pauschale
//   "post-entry"         — POST a manual ledger booking, a clearing, a clearing
//                          reset, an interest charge, a reconcile, a parked
//                          booking's rebook or discard
//   "manage-dunning"     — POST Mahnstufe escalation/resolution, the §41g Abs. 1
//                          S. 2 Abwendungsvereinbarung offer, placing and lifting
//                          a Mahnsperre (dunning lock), and recording or closing
//                          a §41f Abs. 3 S. 3-5 Forderungseinwand
//   "manage-sepa"        — POST a mandate, a collection run, a pain.002 import,
//                          a pain.007 reversal; DELETE a mandate
//   "import-payments"    — POST camt.052/053/054 and the flat payment import
//   "run-payout"         — POST an EEG payout run, PUT its pain.002 status
//   "close-period"       — POST the Jahresabschluss and the Festschreibung seal
//   "read-enfg"          — GET  the EEG/KWKG payments made per month (§ 13 Abs. 1 EnFG)
//                          and the EEG Rückforderungen
//   "record-aufrechnung" — POST an Aufrechnung against an EEG claim (§ 13 Abs. 1 Satz 2 EnFG)
//   "record-rueckzahlung" — POST a plant operator's repayment of an EEG overpayment
//   "erase-pii"          — POST the GDPR Art. 17 anonymization
//   "read-policy"        — GET  /api/v1/policy, MCP `get_policy` — the posture report
//   "read-config"        — GET  /admin/einrichtung — the configuration findings
//   "use-mcp"            — permission to speak MCP at all. The gate the shared
//                          middleware applies to every frame; what a frame may
//                          then *do* is decided per tool, below.
//
// The inbound `/webhook` is HMAC-authenticated, not OIDC, and carries no Cedar
// action.
//
// The MCP surface
// ---------------
// It is not read-only by construction: `post_manual_booking` posts a Buchung to
// a customer's Kontokorrent, `run_abschlag_cycle` raises an Abschlagsforderung
// against every account due that day, `import_payments` books a ZAHLUNG per
// CAMT.054 entry, `update_abschlag` rewrites the monthly advance and the SEPA
// billing day, and `run_sepa_collection` emits a bank-submittable pain.008
// carrying every mandate's IBAN — five of eighteen tools.
//
// `mcp_server::tool_action` therefore maps every tool to the action its REST
// twin enforces, `mcp_server::mcp_auth_middleware` checks it before the frame
// is dispatched, and a `tools/call` naming a tool with no mapping is refused.
// Reads are mapped too, not only the five writes: `read-account` is open to any
// role of the tenant while `read-banking` and `read-books` are held to LF/MSB,
// so a blanket gate would let an ESA's token read the mandate register and
// the whole aging list through MCP after its REST twin refused.
//
// Roles are the platform's **market** roles (`mako_roles`). accountingd is an LF
// service: the retail supplier keeps the Kundenkonto. MSB is admitted because a
// Messstellenbetreiber runs the same receivable machinery against its own
// Messentgelt invoices. The EEG payouts and the EnFG ledger are the
// Netzbetreiber's and held to NB alone (see "EnFG Belastungsausgleich").

// ── Reads: one customer ───────────────────────────────────────────────────────
// Any role may read their own tenant's customer accounts.
permit(
    principal,
    action in [
        Action::"read-account",
        Action::"read-policy",
        Action::"read-config"
    ],
    resource
) when {
    context.principal_tenant == context.resource_tenant &&
    !context.principal_roles.isEmpty()
};

// ── Reads: bank details and payment instructions ──────────────────────────────
// An IBAN, a mandate and a pain.001 are together everything needed to collect
// from — or pay out to — a bank account, so they are held to the roles that
// operate the service rather than to any role.
permit(
    principal,
    action == Action::"read-banking",
    resource
) when {
    context.principal_tenant == context.resource_tenant &&
    context.principal_roles.containsAny(["LF", "MSB"])
};

// ── Reads: the books ──────────────────────────────────────────────────────────
// Tenant-wide rather than per-customer: the trial balance and the aging list are
// the whole receivable position, and the seals and proofs are the § 147 AO
// evidence chain.
permit(
    principal,
    action == Action::"read-books",
    resource
) when {
    context.principal_tenant == context.resource_tenant &&
    context.principal_roles.containsAny(["LF", "MSB"])
};

// ── Writes that move money or change what a customer owes ─────────────────────
permit(
    principal,
    action in [
        Action::"write-account",
        Action::"post-entry",
        Action::"manage-sepa",
        Action::"import-payments"
    ],
    resource
) when {
    context.principal_tenant == context.resource_tenant &&
    context.principal_roles.containsAny(["LF", "MSB"])
};

// ── The § 13 BGB status: one writer ──────────────────────────────────────────
// No market role grants it: an operator holding `LF` writes the account's
// master data, not the Verbraucher status of the contract behind it.
permit(
    principal == User::"vertragd",
    action == Action::"sync-verbraucher",
    resource
) when {
    context.principal_tenant == context.resource_tenant
};

// The delivery provider attests arrival of the exact notice sent to the household.
permit(principal == User::"notice-delivery", action == Action::"confirm-notice-delivery", resource)
when { context.principal_tenant == context.resource_tenant };

// ── EnFG Belastungsausgleich ──────────────────────────────────────────────────
// The EEG and KWKG payments are the Netzbetreiber's: § 19 Abs. 1 EEG 2023 gives
// the plant operator its claim „gegen den Netzbetreiber", and § 13 Abs. 1 EnFG
// has the ÜNB reimburse „ihren nachgelagerten Verteilernetzbetreibern". Running
// a payout and recording its pain.002 status, reading the payout orders, what
// was paid and what is owed back, recording an Aufrechnung that counts as paid and recording a plant
// operator's repayment of an overpayment are held to NB; LF and MSB pay no EEG.
permit(
    principal,
    action in [
        Action::"run-payout",
        Action::"read-eeg-payouts",
        Action::"read-enfg",
        Action::"record-aufrechnung",
        Action::"record-rueckzahlung"
    ],
    resource
) when {
    context.principal_tenant == context.resource_tenant &&
    context.principal_roles.contains("NB")
};

// ── Dunning and the §§41f/41g disconnection sequence ──────────────────────────
// Every act here moves a household customer toward, or away from, having their
// electricity cut off: a Mahnstufe escalation feeds the sequence, a Mahnsperre
// stops it, lifting one for `vereinbarung_gebrochen` (§41g Abs. 1 S. 11) starts
// it again, and a Forderungseinwand takes a disputed amount out of the arrears
// the §41f Abs. 3 threshold is measured against. Restricted to the supplier role
// that carries the §41f obligations.
permit(
    principal,
    action == Action::"manage-dunning",
    resource
) when {
    context.principal_tenant == context.resource_tenant &&
    context.principal_roles.contains("LF")
};

// ── Closing the books ─────────────────────────────────────────────────────────
// A Festschreibung is irreversible: it commits to the closing balances of a
// period and sets a watermark that refuses every later booking dated into it
// (GoBD / § 146 AO / § 239 HGB). The Jahresabschluss settles a customer's year.
permit(
    principal,
    action == Action::"close-period",
    resource
) when {
    context.principal_tenant == context.resource_tenant &&
    context.principal_roles.contains("LF")
};

// ── GDPR Art. 17 erasure ──────────────────────────────────────────────────────
// Irreversible destruction of personal data, deliberately narrower than the other
// writes: it is a data-protection act, not an accounting one, and the financial
// records it leaves behind must survive it (§ 257 Abs. 1, 4 HGB).
permit(
    principal,
    action == Action::"erase-pii",
    resource
) when {
    context.principal_tenant == context.resource_tenant &&
    context.principal_roles.contains("LF")
};

// ── Speaking MCP at all ───────────────────────────────────────────────────────
// Deliberately the weakest grant in this file: it says only that the caller may
// open the surface, list the tools and read a prompt. Every `tools/call` is then
// held to the action its REST twin enforces, so this grant on its own reaches no
// customer balance, no IBAN and no ledger write.
permit(
    principal,
    action == Action::"use-mcp",
    resource
) when {
    context.principal_tenant == context.resource_tenant &&
    !context.principal_roles.isEmpty()
};

// Note on the role axis
// ---------------------
// There is deliberately no job-function axis (clerk / accountant / admin) here.
// The platform's JWTs carry market roles, and inventing a second vocabulary this
// service alone understands would put an authorization decision behind a claim
// nothing else issues. Finer separation of duties belongs in the IdP.

// ── An advisory principal reads and never writes ──────────────────────────────
// The roles that may read the bank details and the books (`LF`, `MSB`) are the
// roles that hold every write above, so a key that serves an advisory agent —
// one granted `list_sepa_collections` to reconcile payments — would otherwise
// hold every money-moving write as well. A `forbid` overrides every `permit`,
// so whatever roles such a key carries, it is refused each mutating action and
// keeps the reads its roles grant.
//
// The action list is every action of this file except the reads
// (`read-account`, `read-banking`, `read-books`, `read-eeg-payouts`,
// `read-enfg`, `read-policy`,
// `read-config`) and `use-mcp`;
// `the_advisory_forbid_names_every_mutating_action` pins it to the actions the
// handlers check.
@id("advisory-is-read-only")
forbid(
    principal,
    action in [
        Action::"write-account",
        Action::"sync-verbraucher",
        Action::"confirm-notice-delivery",
        Action::"post-entry",
        Action::"manage-dunning",
        Action::"manage-sepa",
        Action::"import-payments",
        Action::"run-payout",
        Action::"record-aufrechnung",
        Action::"record-rueckzahlung",
        Action::"close-period",
        Action::"erase-pii"
    ],
    resource
) when {
    context.principal_advisory
};
