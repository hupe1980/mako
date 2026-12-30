// marktd authorization policies — FV2025-10-01+
//
// Principal attributes (from JWT):
//   context.principal_tenant  — `mako_tenant` custom claim (operator MP-ID)
//   context.principal_roles   — `mako_roles` custom claim (["NB", "LF", ...])
//
// Resource attribute:
//   context.resource_tenant   — owning tenant passed by the handler
//                                (= `[markt] tenant` for this instance)
//
// Every rule asks for a role: a token without one is a customer's.
//
// Isolation model:
//   A token issued by the IDP carries `mako_tenant = "<operator-MP-ID>"`.
//   The running marktd instance is configured with the same MP-ID in `tenant`.
//   Access is permitted only when the two match. This prevents cross-tenant
//   data leakage even if a valid token for another tenant reaches this instance.
//
// Completeness:
//   Cedar is default-deny, so an action string that appears in a handler but in
//   no policy below makes that endpoint permanently return 403. The
//   `cedar_action_coverage` guard test pins both directions — every action
//   checked in code is permitted here, and every action permitted here is
//   checked somewhere in code.
//
// Role model:
//   Reads are open to any role of the tenant.
//   Writes to *counterparty-facing authority data* — price sheets, grid and
//   balancing topology, the §36 Grundversorger Feststellung, the §42 Energiemix
//   — require the NB role, because the NB is the party the regulation makes
//   responsible for publishing them.
//   Writes that shape *this deployment's own behaviour* — webhook subscriptions,
//   the dead-letter queue — require the ADMIN role: a subscription is an
//   outbound data-export channel for every event this hub emits, so it is an
//   operator-level capability rather than a market-role one.

// ── Read access — any role, same tenant ──────────────────────────────────────

permit(
    principal,
    action in [
        Action::"read-malo",
        Action::"read-melo",
        Action::"read-nb-contract",
        Action::"read-partner",
        Action::"read-preisblatt",
        Action::"read-versorgungsstatus",
        Action::"read-nelo",
        Action::"read-tranche",
        Action::"read-malo-grid",
        Action::"read-device",
        Action::"read-sr",
        Action::"read-sharing-eligibility",
        Action::"read-netzzugang",
        Action::"read-netzanschluss",
        Action::"read-msb-rv",
        Action::"read-melo-msb",
        Action::"read-bilanzierung",
        Action::"read-mabis-zp",
        Action::"read-zuordnungsermaechtigung",
        Action::"read-grundversorger",
        Action::"read-energiemix",
        Action::"read-lokationszuordnung",
        Action::"read-pricat",
        Action::"read-mmma-preis",
        Action::"read-referenzreihen",
        Action::"read-utilmd-stammdaten",
        Action::"use-mcp",
        Action::"read-policy",
        Action::"read-config"
    ],
    resource
) when {
    context.principal_tenant == context.resource_tenant &&
    !context.principal_roles.isEmpty()
};

// ── Write access — any role, same tenant ─────────────────────────────────────

permit(
    principal,
    action in [
        Action::"write-malo",
        Action::"write-melo",
        Action::"write-nb-contract",
        Action::"write-partner",
        Action::"write-versorgungsstatus",
        Action::"write-device",
        Action::"write-sr",
        Action::"write-netzzugang",
        Action::"write-msb-rv",
        Action::"write-melo-msb",
        Action::"write-bilanzierung",
        Action::"write-mabis-zp",
        Action::"write-lokationszuordnung"
    ],
    resource
) when {
    context.principal_tenant == context.resource_tenant &&
    !context.principal_roles.isEmpty()
};

// ── NB-authority writes — NB role required ───────────────────────────────────
//
// Each of these is data the Netzbetreiber publishes to counterparties and that
// another service then treats as authoritative:
//
//   write-preisblatt     PreisblattNetznutzung / -Messung / -KA / -Dienstleistung
//                        / -Hardware — the tariff basis invoic-checker validates
//                        INVOIC plausibility against. The Netznutzung sheet is
//                        published under § 20 Abs. 1 EnWG; the Messung sheets
//                        are bounded by the § 30 MsbG Preisobergrenzen.
//   write-nelo           Netz-Element-Lokationen for Redispatch 2.0.
//   write-tranche        GPKE Teil 4 „Daten der Tranche" balancing topology.
//   write-malo-grid      NB grid topology feeding processd's Anmeldung STP.
//   write-grundversorger §36 Abs. 2 EnWG Feststellung — addresses the UTILMD
//                        55013/44013 EoG Zuordnung, so a wrong value routes the
//                        statutory fallback supply to the wrong supplier.
//   write-energiemix     §42 EnWG grid-area Energiemix — LFs disclose the
//                        Reststrommix from it.
//   write-netznutzungsdaten  the NB's Netznutzungsdaten of a Marktlokation —
//                        what an Anmeldung EoG 55013/44013 transmits as the
//                        Gruppenzuordnung, Betriebszustand, Termine and
//                        Gemeinderabatt of the Marktlokation, and its
//                        Lokationsbündel-Angaben — what a Geschäftsdatenanfrage
//                        answer 55035/55095/55060 states beside the bündel.
//   write-netzanschluss  Netzanschlussbegehren and the answers the NB owes on
//                        them (§ 17d EnWG, §§ 8, 8b EEG).
//   write-mmma-preis     MMMA Gas / MMM Strom settlement prices used by
//                        netzbilanzd's MMM billing and invoicd's check 6.

permit(
    principal,
    action in [
        Action::"write-preisblatt",
        Action::"write-nelo",
        Action::"write-tranche",
        Action::"write-malo-grid",
        Action::"write-grundversorger",
        Action::"write-energiemix",
        Action::"write-mmma-preis",
        Action::"write-netznutzungsdaten",
        Action::"write-netzanschluss"
    ],
    resource
) when {
    context.principal_tenant == context.resource_tenant &&
    context.principal_roles.contains("NB")
};

// ── ESA consent registry — MSB or ESA role ───────────────────────────────────
//
// §49 Abs. 2 Nr. 9 MsbG. The registry records the existence and lifecycle of an
// Anschlussnutzer's consent, and a revocation fires the ORDERS 17008
// Abbestellung at makod. Only the two parties to that relationship — the MSB
// that holds the metering point and the ESA the consent authorises — may read
// or change it; an unrelated LF has no lawful interest in it.

permit(
    principal,
    action in [Action::"read-einwilligung", Action::"write-einwilligung"],
    resource
) when {
    context.principal_tenant == context.resource_tenant &&
    (context.principal_roles.contains("MSB") ||
     context.principal_roles.contains("ESA"))
};

// ── Operator-level capabilities — ADMIN role ─────────────────────────────────
//
// manage-subscription — a webhook endpoint receives *every* event this hub
//   emits that matches its filter, including MaLo/MeLo master data and
//   VersorgungsStatus transitions. Registering one is an outbound data-export
//   decision, and a test delivery returns the target's HTTP status, which makes
//   an unrestricted version of it a network probe. Replaying a delivery
//   re-emits a market event. Operator capabilities, not market-role ones.
// read-events — `GET /api/v1/events`, the outbox as a feed: every event this
//   hub emitted within the retention window.
// import-referenzreihen — a published figure (the KAV Grenzpreis basis, an EEG
//   Marktwert, the day-ahead price) every billing reads; a wrong one misprices
//   every unit of its period, and the operator loads it under the publisher's
//   licence, which is an operator decision rather than a market-role one.

permit(
    principal,
    action in [
        Action::"manage-subscription",
        Action::"read-events",
        Action::"import-referenzreihen"
    ],
    resource
) when {
    context.principal_tenant == context.resource_tenant &&
    context.principal_roles.contains("ADMIN")
};
