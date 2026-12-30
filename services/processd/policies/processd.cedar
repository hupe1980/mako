// Cedar ABAC policies for processd
//
// Context fields injected by every handler check:
//   context.principal_tenant  — mako_tenant JWT claim
//   context.principal_roles   — mako_roles JWT claim  (e.g. ["LF", "NB"])
//   context.resource_tenant   — owning tenant of the target data row
//
// Completeness:
//   Cedar is default-deny, so an action checked in a handler but named in no
//   policy below makes that endpoint return 403 to every caller. The
//   `authorization_guard` test pins both directions — every action checked in
//   code is permitted here, and every action permitted here is checked in code.
//
// Why writes are role-gated:
//   processd does not merely report decisions, it *makes* them. Approving a
//   queue entry dispatches the market answer; `start-supply` / `end-supply`
//   initiate and terminate a supply relationship on the market. Those are the
//   LF's own processes, so they require the LF role rather than "any
//   authenticated caller" — an NB principal holding a token for this
//   deployment has no business starting a supply in the operator's name.

// ── Reads — any role of the tenant ───────────────────────────
//
// The decision log, the approval queue and the EoG case log are operational
// evidence: § 20 Abs. 1 EnWG parity audits and the § 38 EnWG timer both have to
// be readable by whoever is answering for them. The process read model —
// `read-process` (`/obs/processes`), `read-kpi` (`/obs/kpis` and the § 7a Abs. 5
// EnWG Gleichbehandlung report), `read-overdue` (`/obs/overdue`) — is the same
// kind of evidence, read by the same callers. `read-policy` (`/api/v1/policy`)
// and `read-config` (`/admin/einrichtung`) are the operator policy and the
// configuration findings the runner built at boot — read-only, secrets never
// in them.

permit(
    principal,
    action in [
        Action::"read-decisions",
        Action::"read-queue",
        Action::"read-eog",
        Action::"read-neuanlage",
        Action::"read-process",
        Action::"read-kpi",
        Action::"read-overdue",
        Action::"use-mcp",
        Action::"read-policy",
        Action::"read-config"
    ],
    resource
) when {
    context.principal_tenant == context.resource_tenant &&
    !context.principal_roles.isEmpty()
};

// ── Deciding a queued process — NB, LF or MSB ────────────────────────────────
//
// An approval-queue entry is decided by the role that owes the answer: the NB
// for an escalated or held-back GPKE / GeLi Gas Anmeldung, the LF for the GPKE
// Lieferende / Beendigung der Zuordnung queries, the MSB for an escalated
// MSB-Wechsel or a § 14a Steuerungsauftrag whose SteuerbareRessource could not
// be auto-checked. Approving dispatches the market message, so this is a write.
//
// Every role that enqueues must appear here: an entry whose role is absent is a
// permanent 403.

permit(
    principal,
    action == Action::"decide-queue",
    resource
) when {
    context.principal_tenant == context.resource_tenant &&
    (context.principal_roles.contains("NB") ||
     context.principal_roles.contains("LF") ||
     context.principal_roles.contains("MSB"))
};

// ── A counterparty's Akte — the market roles ─────────────────────────────────
//
// `GET /api/v1/counterparties` and its MCP tools show how a Marktpartner
// answered the processes we started in a role. Over REST and MCP the rows are
// kept to the caller's own Marktrollen, so an LF never reads the NB side's
// processes (§ 6a Abs. 1 EnWG: „die Vertraulichkeit wirtschaftlich sensibler
// Informationen … gewahrt wird").

permit(
    principal,
    action == Action::"read-counterparty",
    resource
) when {
    context.principal_tenant == context.resource_tenant &&
    (context.principal_roles.contains("NB") ||
     context.principal_roles.contains("LF") ||
     context.principal_roles.contains("MSB"))
};

// ── Klärfälle — a market role, or ADMIN ──────────────────────────────────────
//
// `GET /api/v1/klaerfaelle[/{id}]` and MCP `list_klaerfaelle` / `get_klaerfall`
// read the cases of the caller's own Marktrollen (the role mako acted in on the case's process); a
// case on no process is listed to `ADMIN` alone. A role-less caller would read
// nothing, so it is refused here rather than answered with an empty list.

permit(
    principal,
    action == Action::"read-case",
    resource
) when {
    context.principal_tenant == context.resource_tenant &&
    (context.principal_roles.contains("NB") ||
     context.principal_roles.contains("LF") ||
     context.principal_roles.contains("MSB") ||
     context.principal_roles.contains("ADMIN"))
};

// ── Working a Klärfall — a market role, or ADMIN ─────────────────────────────
//
// `POST /api/v1/klaerfaelle/{id}/assign` and `/resolve` (MCP `assign_klaerfall`,
// `resolve_klaerfall`) take a case or close it without a market message; both
// are journaled against the principal. The case itself is still kept to the
// caller's Marktrollen by the read the route runs first.

permit(
    principal,
    action in [Action::"assign-case", Action::"resolve-case"],
    resource
) when {
    context.principal_tenant == context.resource_tenant &&
    (context.principal_roles.contains("NB") ||
     context.principal_roles.contains("LF") ||
     context.principal_roles.contains("MSB") ||
     context.principal_roles.contains("ADMIN"))
};

// ── Dispatching a Klärfall's correction — a market role ──────────────────────
//
// `POST /api/v1/klaerfaelle/{id}/dispatch` (MCP `dispatch_klaerfall`) sends a
// market message through the Freigabe decision path. It needs this action and
// the command's own: `decide-queue`, in the Marktrolle the Freigabe owes the
// answer as — so `ADMIN`, which may close a case, never sends one.

permit(
    principal,
    action == Action::"dispatch-case",
    resource
) when {
    context.principal_tenant == context.resource_tenant &&
    (context.principal_roles.contains("NB") ||
     context.principal_roles.contains("LF") ||
     context.principal_roles.contains("MSB"))
};

// ── Identifying a Neuanlage — NB only ────────────────────────────────────────
//
// `PUT /api/v1/neuanlage/{id}/identifikation` names the Marktlokation the NB
// matched a newly commissioned Anmeldung to. It is what ends the `E_0608`
// Prüflauf and lets the answer go out, so it is a write and it belongs to the
// grid operator's own NIS — no other role has a basis for it.

permit(
    principal,
    action == Action::"identify-neuanlage",
    resource
) when {
    context.principal_tenant == context.resource_tenant &&
    context.principal_roles.contains("NB")
};

// ── Initiating a supply process — LF only ────────────────────────────────────
//
// `start-supply` dispatches UTILMD 55001/44001 and `end-supply` 55004/44004; both
// commit the operator to a market position in the LF role. § 7 EnWG separation
// is enforced at the binary level by the `role-lf-*` Cargo features; this is
// the same boundary at the token level.

permit(
    principal,
    action == Action::"initiate-supply",
    resource
) when {
    context.principal_tenant == context.resource_tenant &&
    context.principal_roles.contains("LF")
};

// ── Rebuilding the process read model — ADMIN only ───────────────────────────
//
// `POST /api/v1/obs/rebuild` replays marktd's CloudEvent log into
// `process_projections`. It rewrites the evidence the Gleichbehandlungsbericht
// is drawn from, so it is an operator capability, not a market role's.

permit(
    principal,
    action == Action::"rebuild-projection",
    resource
) when {
    context.principal_tenant == context.resource_tenant &&
    context.principal_roles.contains("ADMIN")
};

// ── Webhook subscriptions on processd's event outbox — ADMIN only ────────────
//
//   "manage-subscription" — /api/v1/webhooks/** (endpoints, deliveries, replay)
//                           and the `list_webhook_*` MCP tools. An endpoint
//                           receives every de.mako.sperr.* notice, which names the
//                           Marktlokation to be disconnected. Registering one is
//                           an outbound data-export decision, and a test
//                           delivery returns the target's HTTP status, which
//                           makes an unrestricted version of it a network probe.
//                           Both are operator capabilities, not market-role ones.
//   "read-events"         — GET /api/v1/events, the outbox as a feed. It carries
//                           the same events, so it carries the same audience.
//
// Both are checked by the mounted `mako_service::subscriptions` routes.

permit(
    principal,
    action in [Action::"manage-subscription", Action::"read-events"],
    resource
) when {
    context.principal_tenant == context.resource_tenant &&
    context.principal_roles.contains("ADMIN")
};

// ── The Sperr-/Entsperrauftrag queue — NB only ───────────────────────────────
//
//   "read-sperr-order"    — GET the queue, a single order, or /stats, and the
//                           four Sperrauftrag MCP tools. The queue is dispatch
//                           data — which household is to be disconnected, and
//                           where the technician should meet them.
//   "create-sperr-order"  — POST a new order. Schedules a physical visit.
//   "answer-sperr-order"  — PUT .../answer or .../cancellation-answer. Sends the
//                           Lieferant ORDRSP 19116/19117 or 19128/19129: a
//                           confirmation binds the NB to disconnect a household.
//   "execute-sperr-order" — PUT .../execute, .../fail or .../external-ref. Reports the outcome to
//                           the Lieferant as IFTSTA 21039; the message cannot be
//                           taken back, only corrected by another one.
//   "cancel-sperr-order"  — PUT .../cancel. Withdraws an operator's own pending
//                           order; the Lieferant's is refused with an answer.
//
// The NB receives the Sperrauftrag, sends the field team, and reports the
// Auftragsstatus; no other role has a basis for any of it.

permit(
    principal,
    action in [
        Action::"read-sperr-order",
        Action::"create-sperr-order",
        Action::"answer-sperr-order",
        Action::"execute-sperr-order",
        Action::"cancel-sperr-order"
    ],
    resource
) when {
    context.principal_tenant == context.resource_tenant &&
    context.principal_roles.contains("NB")
};

// ── Feldaufträge — NB and MSB ────────────────────────────────────────────────
//
//   "read-feldauftrag"   — GET the orders, one order and the kinds. An order
//                          names an address and how to get in.
//   "create-feldauftrag" — POST an order or PUT .../stornierung on one opened
//                          by hand. Schedules or calls off a physical visit.
//   "report-feldauftrag" — PUT .../planung and POST .../ergebnis: the workforce
//                          tool's half. A failure on a market order is sent to
//                          the ordering party as IFTSTA 21027 / 21025.
//
// The handlers keep the rows to the caller's own Marktrollen, so an NB caller
// never reads the work of the Messstellenbetreiber.

permit(
    principal,
    action in [
        Action::"read-feldauftrag",
        Action::"create-feldauftrag",
        Action::"report-feldauftrag"
    ],
    resource
) when {
    context.principal_tenant == context.resource_tenant &&
    (context.principal_roles.contains("NB") ||
     context.principal_roles.contains("MSB"))
};
