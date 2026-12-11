// Conservative MaKo authorization policy — least-privilege baseline.
//
// This file is NOT loaded automatically.  Enable it by passing BOTH
//
//   --cedar-policy-dir <dir>      (this file, or a symlink, lives in <dir>)
//   (the default — the built-in permit-all baseline is opt-in)
//
// Both are required.  `default.cedar` is compiled into the binary and its
// catch-all `permit(principal is MaKo::Principal, action, resource)` is part of
// the policy set unless the second flag omits it.  A Cedar request is allowed
// when *any* permit matches and no forbid does, so with the baseline present
// every grant below is redundant and every principal not named here still has
// full access — the restriction this file describes would not exist.
//
// Design intent
// ─────────────
// The default.cedar "permit all authenticated principals" policy is suitable
// for development and single-tenant deployments where all API keys are trusted
// equally.  In production, a leaked or compromised key should not grant
// full admin access.  Run without `--cedar-permit-all` and this file
// becomes the entire policy set: four named role grants, each covering only
// the actions needed for that role, and nothing else reaches an allow.
//
// Roles (add further specialised principals as needed)
// ─────────────────────────────────────────────────────
//   erp-operator    — full ERP integration: submit and rehearse commands + read/write MaLo
//   edifact-ingest  — AS4 gateway: ingest EDIFACT messages only
//   admin-readonly  — read-only admin: MaLo stats + partner list
//   mcp-agent       — LLM / MCP access: submit commands + MaLo read + MCP tools
//
// MCP tools evaluate the same per-resource actions as their REST equivalents,
// so `UseMcp` alone reaches the endpoint and nothing else.  The `mcp-agent`
// grants below are therefore exactly its reach through an agent: commands,
// MaLo reads and process reads — and deliberately *not* the partner directory,
// which needs AdminPartnerRead.
//
// Tenancy
// ───────
// All permits are implicitly scoped to the tenant configured for this makod
// instance.  Cross-tenant access is never permitted because the resource
// `tenant` attribute always equals the instance-level tenant ID and the
// Cedar context `tenant` field is validated server-side.
//
// Usage
// ─────
// Copy this file into your policy directory, then add/remove `principal ==`
// clauses to match the key names configured in `[http] auth_keys` (or
// `--auth-key NAME=TOKEN`).  Use the action groups defined in mako.cedarschema
// (AdminMalo, AdminPartner) to grant multiple related actions in a single
// permit statement.
//
// IMPORTANT: do NOT add `permit(principal is MaKo::Principal, action, resource)`
// (the default.cedar catch-all) alongside this file, and do not drop
// `--cedar-permit-all` — either one restores the catch-all and defeats
// this baseline entirely.

// ── erp-operator: submit workflow commands + full MaLo admin ─────────────────
permit(
  principal == MaKo::Principal::"erp-operator",
  action    == MaKo::Action::"SubmitCommand",
  resource  is MaKo::Command
);

permit(
  principal == MaKo::Principal::"erp-operator",
  action    in MaKo::Action::"AdminMalo",
  resource  is MaKo::AdminMaloRecord
);

permit(
  principal == MaKo::Principal::"erp-operator",
  action    in MaKo::Action::"AdminPartner",
  resource  is MaKo::AdminPartnerRecord
);

// ── erp-operator: rehearse a command before go-live — the door up to its
// pre-send check, nothing written (`POST /api/v1/probe/{command}`). Setup is
// the operator administrator's, so the grant sits with the principal that
// already administers the MaLo cache and the partner directory.
permit(
  principal == MaKo::Principal::"erp-operator",
  action    == MaKo::Action::"RehearseCommand",
  resource  is MaKo::Command
);

// ── edifact-ingest: EDIFACT ingest only (AS4 gateway service account) ─────────
permit(
  principal == MaKo::Principal::"edifact-ingest",
  action    == MaKo::Action::"IngestEdifact",
  resource  is MaKo::EdifactIngest
);

// ── admin-readonly: read MaLo stats + list partners (monitoring / BI) ─────────
permit(
  principal == MaKo::Principal::"admin-readonly",
  action    == MaKo::Action::"AdminMaloStats",
  resource  is MaKo::AdminMaloRecord
);

permit(
  principal == MaKo::Principal::"admin-readonly",
  action    == MaKo::Action::"AdminPartnerRead",
  resource  is MaKo::AdminPartnerRecord
);

permit(
  principal == MaKo::Principal::"admin-readonly",
  action    == MaKo::Action::"ReadMetrics",
  resource  is MaKo::MetricsEndpoint
);

// ── mcp-agent: LLM / MCP assistant (read MaLo + submit commands + MCP tools) ──
permit(
  principal == MaKo::Principal::"mcp-agent",
  action    == MaKo::Action::"UseMcp",
  resource  is MaKo::McpEndpoint
);

permit(
  principal == MaKo::Principal::"mcp-agent",
  action    == MaKo::Action::"SubmitCommand",
  resource  is MaKo::Command
);

permit(
  principal == MaKo::Principal::"mcp-agent",
  action    == MaKo::Action::"AdminMaloRead",
  resource  is MaKo::AdminMaloRecord
);

// ── Rechnung reads: ERP integration and read-only operators ───────────────────
permit(
  principal == MaKo::Principal::"erp-operator",
  action    == MaKo::Action::"ReadRechnung",
  resource  is MaKo::RechnungEndpoint
);

permit(
  principal == MaKo::Principal::"admin-readonly",
  action    == MaKo::Action::"ReadRechnung",
  resource  is MaKo::RechnungEndpoint
);

// ── Einrichtung: the configuration findings, the deployment checklist and the
// policy report (`GET /admin/einrichtung[/deployment]`, `GET /api/v1/policy`).
// Read-only; setup is the operator administrator's, and monitoring reads it.
permit(
  principal == MaKo::Principal::"erp-operator",
  action    == MaKo::Action::"AdminEinrichtung",
  resource  is MaKo::EinrichtungEndpoint
);

permit(
  principal == MaKo::Principal::"admin-readonly",
  action    == MaKo::Action::"AdminEinrichtung",
  resource  is MaKo::EinrichtungEndpoint
);

// ── Format impact: which of the operator's own messages a candidate
// Formatversion would refuse (`GET /api/v1/format-candidates/{fv}/impact`, MCP
// `get_format_impact`). Read-only; it lists exchanged messages, so the same
// principals as the Rechnung read.
permit(
  principal == MaKo::Principal::"erp-operator",
  action    == MaKo::Action::"ReadFormatImpact",
  resource  is MaKo::FormatImpactEndpoint
);

permit(
  principal == MaKo::Principal::"admin-readonly",
  action    == MaKo::Action::"ReadFormatImpact",
  resource  is MaKo::FormatImpactEndpoint
);

// ── Migrations: a deliberate operator action, granted to no standing principal.
// Grant MaKo::Action::"AdminMigrations" to a dedicated break-glass principal
// in your site policy for the FV-cutover window, then remove it.

// ── Process reads per Marktrolle — the access policy of § 6a Abs. 1 EnWG ──────
// The context carries the Marktrolle the process acts in (`rolle`: NB, LF,
// MSB, …; "" when unknown) and its workflow name. A workflow such as
// `gpke-eog` or `gpke-abrechnung` runs on both sides, so a deployment that is
// NB and LF at once scopes its people by role:
//
//   permit(principal == MaKo::Principal::"lf-sachbearbeitung",
//          action == MaKo::Action::"ReadProcess", resource)
//   when { context.rolle == "LF" };
//
// This governs `get_process`, `get_process_history` and
// `list_overdue_deadlines`. A process whose role is unknown matches no such
// rule.
permit(
  principal == MaKo::Principal::"mcp-agent",
  action    == MaKo::Action::"ReadProcess",
  resource  is MaKo::ProcessRecord
);

permit(
  principal == MaKo::Principal::"admin-readonly",
  action    == MaKo::Action::"ReadProcess",
  resource  is MaKo::ProcessRecord
);

// ── API-Webdienste (:8090): a dedicated client principal ──────────────────────
permit(
  principal == MaKo::Principal::"api-webdienste-client",
  action    == MaKo::Action::"UseWebdienste",
  resource  is MaKo::WebdiensteEndpoint
);

permit(
  principal == MaKo::Principal::"erp-operator",
  action == MaKo::Action::"ManageDevClock",
  resource is MaKo::DevClock
);

permit(
  principal == MaKo::Principal::"erp-operator",
  action == MaKo::Action::"ReadMarketMessage",
  resource is MaKo::MarketMessage
);
