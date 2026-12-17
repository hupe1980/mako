# agentd

`agentd` is mako's agent plane: declarative specialists that read mako's
services over MCP to analyse, check compliance and triage deadlines, for the
LF, NB and MSB arms. Each specialist is a manifest run by
[agentplane](https://github.com/hupe1980/agentplane), which journals every
model and tool call before it happens, so a run survives a crash and replays
for audit. Specialists are advisory: they file worklist rows and proposals;
`makod` alone dispatches market commands. The Desk identifies the read-only AI
assistant before the first question and marks generated answers.

| | |
|---|---|
| **Port** | 9580 (`deploy/ports.toml`) |
| **Database** | the journal — `redb` (single instance) or PostgreSQL (`[journal]`) |
| **MCP** | client only: mako's MCP servers publish 54 step-by-step prompts across 11 servers |
| **Specialists** | 30 manifests in [`agents/`](agents/) — 28 `tool-calling`, 2 model-free coded skills |
| **Grants** | 157 grants across 30 manifests, all read-only. At startup each remote tool must appear once with `readOnlyHint: true` and `_meta.x-mcp.level = read`. A conflicting `reviewed_authority` blocks startup. |
| **Answers** | All 30 specialists declare a closed `output.schema` |
| **Emits** | `de.mako.agent.decision.made` to `audit_webhook_url` |
| **Consumes** | CloudEvents at `POST /webhook`, routed by each specialist's subscription |
| **Depends on** | the MCP servers in `[mcp_servers]`; a model provider |

For invoice review, use billingd’s deterministic findings. Request a German
explanation from `billing-anomaly-agent` with `record_id` and an optional
one-based `position_number`. It has no event subscription or approval authority.

## Run

```bash
just dev    # the whole estate, agentd on deploy/demo/agentd.toml, seeded
AGENTD_CONFIG=deploy/demo/agentd.toml cargo run -p agentd -- --check-config
```

## API

| Route | Purpose |
|---|---|
| `POST /webhook` | Signed CloudEvent ingest. The delivery ID must equal the event ID. |
| `POST /api/v1/runs` | start a run (`Idempotency-Key`) |
| `GET /api/v1/runs/{run}/antwort` · `/schritte` | the checked answer; its reads as Server-Sent Events |
| `POST /api/v1/runs/{run}/stopp` · `/bewertung` | stop a run; record a person's verdict |
| `GET /api/v1/hinweise`, `/api/v1/vorschlaege` | the Desk's worklist rows and waiting proposals, each with its Prüfvermerk (processd `rehearse_decision`, makod `rehearse_command`) |
| `GET /api/v1/agents`, `/api/v1/agents/catalog` | what runs here, for the Desk's Beipackzettel |
| `POST /api/v1/erasure` | erase a closed case or forget one memory subject |
| `/api/v1/oversight/*` | agentplane's worklist, runs, cases and four-eyes decisions (with `[oidc]`) |

For erasure, send a nonblank `reason` and one `target` containing either
`case_id` or `memory_subject`. A hold blocks erasure. Finish all runs and
close the case before requesting key destruction. Verify occupancy separately
when a memory subject identifies a delivery point.

`GET /api/v1/openapi.json` serves the OpenAPI 3.1 document of agentd's own
`/api/v1` routes, committed as [`openapi.json`](openapi.json). The
`/api/v1/oversight/*` surface is agentplane's and is described by
[agentplane's own document](https://hupe1980.github.io/agentplane/openapi.json),
its paths relative to that mount.

## Configuration

For a local Responses server, set `backend = "openai"` and
`api_base = "http://localhost:8000/v1"` on the provider named in the manifest.
Omit `api_key` for keyless access. A gateway can use `api_key = "env:GATEWAY_KEY"`.
The default OpenAI endpoint requires a key.

`[policy]`: [`agent_posture`](https://hupe1980.github.io/mako/docs/services/agentd/#policy-agent-posture).
A production config needs `[oidc]`, `[keyring]` (Vault transit), the HMAC
secrets and every granted server in `[mcp_servers]`; the example below is
parsed and validated by `config::tests::the_readme_example_config_parses`.

```toml
# agentd.toml
# Every top-level key before the first [table]: TOML binds a bare key to the latest header, and every config type denies unknown fields.
tenant           = "stadtwerke-musterstadt"
public_base_url  = "https://agentd.internal:9580"   # what an A2A card advertises
sweep_interval_secs  = 60

mcp_api_key         = "env:AGENTD_MCP_API_KEY"
inbound_hmac_secret = "env:AGENTD_INBOUND_HMAC_SECRET"

audit_webhook_url = "https://erp.example/hooks/agent-decisions"
audit_hmac_secret = "env:AGENTD_AUDIT_HMAC"

[quota]

[journal]
backend = "redb"
path    = "/var/lib/agentd/journal.redb"

[providers.anthropic]
backend = "anthropic"
api_key = "env:ANTHROPIC_API_KEY"

[bundled_agents]
enable_all = true

[oidc]
issuer   = "https://keycloak:8080/realms/mako"
audience = "agentd"

[keyring]
required = true
[keyring.vault]
address = "https://vault.internal:8200"
mount   = "transit"
token   = "env:VAULT_TOKEN"

[policy]

[quellen]
# The passage index `cargo xtask index-sources` builds; quote_source and find_source read it.
index = "/var/lib/agentd/quellen-index.json"

[mcp_servers]
makod       = "http://makod:8080/mcp"
marktd      = "http://marktd:8180/mcp"
processd    = "http://processd:8580/mcp"
billingd    = "http://billingd:9280/mcp"
invoicd     = "http://invoicd:8280/mcp"
accountingd = "http://accountingd:9380/mcp"
edmd        = "http://edmd:8380/mcp"
einsd       = "http://einsd:9180/mcp"
netzbilanzd = "http://netzbilanzd:8680/mcp"
productd    = "http://productd:9080/mcp"
vertragd    = "http://vertragd:9780/mcp"
```

The [operator guide](https://hupe1980.github.io/mako/docs/services/agentd/)
covers the specialists and their subscriptions, role builds, oversight, the
trust boundary, erasure, the journal's evidence chain and the full
configuration reference.
