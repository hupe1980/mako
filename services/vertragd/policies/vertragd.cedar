// Cedar ABAC policies for vertragd (retail contract & customer management, LF role)
//
// Context fields:
//   context.principal_tenant  — mako_tenant JWT claim
//   context.principal_roles   — mako_roles JWT claim
//   context.resource_tenant   — this deployment's tenant, passed by the handler
//
// ── Two kinds of principal reach this service ────────────────────────────────
//
// **Operators** — the supplier's own staff and the peer services (`portald`,
// `processd`, `billingd`, `makod`) that call with a service credential. Their
// token carries a market role in `mako_roles`: LF, MSB, ESA, or ADMIN.
//
// **Customers** — an end customer of this supplier, holding a token from the
// portal realm. `portald` forwards that token unchanged to the two routes whose
// answer is *about the token's own subject*, because the question those routes
// answer ("does this identity own this Marktlokation?") can only be asked of a
// proven identity. A customer token carries no market role.
//
// The role test is therefore the split: every action that reads or changes a
// customer's record, contracts or master data requires a market role, so a
// customer token reaches `authenticate-portal-identity` and its own `by-sub`
// lookup and nothing else. **The portal realm must not issue `mako_roles`**; an
// IdP that puts a market role on a customer token makes that customer an
// operator of this service.
//
// ── Actions ─────────────────────────────────────────────────────────────────
//
// Customer-scoped (the caller's own subject is the resource):
//   "authenticate-portal-identity" — GET /api/v1/kunden/authenticate
//   "read-own-portal-identity"     — GET /api/v1/kunden/by-sub/{sub}, sub == token subject
//
// Operator, Kunden:
//   "read-kunde"                   — GET /api/v1/kunden[/{id}], /{id}/person,
//                                    /{id}/portfolio, /by-sub/{sub} for a foreign subject
//   "write-kunde"                  — POST /api/v1/kunden, PUT /{id}, PUT /{id}/person
//   "read-zahlungsinformation"     — GET  /api/v1/kunden/{id}/zahlungsinformation
//   "write-zahlungsinformation"    — PUT  /api/v1/kunden/{id}/zahlungsinformation
//   "read-portal-identitaeten"     — GET  /api/v1/kunden/{id}/identitaeten
//   "manage-portal-identitaeten"   — POST /api/v1/kunden/{id}/identitaeten,
//                                    DELETE /api/v1/kunden/{id}/identitaeten/{sub}
//   "export-kunde"                 — GET  /api/v1/kunden/{id}/export (DSGVO Art. 15/20)
//   "anonymize-kunde"              — POST /api/v1/kunden/{id}/anonymize (DSGVO Art. 17)
//
// Operator, deployment:
//   "read-policy"                  — GET  /api/v1/policy (the operator policy report)
//   "read-config"                  — GET  /admin/einrichtung (the configuration findings)
//
// Operator, Verträge:
//   "read-vertrag"                 — every contract GET, incl. /malo/{id}/produkte,
//                                    /malo/{id}/sect14a,
//                                    billing-candidates, expiring, Kündigungsfrist,
//                                    Preisgarantie
//   "create-vertrag"               — POST /api/v1/kunden/{id}/vertraege and
//                                    …/kuendigung-vorversorger/freigeben
//                                    (LF and ADMIN only)
//   "kuendigen-vertrag"            — POST /api/v1/vertraege/{id}/kuendigen and
//                                    /widerruf-kuendigung
//   "stornieren-vertrag"           — POST /api/v1/vertraege/{id}/stornieren and
//                                    …/kuendigung-vorversorger/zurueckziehen
//                                    (LF and ADMIN only)
//   "tarifwechsel-vertrag"         — POST /api/v1/vertraege/{id}/tarifwechsel[/angebot]
//   "write-preisgarantie"          — PUT  /api/v1/vertraege/{id}/preisgarantie
//   "write-netzentgeltmodule"      — POST /api/v1/malo/{id}/sect14a (§ 14a EnWG module state)
//
// Operator, Rahmenverträge:
//   "read-rahmenvertrag"           — GET  /api/v1/rahmenvertraege[/{id}[/malos]],
//                                    GET /api/v1/kunden/{id}/rahmenvertraege
//   "create-rahmenvertrag"         — POST /api/v1/kunden/{id}/rahmenvertraege
//   "kuendigen-rahmenvertrag"      — POST /api/v1/rahmenvertraege/{id}/kuendigen
//
// Operator, Stammdaten & Betrieb:
//   "read-stammdaten"              — GET  /api/v1/ggv/{id}/betreiber,
//                                    /aggregatorvertraege,
//                                    /messstellenvertraege/{melo}/{msb}
//   "write-stammdaten"             — PUT  of the same three
//   "read-outbound-tasks"          — GET  /api/v1/outbound/dead
//   "retry-outbound-task"          — POST /api/v1/outbound/dead/{id}/retry
//
// Operator, online Vertragsschluss (LF and ADMIN only — the supplier's own
// sales channel, not a metering role's):
//   "bestellen"                    — POST /api/v1/bestellungen
//   "annehmen-bestellung"          — POST /api/v1/bestellungen/{id}/annehmen, /ablehnen
//   "read-bestellung"              — GET  /api/v1/bestellungen/{id}/nachweis
//   "widerrufen"                   — POST /api/v1/vertraege/{id}/widerruf,
//                                    POST /api/v1/bestellungen/{id}/widerruf
//   "pflegen-rechtsdokument"       — PUT  /api/v1/rechtsdokumente/{art}
//   "read-rechtsdokument"          — GET  /api/v1/rechtsdokumente/{sha256}
//
// Operator, webhooks (checked by the shared subscription module):
//   "manage-subscription"          — /api/v1/webhooks/endpoints/** (endpoints,
//                                    secrets, deliveries, replay) and the MCP
//                                    tools list_webhook_endpoints/_deliveries
//   "read-events"                  — GET /api/v1/events (the outbox as a feed)
//
// Operator, MCP:
//   "use-mcp"                      — the whole `/mcp` surface, gated once by the
//                                    shared `McpAuth` middleware rather than per
//                                    tool. It is read-only by construction, but
//                                    it reads customer profiles and bank details
//                                    across the tenant, so it is an operator's.
//
// The two inbound webhooks (`POST /api/v1/events`, `POST /api/v1/webhooks/angebot`)
// are authenticated by the `inbound_secret` HMAC and carry no token, so they
// carry no Cedar action.

// ── Customer-scoped ──────────────────────────────────────────────────────────
// Both answers are about the token's own subject: `authenticate` reads the sub
// off the verified token and asks whether that customer owns the Marktlokation
// named in the query; the `by-sub` route is admitted here only when the handler
// has established that the requested subject *is* the caller's. Neither can be
// pointed at another customer, so neither needs a role.
permit(
    principal,
    action in [
        Action::"authenticate-portal-identity",
        Action::"read-own-portal-identity"
    ],
    resource
) when {
    context.principal_tenant == context.resource_tenant
};

// ── Operator reads ───────────────────────────────────────────────────────────
// A customer's profile, their bank details, who holds portal logins on their
// account, their contracts and the operator's own master data. Every one of
// them is a read *across* customers, so it is the operator's, not a customer's.
permit(
    principal,
    action in [
        Action::"read-kunde",
        Action::"read-zahlungsinformation",
        Action::"read-portal-identitaeten",
        Action::"read-vertrag",
        Action::"read-rahmenvertrag",
        Action::"read-stammdaten",
        Action::"read-outbound-tasks",
        Action::"use-mcp",
        Action::"read-policy",
        Action::"read-config"
    ],
    resource
) when {
    context.principal_tenant == context.resource_tenant &&
    (context.principal_roles.contains("LF") ||
     context.principal_roles.contains("MSB") ||
     context.principal_roles.contains("ESA") ||
     context.principal_roles.contains("ADMIN"))
};

// ── Operator writes ──────────────────────────────────────────────────────────
// Creating and terminating supply, changing a tariff under § 41 Abs. 5 EnWG,
// granting portal access to a customer's account, storing an IBAN a direct
// debit will be drawn against, and erasing a data subject under DSGVO Art. 17.
// All of them act on a customer's record; none of them is ever a customer's own
// act, which is why the portal calls them with a service credential or not at
// all.
permit(
    principal,
    action in [
        Action::"write-kunde",
        Action::"write-zahlungsinformation",
        Action::"manage-portal-identitaeten",
        Action::"export-kunde",
        Action::"anonymize-kunde",
        Action::"kuendigen-vertrag",
        Action::"tarifwechsel-vertrag",
        Action::"write-preisgarantie",
        Action::"write-netzentgeltmodule",
        Action::"create-rahmenvertrag",
        Action::"kuendigen-rahmenvertrag",
        Action::"write-stammdaten",
        Action::"retry-outbound-task"
    ],
    resource
) when {
    context.principal_tenant == context.resource_tenant &&
    (context.principal_roles.contains("LF") ||
     context.principal_roles.contains("MSB") ||
     context.principal_roles.contains("ESA") ||
     context.principal_roles.contains("ADMIN"))
};

// ── Lieferbeginn ─────────────────────────────────────────────────────────────
// Creating a supply contract and releasing an Anmeldung a refused Kündigung
// holds; ending a supply contract before supply began and withdrawing such a
// component. The contract is the Lieferant's — every component carries its
// MP-ID — and its creation queues the Lieferant's own market messages: the
// Anmeldung (55001 / 44001) and the Kündigung beim Vorversorger (55016 /
// 44016). The Stornierung ends that Lieferbeginn and the online order the
// contract came from (`order@1` `cancelled`), which only the Lieferant may
// take or read. So both are the Lieferant's alone: an MSB or ESA credential
// neither starts nor cancels a supply contract.
permit(
    principal,
    action in [Action::"create-vertrag", Action::"stornieren-vertrag"],
    resource
) when {
    context.principal_tenant == context.resource_tenant &&
    (context.principal_roles.contains("LF") ||
     context.principal_roles.contains("ADMIN"))
};

// ── Online Vertragsschluss ───────────────────────────────────────────────────
// Taking an order, deciding it, recording a consumer's Widerruf and the legal
// documents an order cites. The Lieferant's own business: an MSB or ESA
// credential concludes no supply contract. The consumer's Widerruf reaches
// this route through `portald` with a service credential, never with the
// customer's own token.
permit(
    principal,
    action in [
        Action::"bestellen",
        Action::"annehmen-bestellung",
        Action::"read-bestellung",
        Action::"widerrufen",
        Action::"pflegen-rechtsdokument",
        Action::"read-rechtsdokument"
    ],
    resource
) when {
    context.principal_tenant == context.resource_tenant &&
    (context.principal_roles.contains("LF") ||
     context.principal_roles.contains("ADMIN"))
};

// ── Webhook subscriptions ────────────────────────────────────────────────────
// A webhook endpoint receives every `de.mako.vertrag.*` event that matches it — a
// customer's contract, Kündigung and § 41 Abs. 5 EnWG notice included — so
// registering one is an outbound data-export decision, and its test delivery
// reports the target's HTTP status. The supplier's own decision: an MSB or
// ESA credential exports no supply contract.
permit(
    principal,
    action in [
        Action::"manage-subscription",
        Action::"read-events"
    ],
    resource
) when {
    context.principal_tenant == context.resource_tenant &&
    (context.principal_roles.contains("LF") ||
     context.principal_roles.contains("ADMIN"))
};

// ── On a finer operator split, and why it is not here ────────────────────────
// A stricter design would separate the DSGVO Art. 17 erasure and the IBAN write
// from ordinary contract work, so a service credential that creates contracts
// cannot also destroy a customer record. That needs a job-function axis, and
// `mako_roles` carries **market** roles only: no IdP in this platform issues a
// DATENSCHUTZ or BUCHHALTUNG role, and a policy naming one would deny every
// caller. `anonymization_log` records who erased what and why, and
// `preisgarantie_override_log` who bypassed a price lock, so those acts are
// attributable where they are not separately authorised.

// Linking an existing sector case is an explicit operator decision.
permit(
    principal,
    action == Action::"reconcile-suspension",
    resource
) when {
    context.principal_tenant == context.resource_tenant &&
    context.principal_roles.contains("ADMIN")
};
