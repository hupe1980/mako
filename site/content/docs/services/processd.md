+++
title = "processd Operator Guide"
description = "Find a MaKo transaction by document number, check who owes the next reply and track deadlines in processd through REST, MCP and mako Desk."
weight = 23
+++
`processd` is the **process decision engine**. It receives the market messages
its operator must answer, walks the published
[EBD](@/docs/architecture/domain-model.md#ebd-entscheidungsbaumdiagramm)
(Entscheidungsbaum) for the message's
[PID](@/docs/architecture/domain-model.md#prufidentifikator-pid), dispatches the
answer through [`makod`](@/docs/services/makod.md) before the
[Frist](@/docs/architecture/domain-model.md#frist-and-werktag), and queues
whatever the tree cannot decide for an operator. Beside the decisions it keeps
the [process read model](#process-read-model) — one row per process, its
Antwortfrist, the per-PID KPIs and the § 7a Abs. 5 EnWG Gleichbehandlung
evidence — and, in an NB build, the
[Sperr-/Entsperrauftrag queue](#sperr-entsperrauftrag-queue-nb-role). Other work
on site leaves an NB or MSB build as a [Feldauftrag](#feldauftraege). Terms are defined in the
[glossary](@/docs/architecture/domain-model.md#glossary); which PID belongs to
which process is the [process map](@/docs/reference/processes.md).

```mermaid
graph TB
    marktd["marktd :8180<br/>fan-out"]
    processd["processd :8580<br/>(this service)"]
    makod["makod :8080"]
    pg["PostgreSQL<br/>anmeldung_decisions · abmeldeanfragen<br/>approval_queue · eog_activations<br/>neuanlage_faelle · process_projections<br/>sperr_orders · feldauftraege"]

    marktd -->|"de.mako.engine.* · de.mako.markt.versorgung.*<br/>HMAC POST /webhook"| processd

    subgraph OBS ["process read model (every build)"]
        PROJ["obs::project<br/>process_projections · KPIs<br/>§ 7a Abs. 5 EnWG evidence"]
        PROJ --> pg
    end
    processd --> OBS
    OBS -->|"de.mako.obs.deadline.approaching<br/>de.mako.obs.stp.parity.alert"| marktd

    subgraph NB ["NB module (--features nb-only)"]
        NC["mako-pruefung<br/>NB: E_0622 · E_0623 · E_0607 · E_0608 · G_0011 · G_0007<br/>LF: E_0609 · E_0624 · E_0614 · E_0615<br/>STP target ≥ 95%"]
        EOG["EoG gap closure<br/>§36/§38 EnWG · §38 timer"]
        SPERR["Sperrauftrag queue<br/>field visits and outcomes"]
        NC --> pg
        EOG --> pg
        SPERR --> pg
    end

    subgraph LF ["LF module (--features lf-only)"]
        LFA["LF answers · Strom 55007 / 55010 / 55013 / 55016 / 55607<br/>Gas 44007 / 44010 / 44013 / 44016"]
        LFA --> pg
    end

    processd --> NB
    processd --> LF
    NB -->|"gpke.lieferbeginn.*<br/>gpke.lieferende.*<br/>gpke.eog.anmelden<br/>POST /api/v1/commands"| makod
    LF -->|"gpke.nb-lieferende.bestaetigen/ablehnen<br/>geli.lieferbeginn.anmelden<br/>POST /api/v1/commands"| makod
    NB & LF -->|"GET /api/v1/versorgung<br/>GET /api/v1/malos/{id}/grid"| marktd
```

---

## Isolated shadow review

Run one review installation for a tenant, a Strom NB and a closed capture window. Give it its own database. The service imports a locally produced cohort and serves review operations. Its startup bypasses the live clients, inbound webhook, decision queues and dispatch workers. The incumbent retains custody of all market sends.

1. Run the capture rehearsal with the matching `makod` on `PATH`. Save the review on the trusted host. The fixture below is synthetic. A private capture requires the operator’s own MP-ID and independently obtained facts and expectations.
2. Pin the resulting file digest, scope and generation in `processd.toml`. Supply the operator’s OIDC issuer, audience and explicitly appointed subjects. Start with generation 1. Restarting the same generation accepts the identical file. Install changed evidence under a greater generation.
3. Route the Desk’s `/svc/processd/` to this installation and set `"shadowReview": true` in the Desk's `/config.json`. Wear the NB role and open **System → Schattenbetrieb**. Select an occurrence to see the expected and captured business fields, Prüfschritt and the request and reply digests. Enter opens the detail, Escape returns focus to the row.
4. To accept an incumbent error, enter a reason and a local archive reference. A separately appointed resolver confirms the decision. A corrected mako answer requires a recheck against the same request and independent expectation. A stale decision receives HTTP 412. Reload before deciding on the current evidence.

```sh
umask 077
capture=makotest/tests/fixtures/shadow
workspace=$(mktemp -d)
makotest shadow rehearse --journal "$capture/journal.json" \
  --inventory "$capture/inventory.json" --mirror-root "$capture/mirror" \
  --coverage "$capture/reports/complete.json" --case "$capture/case.json" \
  --expected "$capture/expected.json" --makod-workspace "$workspace" \
  --emit review --review-nb 9900357000003 > review.json
# 0 = agreement or empty, 1 = difference with evidence, 2 = unavailable
shasum -a 256 review.json
jq -r .scope_fingerprint "$capture/reports/complete.json"
```

```toml
[http]
addr = "127.0.0.1:8580"
[database]
url = "env:REVIEW_DATABASE_URL"
[identity]
tenant = "stadtwerke-musterstadt"
nb_mp_ids = ["9900357000003"]
verbundene_lieferanten = []
[oidc]
issuer = "https://issuer.example.org"
audience = "processd-review"
[shadow_review]
file = "/srv/review/review.json"
sha256 = "<file SHA-256>"
scope = "<scope_fingerprint from the independent coverage report>"
generation = 1
required_werktage = 5
readers = ["nb-reviewer", "nb-resolver"]
resolvers = ["nb-resolver"]
```

Read the same cohort through `GET /api/v1/shadow/review` or `get_shadow_review` on `/mcp`. Both require a signed token for the installation's tenant, role NB and a listed subject. Only REST exposes the resolution command. The checked-in fixture yields **1 of 2 assessed, 2 without receipt timing and 0 complete Werktage**. An empty interval has zero candidates. A positive readiness result requires both traffic directions, sufficient whole Werktage, every comparison and timing observation, and no open finding. The operator decides about cutover.

## Role isolation

Feature flags select which decision paths compile in, so a deployment carries
only the answers its Marktrolle gives and an `nb-only` binary cannot answer as
an LF:

```toml
[features]
role-lf-strom  = ["mako-pruefung/role-lf"]  # LF answers 55007/55010/55013/55016/55607
role-lf-gas    = ["mako-pruefung/role-lf"]  # LF Gas 44007 / 44010 / 44013 / 44016
role-nb-strom  = ["mako-pruefung/role-nb"]  # GPKE STP (55001, 55077, 55004, 55600/55601), EoG closure
role-nb-gas    = ["mako-pruefung/role-nb"]  # GeLi Gas An-/Abmeldung STP (44001, 44004)
role-msb       = ["mako-pruefung/role-msb"]   # commercial QUOTES, §14a ORDRSP, MSB-answered MSB-Wechsel,
                                             # ESA Wertebestellung (35003/17007/17008/39002)

lf-only    = ["role-lf-strom", "role-lf-gas"]
nb-only    = ["role-nb-strom", "role-nb-gas"]
msb-only   = ["role-msb"]
integrated = ["role-lf-strom", "role-lf-gas", "role-nb-strom", "role-nb-gas", "role-msb"]
```

The NB queue routes stay mounted in a build without an NB role, so the Cedar
decision is still the first answer; past it they answer `501 Not Implemented` —
the build does not serve them, and a retry against it cannot succeed.

The flags gate handlers, not linked code: `mako-gpke`, `mako-geli-gas` and
`mako-wim` are unconditional dependencies. A role build cannot answer as a role
it was not built for; the §§ 6a/7/7a EnWG separation is a matter of the legal
entity and of access control, not of the binary.

PID 55016 „Kündigung" is an LF process: LFN → LFA, answered 55017/55018 under
`E_0614` (*Anwendungsübersicht der Prüfidentifikatoren 4.0*, lfd. Nr. 20030).

---

## Routes and authorization

Every REST route takes the `Claims` extractor and evaluates one
[Cedar](https://cedarpolicy.com) action against
`services/processd/policies/processd.cedar`. There is no global auth
middleware; `tests/it/authorization_guard.rs` checks every mounted route for a
`Claims` extractor and an authorization call, and holds the action sets of code
and policy to each other in both directions.

| Route | Cedar action | Granted to |
|---|---|---|
| `POST /webhook` | — (marktd HMAC signature + timestamp) | marktd |
| `GET /api/v1/decisions` | `read-decisions` | any caller of the tenant |
| `GET /api/v1/queue` | `read-queue` | any caller of the tenant |
| `GET /api/v1/klaerfaelle` · `/{id}` | `read-case` | `NB`, `LF`, `MSB` or `ADMIN`; cases kept to the caller's Marktrollen |
| `POST /api/v1/klaerfaelle/{id}/assign` · `/resolve` | `assign-case` · `resolve-case` | `NB`, `LF`, `MSB` or `ADMIN` |
| `POST /api/v1/klaerfaelle/{id}/dispatch` | `dispatch-case`, then `decide-queue` in the Freigabe's Marktrolle | `NB`, `LF` or `MSB` |
| `GET /api/v1/eog` | `read-eog` | any caller of the tenant |
| `GET /api/v1/neuanlage` | `read-neuanlage` | any caller of the tenant |
| `POST /api/v1/queue/{id}/approve` · `/reject` | `decide-queue`, in the entry's Marktrolle (`GNB` counts as `NB`, `LFG` as `LF`) | `NB`, `LF` or `MSB` |
| `GET /api/v1/counterparties` · `/{mp_id}/{rolle}` | `read-counterparty` | `NB`, `LF` or `MSB`; rows kept to the caller's Marktrollen |
| `PUT /api/v1/neuanlage/{id}/identifikation` | `identify-neuanlage` | `NB` |
| `POST /api/v1/start-supply[-gas]` · `end-supply[-gas]` · `kuendigung[-gas]` | `initiate-supply` | `LF` |
| `GET /obs/processes` · `/obs/processes/{id}` | `read-process` | any caller of the tenant |
| `GET /obs/kpis` · `GET /api/v1/audit/gleichbehandlung` | `read-kpi` | any caller of the tenant |
| `GET /obs/overdue` | `read-overdue` | any caller of the tenant |
| `POST /api/v1/obs/rebuild` | `rebuild-projection` | `ADMIN` |
| `GET /obs/metrics` | — (operations listener only) | scraper |
| `GET /api/v1/sperr-orders` · `/{id}` · `/stats` | `read-sperr-order` | `NB` |
| `POST /api/v1/sperr-orders` | `create-sperr-order` | `NB` |
| `PUT /api/v1/sperr-orders/{id}/answer` · `/cancellation-answer` | `answer-sperr-order` | `NB` |
| `PUT /api/v1/sperr-orders/{id}/execute` · `/fail` · `/external-ref` | `execute-sperr-order` | `NB` |
| `PUT /api/v1/sperr-orders/{id}/cancel` | `cancel-sperr-order` | `NB` |
| `GET /api/v1/feldauftraege` · `/{id}` · `/arten` | `read-feldauftrag` | `NB` or `MSB`; orders kept to the caller's Marktrollen |
| `POST /api/v1/feldauftraege` · `PUT /{id}/stornierung` | `create-feldauftrag` | `NB` or `MSB` |
| `PUT /api/v1/feldauftraege/{id}/planung` · `POST /{id}/ergebnis` | `report-feldauftrag` | `NB` or `MSB` |
| `/api/v1/webhooks/**` | `manage-subscription` | `ADMIN` |
| `GET /api/v1/events` | `read-events` | `ADMIN` |
| `GET /api/v1/openapi.json` | — | anyone who reaches the port |
| `POST /mcp` | `use-mcp`, then a per-tool action | any caller of the tenant |
| `GET /api/v1/policy` | `read-policy` | any caller of the tenant |
| `GET /admin/einrichtung` | `read-config` | any caller of the tenant |

Roles come from the `mako_roles` JWT claim, the tenant from `mako_tenant`, which
must equal the deployment's own. The runner adds `/health/live`,
`/health/ready` and a separate operations listener for `/metrics`.

`processd` refuses to start without `[oidc]` and without `[webhook]
inbound_secret`, and with a `[sperr] erp_webhook_url` but no `erp_hmac_secret`;
the refusal names each missing one. `allow_insecure_no_auth =
true` accepts both, for local development (`just dev` runs processd on
`deploy/demo/processd.toml`).

---

## NB module — Anmeldung STP

For competing Strom applications, `processd` compares the original signed receipt times, including when both applications name the same supplier. Equal or missing times take the applications to NB review. [GPKE Teil 2, chapter 2.1.2, step 1, p. 19](https://www.bundesnetzagentur.de/DE/Beschlusskammern/1_GZ/BK6-GZ/2024/BK6-24-174/Beschluss/BK6-24-174_GPKE_Teil2_Lesefassung.pdf?__blob=publicationFile#page=19)

For ZW1, marktd looks up the named Tranche on the requested date. A ZW2 percentage confirmation needs the allocated Tranche ID. Open the Anmeldung in the NB worklist if the share or assignment is missing, if one reply could cover several shares, or if another Anmeldung is pending for a new Tranche. The competing-registration rule covers cases 1 and 2, while the EBD checks for a pending Anmeldung before selecting the case. (GPKE Teil 2, chapter 2.1.2, step 1, p. 19 and EBD 4.3, chapter 6.6.1, step 270, p. 76.)

For a joint 55036, **Freigaben** shows the original reference and each dated supplier, Tranche and share, including in read-only mode. Both the decision preview and the approval endpoint return `tranche_information_unresolved` for a positive decision. The case stays in review because the published message has no field linking a supplier to its share. [GPKE Teil 2, chapter 2.1.2, step 2, p. 20](https://www.bundesnetzagentur.de/DE/Beschlusskammern/1_GZ/BK6-GZ/2024/BK6-24-174/Beschluss/BK6-24-174_GPKE_Teil2_Lesefassung.pdf?__blob=publicationFile#page=20) · [UTILMD AHB Strom 2.2, chapter 8.11, pp. 174–178](https://www.bdew-mako.de/api/downloadFile/12279#page=174)

On a failed handoff, **Freigaben** shows when it failed and whether the delivery service refused the command, was unavailable, or could not confirm the handoff. The saved approval is retried automatically.

### Decision pipeline (`nb_module.rs`)

```text
de.mako.engine.process.initiated
  ├─ Anmeldung (55001 verb. MaLo / 55077 erz. MaLo / 44001 Gas)
  │    → GET marktd /api/v1/versorgung/{malo_id}       → VersorgungsStatus
  │    → GET marktd /api/v1/malos/{malo_id}/grid       → MaloGridRecord
  │    → GET marktd /api/v1/partners/{lf_mp_id}        → partner_known
  │    → mako_pruefung::evaluate(…)             ← E_0622 / E_3005, the Vorprüfung
  │    → mako_pruefung::evaluate_lieferbeginn(…) ← E_0623 / E_3007, what is answered
  └─ Abmeldung (55004 Strom / 44004 Gas)
       → GET marktd /api/v1/versorgung/{malo_id}       → VersorgungsStatus
       → mako_pruefung::evaluate_abmeldung(…)

  Accept   → anmeldung_decisions(Accept, Zustimmungscode)
             [if auto_accept] → makod …bestaetigen (antwort_code, antwort_ebd)
             else             → approval_queue
  Reject   → anmeldung_decisions(Reject, Antwortcode, Prüfschritt)
             → makod …ablehnen (antwort_code, antwort_ebd, bemerkung)
  Escalate → anmeldung_decisions(Escalate) → approval_queue
  AnfrageErforderlich
           → INSERT abmeldeanfragen (the waiting AnmeldungAnfrage)
           → makod gpke.beendigung-zuordnung.anfragen  → UTILMD 55010 to the LFA
             …09:00 Uhr des 1. WT, or the LFA answers 55011/55012…
           → Gas: makod geli.beendigung-zuordnung.anfragen → UTILMD 44010
             …Ablauf des 3. WT, or the LFA answers 44011/44012…
de.mako.engine.abmeldeanfrage.beantwortet
           → take abmeldeanfragen → mako_pruefung::evaluate_lieferbeginn(…)
           → the Accept / Reject / Escalate paths above
```

For Geschäftsvorfall 3 the NB adds the requested percentage to all confirmed
shares in force on the requested day. If the total is at most 100%, the request
needs no release. Otherwise the NB reviews the Direktvermarktung shares and
each incumbent in the Anmeldung’s Freigabe before issuing inquiries. This
also applies when one supplier holds all existing shares.
GPKE Teil 2 chapter 2.1.2 step 2, p. 20 requires the Information to identify
every incumbent and its share. The Desk shows the reason in the selected
language and keeps the service evidence under Details.

### Approved Strom notices

With `auto_accept` enabled, processd freezes the confirmation and incumbent notice in PostgreSQL before it acknowledges the resolving webhook. Its worker retries each unfinished command with the same tenant, parent, recipient, end date and idempotency key. A restart or delayed receipt needs no new webhook delivery.

When an approved 55001 or 55077 owes a 55037, processd saves the operator, confirmation and incumbent notice together before contacting makod. It uses the approved end date and incumbent even when the applicant has the same MP-ID. GPKE Teil 2 chapter 2.1.2 steps 2–3, pp. 20–21 and step 10, pp. 23–24 cover the old assignment. [BNetzA decision](https://www.bundesnetzagentur.de/DE/Beschlusskammern/1_GZ/BK6-GZ/2024/BK6-24-174/Beschluss/BK6-24-174_GPKE_Teil2_Lesefassung.pdf?__blob=publicationFile#page=23)

After a timeout, open the original Freigabe in the Desk or read `get_queue_entry`. An approved entry leaves the pending queue. Its `pending_delivery` value identifies the next handoff to makod. `confirmation` means the application still needs a command acknowledgement. `supplier_notice` means makod accepted the confirmation and the incumbent notice is outstanding. The periodic worker resumes that stage after restart. HTTP 202 records acceptance with work outstanding. HTTP 204 indicates completed handoff. The open Klärfall links to this read-only status. The Desk shows the most recent failed attempt and the notice’s original market deadline. Open the originating Klärfall to check delivery to each recipient.

Processd accepts signed deliveries from `urn:mako:marktd:tenant:{tenant}`.
Conflicting PID claims are refused before projection. A 21029 needs the
addressed document and transaction to start a deadline. The direction,
roles and MP-IDs must match the announcement.

The **Heute** list shows the original document and transaction on a Klärfall when available. Open the case to copy the identifiers, check both market parties and see which direction the message travelled. For an IFTSTA 21029, the answer context distinguishes a decision you owe, a reply you expect, an informational copy and an unresolved obligation. REST and MCP apply the same tenant and role checks.

The Klärfall keeps the two delivery legs after it closes. Find it in the Desk by
business key or process ID, or pass the process UUID as `originating_process_id`
to `GET /api/v1/klaerfaelle` or `list_klaerfaelle`.

| `delivery_receipts` | Meaning |
|---|---|
| `status: available` | makod returned valid evidence for the intended parties |
| `status: unavailable` | the reader failed; the case still returns its history |
| `parties` | applicant and incumbent from the recorded decision, stated even without a receipt |
| a filled leg | PID, recipient, event, outbox entry, transport message and receipt time; an AS4 leg adds the signed receipt ID, a local leg the acceptance by the addressed party |
| an empty leg | the receipt is outstanding |

With a site Cedar policy, grant the principal behind processd's makod key
`ReadProcess` on the NB workflow `gpke-supplier-change` for this tenant.


For an earlier end reported by the Gas incumbent, the NB counts from receipt
of the 44011 and checks the last assigned Gastag. For a switch, that Gastag
may be the seventh Werktag after receipt. In the published 4 July 2016
example, the last assigned day is 13 July and the exclusive end is 14 July
at 06:00. For a move-in, a retrospective correction inside six weeks also
needs evidence of the metering equipment. Freigaben holds the case when the
Anmeldung cannot establish that fact. A missing metering class stays unknown.
See AWH GeLi Gas 1.2 chapter 1.7, pp. 16–17, chapter 2.2, p. 25 and chapter
2.5.2, steps 4–6, pp. 41–45.

On a linked Gas confirmation, makod reads the incumbent and exclusive end from the released inquiry. It validates both outgoing messages and commits the 44002, the 44037 and their history entries in one append. The outbox can deliver either leg again after interruption. The same rule applies when the incumbent and applicant share an MP-ID (AWH GeLi Gas 1.2, chapter 2.5.2, pp. 41–45). processd retains the resolving reply until makod accepts the GNB command or Freigaben stores the decision. Redelivery reuses the original receipt day and command key.

**Two trees, and on an assigned Marktlokation two phases.** `E_0622` is a
Vorprüfung: surviving it means only that the Anmeldung is not directly
refusable. If the Marktlokation is assigned at the Zuordnungsbeginn, the NB owes
the incumbent LFA an Anfrage zur Beendigung der Zuordnung (55010) before
answering the LFN, because `E_0623` Prüfschritte 20–50 read that answer (GPKE
Teil 2 Kap. 2.1.2 SD Lieferbeginn Nr. 1 Prüfschritt 4, Nr. 3). A Gas Anmeldung
44001 takes the same path with the GNB's Abmeldungsanfrage 44010 (GeLi Gas 3.0
Kap. 3.2.3; AWH GeLi Gas V1.2 Kap. 2.5.2 Nr. 3), which the LFA answers
44011/44012 by Ablauf des 3. WT nach Eingang (Nr. 4); processd never sends a
55010 for a Gas Marktlokation.

The waiting `AnmeldungAnfrage` is written to `abmeldeanfragen` **before** the
Anfrage goes out, so a fast loopback answer always finds it; phase two replays
the same pure evaluation with one more fact. The final incumbent reply freezes the resolution in PostgreSQL. A retry of that reply resumes dispatch or approval until processd acknowledges the durable result. The command uses the same idempotency key on every delivery.

**Silence releases the Marktlokation.** „Verstreicht die Frist, ohne dass eine
Antwort beim NB eingeht, gilt dies als Bestätigung nach Fall a)." A Widerspruch
other than `A30` / `A41` refuses the Anmeldung with `E_0623` `A50` / `A57`
(`Z35` in Gas). Those two codes need a second `SG4 STS+Z35` restating the LFA's
`E_0624` code (GPKE Teil 2 Kap. 2.1.2 Nr. 6); `processd` puts it on the `ablehnen`
command and `makod` refuses to render the message without it.

**Geschäftsvorfall.** On 55077/55078 `SG4 STS+7` DE 9013 element 3 carries
`ZW0` (ganze Marktlokation), `ZW1` (bestehende Tranche) or `ZW2` (neu zu bildende
Tranche); `E_0622` Prüfschritte 300/310 branch on it, and a message carrying
none escalates. Where the requested share exceeds available capacity, the NB reviews the dated roster in Freigaben. EBD 4.3, chapter 6.6.1, steps 500–540, distinguishes release (`A53`), sufficient percentage (`A54`) and residual capacity in the NB’s Bilanzkreis (`A55` / `A56`).

| Geschäftsvorfall-3 detail | Behaviour |
|---|---|
| Direktvermarktungspflicht (Prüfschritt 540) | From `einsd` — installed capacity against the 100-kW ceiling of §21 Abs. 1 Satz 1 Nr. 1 EEG; §20 Satz 1 Nr. 3 EEG pays the Marktprämie only from a pure EE-Bilanzkreis. No register answer → escalate |
| The registered share | `SG8` Produkt-Code `9991000002090`, Produkteigenschaft „prozentuale Aufteilung" (Muss on GV 3). An Aufteilungsfaktor or Aufteilung auf Technische Ressourcen escalates |
| Answers | One per requested Tranche. A multi-incumbent case stays in review while its joint Information is unresolved. |

**Three trees, three alphabets.** Strom splits into two branches that share no
Antwortcode, and Gas answers from a different Codeliste:

| Anwendungsfall | Tree | „andere Anmeldung in Bearbeitung" | Fristüberschreitung | Zustimmung |
|---|---|---|---|---|
| Strom, verbrauchende / ruhende MaLo | `E_0622` 15–70 | `A06` | `A07` | `A51` (`E_0623`) |
| Strom, erzeugende MaLo / Tranche | `E_0622` 220–830 | `A45` | `A34`/`A28`/`A29`/`A30`/`A32`/`A35`/`A44` | `A58` (`E_0623`) |
| Gas | `E_3005` / `G_0011` | `ZC5` | `E17` | `E15` (`G_0012`) |
| Abmeldung Strom, verbrauchende / ruhende MaLo | `E_0607` 10–140 | — | `A02` | `A11` |
| Abmeldung Strom, erzeugende MaLo / Tranche | `E_0607` 500–620 | — | `A22` (`A21` Datum) | `A27` |
| Abmeldung Gas | `E_3019` / `G_0007` | — | `E17` | `E15` |

Every code is resolved through `mako_pruefung::codes` against the tree that
publishes it; `RejectReason` can only be built from a resolved entry, and
`makod` re-checks it at the command boundary, where the code's **Cluster**
decides the response PID. A Bestätigung carries a code too (`SG4 STS+E01` is
Muss), so `NbEntscheidung::Accept` carries `A51` / `A58` / `E15`.

### `mako_pruefung::nb::evaluate` — the Anmeldung

**Strom, verbrauchende / ruhende Marktlokation** (`E_0622` Prüfschritte 15–70):

| Prüfschritt | Rule | On failure |
|---|------|------------|
| — | `MaloGridRecord` exists for the MaLo | `Escalate` (a data gap, not a ground to refuse) |
| 15 | Vorlauffrist — one full Werktag between receipt and Zuordnungsbeginn (LFW24, all Transaktionsgründe) | `Reject A07` |
| 16–28 | Ruhende Marktlokation (`ZAP`): verbrauchend, Kundenanlage, Netzlokationen, iMS | `Reject A09` / `A08` / `A37` / `A47` / `A46`; no store records these facts, so a ruhende Marktlokation escalates at 18 |
| 30 | MaLo participates in MaKo | `Reject A02` |
| 50 | Neuanlage? A MaLo `marktd` has never seen supplied may be one | `Escalate` — no store records an Inbetriebnahme, so `A04` is never stated |
| 60 | Bilanzierungsgebiet matches, LF in the partner directory, and a Zuordnungsermächtigung in `marktd` (UTILMD 55071, not ended by a 55072) covers the Anmeldung's Bilanzkreis for this LF and Bilanzierungsgebiet on the Zuordnungsbeginn (MaBiS Kap. 10.2.1) | `Reject A05` — also with none on file or no Bilanzkreis in the Anmeldung; an unreadable store fails the event for redelivery |
| 70 | No other Anmeldung in Bearbeitung | `Reject A06` |

A **ruhende** Marktlokation is not refused at 30: its Hinweis names only
stillgelegte Marktlokationen and the Modell-2-Zuordnung.

**Strom, erzeugende Marktlokation** (Prüfschritte 220–830) asks the Neuanlage
question at 220 as above and uses `A45` / `A25` for the same two questions —
the Zuordnungsermächtigung at Prüfschritt 260 — then picks one of the **six** Vorlauffristen of
GPKE Teil 2 Kap. 2.1.1, keyed on `(Geschäftsvorfall, bestehende, angemeldete
Veräußerungsform)`. The angemeldete one is `SG10 CCI+Z22`; the bestehende one
and the Ausfallvergütung flag come from `einsd`
(`GET /api/v1/anlagen/by-malo/{malo_id}/veraeusserungsform`, `[nb] einsd_url`),
because wire code `Z90` covers both Einspeisevergütung and Ausfallvergütung,
whose Fristen differ. A missing fact escalates; a `CCI+Z22` code outside the
published four is dropped at ingest with a warning. The Monatserster rule rests
on **§ 21b Abs. 1 Satz 2 EEG 2023**.

**Gas** (`G_0011`) runs the `A03`/`A04`/`A16`/`A17` identification checks
first, then `E17` Fristüberschreitung, `E13` Bilanzierungsproblem and `ZC5` /
`Z08` for a conflicting or duplicate Anmeldung.

The refusal 44003 states facts beside three of those codes (UTILMD AHB Gas 1.2
Kap. 5.6, S. 45–47, 65), and processd reads them before it dispatches: beside
`A04` the nachfolgende Netzbetreiber from the Marktlokation's grid record;
beside `Z35` the LFA and the code it refused the Abmeldeanfrage with; beside
`ZC5` the Lieferbeginn of the Anmeldung in Bearbeitung and the day Anmeldungen
are taken again — the day after that Anmeldung's Antwortfrist ends (AWH GeLi
Gas 1.2 Kap. 2.2.1 Nr. 1, S. 26). A fact the records do not hold fails the
dispatch; no refusal leaves short of it.

### `mako_pruefung::nb::evaluate_neuanlage` — the Neuanlage, `E_0608`

Inbound **55600** / **55601** register a Marktlokation commissioned for the
first time. Prüfschritte 110 / 590 loop: a Marktlokation the NB cannot yet
identify is re-checked **daily for 60 Werktage** and only then refused `A07` /
`A16`. `processd` keeps the case log `neuanlage_faelle` and a daily worker:

| Endpoint | Purpose |
|---|---|
| `GET /api/v1/neuanlage?status=offen` | The Prüflauf view, with `letzter_pruefungstag` (a refusal is admissible only after it) and the `pruefungen` count |
| `PUT /api/v1/neuanlage/{id}/identifikation` | Record the matched `malo_id` and the NB’s `inspection`. Identification alone holds the decision for review. |

The inspection records `participates_in_market_communication`, `first_commissioning`, `supplier_already_assigned`, `in_grid_area` and `assignment_requirements_met` as booleans. A generating location also needs `quarter_hour_metering` at step 545. Submit the findings for the same MaLo to resume a held case.

processd sends the answer with the process's id and the identified MaLo-ID.
A Bestätigung has to say how the new Marktlokation is metered and which
Messlokationen and Messstellenbetreiber it has. processd holds none of these
facts, so makod reads them from marktd, the NB's record of that Marktlokation,
on the Anmeldung's Vertragsbeginn. If marktd holds no record, makod refuses the
Bestätigung, and the NB sends it itself with `gpke.neuanlage.bestaetigen`. A
`ZW2` 55603 names its Tranche, which marktd does not supply, so the NB always
sends that one itself.

The branches share no code (`A01`–`A09` verbrauchend, `A10`–`A19` erzeugend).
The Vorlauffrist is measured against the Übertragungstag (GPKE Teil 1 Kap. 7
„Fristenberechnung", S. 27) — processd reads it as the Berlin day of the
CloudEvent `time`, which `makod` sets to the instant its door received the
message. The marktd feed preserves this instant. A missing or malformed occurrence time is refused. An Anmeldung received at 23:40 and evaluated after
midnight keeps its Werktag, the Abmeldung (`E_0607`) is judged the same way,
and a re-evaluation on day 40 reaches the verdict of day one.

### `mako_pruefung::nb::evaluate_abmeldung` — the Abmeldung, `E_0607` / `E_3019`

Inbound **55004** / **44004**, answered 55005/55006 (44005/44006). Strom splits
into two branches that share no Antwortcode:

| Prüfschritt | Rule | verbrauchend / ruhend | erzeugend |
|---|---|---|---|
| — | MaLo known to this NB, and the LF holds an assignment or a Lieferende at this date is already settled | `Escalate` | `Escalate` |
| 50 / 500+520 | Vorlauffrist — verbrauchend: one full Werktag; erzeugend: Monatserster (`A21`) one month ahead (`A22`), § 21b Abs. 1 EEG 2023 | `A02` | `A21` / `A22` |
| 90 / 570 | Aufhebung einer zukünftigen Zuordnung (`ZH2`) nennt den bestätigten Zeitpunkt | `A06` | `A23` |
| 80 | `Z41` „Ende der ESV ohne Folgelieferung" setzt eine E/G voraus, die innerhalb von 3 Monaten vor dem Endezeitpunkt begann | `A05` | — |
| 100–130 / 580–610 | Kein bereits bestätigtes Lieferende zum selben Datum | `A09` | `A25` |
| 140 / 620 | — | Zustimmung `A11` | Zustimmung `A27` |

Gas (`G_0007`) has one code space: `E17` Vorlauffrist, `Z08` bereits bestätigt,
`E15` Zustimmung.

Not decided automatically: Prüfschritte 10–30 (Kundenanlagen-Herauslösung, § 20
Abs. 1d EnWG / § 10c EEG) need a fact the projection does not record, so `A01`
is unreachable; Prüfschritt 130 / 610 asks about an earlier message's
Transaktionsgrund and escalates. Escalation is the § 20 Abs. 1 Satz 1
EnWG-safe direction: an unfounded Ablehnung binds a customer to a supplier they
have left.

### STP rate and `[nb] auto_accept`

The target is ≥ 95 % straight-through processing on a verbrauchende Anmeldung.
A missing `malo_grid` record escalates; provision grid records (the NB's own
topology, not MaStR) via marktd's NB-role `PUT /api/v1/malos/{malo_id}/grid`.
An erzeugende Marktlokation additionally needs `[nb] einsd_url`; without it
every 55077 escalates. Monitor via `GET /api/v1/decisions` or `get_stp_rate`.

Keep `auto_accept = false` (the default; `PROCESSD_NB__AUTO_ACCEPT`) until grid
records cover the portfolio, the partner directory holds every expected LF
MP-ID, and one manual review cycle confirmed the codes.

### Affiliate guard — § 20 Abs. 1 Satz 1 EnWG

In a vertically integrated NB+LF utility, auto-acceptance is **always blocked**
for An- and Abmeldungen from the operator's own LF:

```text
initiating LF MP-ID ∈ [identity] verbundene_lieferanten ∪ lf_mp_ids
    →  initiator_is_affiliate = true
       auto_accept overridden to false
       → approval_queue (operator review)
```

The NB module answers only an An- or Abmeldung addressed to one of
`[identity] nb_mp_ids` — each Marktrolle and Sparte has its own Codenummer
(Allgemeine Festlegungen 6.1d Kap. 2.13), so a message to the operator's LF or
MSB code is not the NB's. Startup refuses an entry that is no 13-digit MP-ID or
that two role lists share, and warns on a GS1 GLN. The flag lands on every `anmeldung_decisions` row and on the read model's
`ProcessProjection`; see [the Gleichbehandlung parity report](#ss-7a-abs-5-enwg-gleichbehandlung-parity).

### Selbstzahler — the Lieferantenwechsel carve-out

GPKE Teil 1 (BK6-24-174 Anlage 1a), Vorbemerkung: „Ist der Letztverbraucher selbst
Netznutzer, so tritt er in die Rolle des Lieferanten i.S. dieser Prozessbeschreibung
[…]. **Eine Ausnahme bilden die Meldungen des Lieferanten im Rahmen des
Lieferantenwechsels.**"

`processd` reads the Netznutzungsvertrag in force the day before the requested
Zuordnungsbeginn (`GET /api/v1/nb-contracts/by-malo/{malo_id}?on=`) and holds
the decision for the operator when it displaces a Selbstzahler:

```text
transaktionsgrund == "E03" (Wechsel)
  ∧ incumbent netznutzer_typ == LETZTVERBRAUCHER
  → approval_queue (operator review), Antwortfrist attached
```

An Einzug (`E01`, `E02`) stays automated and skips the lookup.

---

## NB module — EoG gap closure (§36/§38 EnWG)

Every consuming Marktlokation must be assigned to a Bilanzkreis at all times
(GPKE Teil 2 Kap. 2.3). The EoG module closes supply gaps:

```
de.mako.markt.versorgung.gap-detected           (marktd: an interval no supplier
  │                                         covers — a Lieferende the successor
  │                                         does not follow on, or a Fall-b
  │                                         Bestätigung 55002/55078/44002)
  ├─ record case in eog_activations         (idempotent per MaLo)
  ├─ [eog.auto_activate] GET /api/v1/grundversorger/{nb_mp_id}?sparte=…
  │    └─ found → Strom: gpke.eog.anmelden → UTILMD 55013;
  │             Gas:   geli.eog.anmelden → UTILMD G 44013 → makod → E/G
  │       (the command names MaLo, E/G, dates and Grund; makod reads the
  │        Marktlokation's Stammdaten from marktd and refuses the command
  │        naming what marktd does not hold)
  │       (Zuordnungsbeginn = day after Lieferende — retroactive allowed;
  │        Gas Bilanzierungsbeginn = Zuordnungsbeginn, GeLi Gas 3.0 Kap. 3.3.1)
  │    └─ missing → case stays `detected`; operator provisions the
  │       §36 Abs. 2 Feststellung and re-triggers
  └─ de.mako.markt.versorgung.eog-begonnen → case `active`
       (eog_art = Ersatz-/Grundversorgung as classified by the E/G in 55014;
        eog_seit = Zuordnungsbeginn)
```

```mermaid
stateDiagram-v2
    [*] --> detected: gap-detected (uncovered interval)
    detected --> detected: Grundversorger missing (operator provisions §36 Abs. 2)
    detected --> angemeldet: eog.anmelden → UTILMD 55013 / G 44013
    angemeldet --> active: E/G Bestätigung 55014 (eog-begonnen)
    angemeldet --> detected: E/G Ablehnung 55015 (EBD E_0615)
    active --> expiring: §38 timer, warn_days_before_expiry ahead
    expiring --> expired: three-month maximum reached (§38 Abs. 4 S. 1)
    active --> [*]: Grundversorgung (no statutory maximum)
    expired --> [*]: operator follow-up (Grundversorgung regime / vertragliche Ersatzbelieferung / Anschlussunterbrechung)
```

A daily worker enforces the three-month maximum (§38 Abs. 4 S. 1 EnWG, calendar
months from `eog_seit`): `warn_days_before_expiry` ahead the case turns
`expiring`, at expiry `expired`; both enqueue
`de.mako.markt.versorgung.ersatz-auslaufend` in the transaction that moves the case,
delivered to `[eog] notify_webhook_url` with retry. After
expiry, Haushaltskunden pass into Grundversorgung without a market message;
otherwise the NB secures the Bilanzkreis (vertragliche Ersatzbelieferung, STS
`E06`) or interrupts the Anschlussnutzung. Cases are listed by
`GET /api/v1/eog?status=detected|angemeldet|active|expiring|expired`.

---

## LF module — answering what the market asks a supplier

| Sparte | Inbound | Process | EBD | Answers | Frist |
|---|---|---|---|---|---|
| Strom | 55007 | Lieferende von NB an LF | `E_0609` | 55008 / 55009 | 05:00 Uhr des 1. WT nach dem ÜT |
| Strom | 55010 | Beendigung der Zuordnung | `E_0624` | 55011 / 55012 | 09:00 Uhr des 1. WT nach dem ÜT |
| Strom | 55013 | Anmeldung E/G (§ 36 / § 38 EnWG) | `E_0615` | 55014 / 55015 | **15:00 Uhr am ÜT**, sonst 15:00 Uhr des 1. WT |
| Strom | 55016 | Kündigung (LFN → LFA) | `E_0614` | 55017 / 55018 | Ablauf des 1. WT nach dem ÜT |
| Strom | 55607 | Ankündigung Zuordnung LF (erz. MaLo / Tranche) | `E_0603`–`E_0606` | 55608 / 55609 | **15:00 Uhr am ÜT**, sonst 15:00 Uhr des 1. WT |
| Gas | 44007 | Lieferende von NB an LF | `E_3002` | 44008 / 44009 | Ablauf des 3. WT |
| Gas | 44010 | Beendigung der Zuordnung | `E_3020` | 44011 / 44012 | Ablauf des 3. WT |
| Gas | 44013 | Anmeldung E/G | `E_3008` | 44014 / 44015 | Ablauf des 2. WT |
| Gas | 44016 | Kündigung beim Altlieferanten | `E_3001` | 44017 / 44018 | Ablauf des 3. WT |

For the two „am ÜT" rows GPKE Teil 2 (Kap. 2.3.2.2 resp. Kap. 2.4.2.2) states two
windows depending on whether the Zuordnungsbeginn lies in the future.
`mako-fristen` publishes the same-day instant, rolling to 15:00 on the next
Werktag when that instant is already past, after the cut-off or on a
non-Werktag.

The same process carries the same command name in both Sparten —
`{gpke,geli}.nb-lieferende.*`, `{gpke,geli}.beendigung-zuordnung.*`,
`{gpke,geli}.kuendigung.*`.

### How a decision is made

```
de.mako.engine.process.initiated (an answerable PID)
  → LfAnfrage from the CloudEvent — Transaktionsgrund and its Ergänzung
    (ZW3/ZW4/ZW5/ZAP, which selects the tree's branch), Termin, ÜT
  → LfVertragslage from marktd (supply state) + vertragd (contract state)
  → pruefe_*(…)
      Antwort    → makod command carrying the Antwortcode and its EBD
      Eskalation → approval_queue, naming the Prüfschritt it stopped at
```

The Antwortcode's **Cluster** selects the answer PID: `A36` „Vertragsverhältnis
wurde beendet" rides 55011, `A35` „Es besteht eine Vertragsbindung" 55012.

Two facts come from the message itself:

- **Object of the Vorgang** — `SG4 STS+7` DE 9013 element 3: `ZW3` erzeugende,
  `ZW4` verbrauchende, `ZW5` Tranche, `ZAP` ruhende Marktlokation. The halves
  of `E_0609` and `E_0624` answer from different code ranges, so a missing
  Ergänzung escalates. The same element carries `ZW0`–`ZW2` on a 55077 and
  `ZW8`–`ZX1` on a 55607; the PID decides which code space applies.
- **Vorlauffrist** (`E_0609` Prüfschritt 40, `E_3002` `E17`) —
  `mako_fristen::abmeldung` per GPKE Teil 2 Kap. 2.5.2 Nr. 1: a calendar month for
  EEG-Marktlokationen, the day before the last Werktag otherwise. An erzeugende
  Marktlokation escalates unless the deployment can say which applies.

**55607: silence is not a lapse.** GPKE Teil 2 Kap. 2.4.2.2 Nr. 3 has the NB assign
the supplier „aufgrund fehlender Antwort" with the Bilanzkreis on file. The
substance of the answer is that Bilanzkreis (`A01` / `A99` are the only codes).
UTILMD AHB Strom 2.2 Bedingungen [161]–[164] map `ZW8`–`ZX1` onto
`E_0603`–`E_0606`. The BK rides `SG8 SEQ+Z79`, Produkt-Code `9991000002082`,
Merkmalswert in `SG10 CAV+ZV4` (the AHB admits `SG4 FTX+ACB` on the 55609
only, Bedingung [48]).

`[[lf.bilanzkreise]]` is keyed on the Sparte and the
Bilanzierungsgebiet because MaBiS (BK6-24-174 Anlage 3) Kap. 10.2.1 grants the Zuordnungsermächtigung
„je ZRT, BG, BK und LF"; several BKs for one regime are an operator choice. A
lookup reads only the rows of the answer's Sparte, the fallback row included,
so a supplier of Strom and Gas never names one Sparte's Bilanzkreis on the
other's message. Startup refuses two rows for one Sparte and
Bilanzierungsgebiet, and an `eeg` or `kwkg` list on a Gas row. Each Strom Bilanzkreis needs a 16-character X- or Y-EIC with a valid check character (BDEW-AWH EIC-Vergabe V1.0, ch. 3.5.1 and 3.6.1, pp. 12–14).

### Contract facts

| Prüfschritt | Question | Source |
|---|---|---|
| `E_0624` 5 | Ging die Anfrage bis 07:00 Uhr des nächsten WT ein? | `SG4 DTM+154` on the message |
| `E_0624` 20 | Besteht zum Folgetag noch eine Zuordnung? | `marktd` |
| `E_0624` 50 | Ist der Kunde aus der Anfrage identisch mit dem Kunden beim LFA? | `SG12 NAD+Z09`, compared by `vertragd` |
| `E_0624` 60 | Hat der LFA Informationen, dass sein Kunde nicht ausgezogen ist? | `vertragd` |
| `E_0624` 90 / 220 | Bleibt das Vertragsverhältnis zum Folgetag bestehen? | `vertragd` — `kuendigung_zum` **and** `vertragsende`, whichever cuts first |
| `E_0614` 40 / 50 / 80 | Wurde der Vertrag bereits gekündigt, und zu welchem Datum? | `vertragd` — `kuendigung_zum` **only** |
| `E_0614` 70 / 580 | Ist der Vertrag zum Kündigungstermin kündbar? | `vertragd` — the day after `naechstmoeglicher_kuendigungstermin` ≤ Termin |
| `E_0614` 500 | Liegt zu dem genannten Objekt ein Vertrag vor? | `vertragd` — a contract row |
| `E_0609` 40 | Wurde die Vorlauffrist eingehalten? | `mako-fristen` |
| `E_0615` 20 | Liegt die MaLo im Grundversorgungsgebiet des Empfängers? | `[lf] grundversorgungs_netzgebiete` |
| `E_0615` 30 | Wurden die Fristen zur Anmeldung eingehalten? | `mako-fristen` — GPKE Teil 2 Kap. 2.3.2.2 Nr. 1: a Zuordnungsbeginn in the future takes 00:00–13:00 Uhr of the letzter WT before it; one not in the future („unverzüglich") escalates. The Gas Codeliste `E_3008` publishes no such step |
| `E_0615` 50 | Besteht eine gesetzliche Pflicht zur Grund- oder Ersatzversorgung? | `marktd` — „nein" when another LF holds the MaLo; „ja" (§ 38 Abs. 1 EnWG) for a MaLo in Niederspannung/Niederdruck in a declared Netzgebiet that no other LF holds at the Zuordnungsbeginn; `E06` / `ZZD` (bilateral) escalate |

vertragd's dates are the last day of the contract; a message names the instant
it ends, 0 Uhr of the day after. processd converts between them, so a contract
to 31.12. answers with 01.01.

An Ablehnung Kündigung states contract facts beside its code:

| Fact | Strom 55018 | Gas 44018 | From `vertragd` |
|---|---|---|---|
| `bestaetigtes_ende`, `bestaetigt_gegenueber` | `A04`, `A05`, `A13`, `A14` | `Z34` | `kuendigung_zum`, once `kuendigungsbestaetigung_am` is set; `lieferant` for a Lieferantenwechsel, else `kunde` |
| `abweichender_termin`, `kuendigungsfrist` | `A05`, `A06`, `A14`, `A15` | `Z12` | `naechstmoeglicher_kuendigungstermin`, `kuendigungsfrist.zzrb` |

When a fact is missing the answer waits in the queue, whatever `auto_respond`
says. The entry names what is missing, and the operator states it on release.

Prüfschritt 50 compares names, not strings: `processd` forwards `NAD+Z09` as
`?kunde=` and `vertragd` matches token sets; a shared Nachname alone is
`Unklar` and escalates (see [vertragd](@/docs/services/vertragd.md)). Without
`[vertragd] url` every contract fact is `Bekannt::Unbekannt` and a decision
reaching one escalates. `auto_respond = false` means an operator decides: the
walk still runs and its outcome is queued with the Antwortfrist.

### The E/G Anmeldung has its own switch

`E_0615` / `E_3008` is the only Anmeldung whose Zustimmung accepts a statutory
duty (§ 36 / § 38 EnWG), so dispatch needs `[lf] eog_auto_respond = true` on
top of `auto_respond`. An empty `grundversorgungs_netzgebiete` escalates every
55013 / 44013. A Zustimmung also carries facts of the supplier's own:

| Answer | Fact | Source |
|---|---|---|
| 55014 | Versorgungsart `SG10 CCI+Z36` (`ZC9`, `ZD0`, `ZE3`) | `[lf] eog_versorgungsart` |
| 55014 / 44014 | Bilanzkreis (`SG8 SEQ+Z79` / `SG10 CCI+Z19`) | the one `standard` entry of the answer's Sparte in `[[lf.bilanzkreise]]` for the Marktlokation's Bilanzierungsgebiet, else that Sparte's fallback row's |
| 44014 | Abrechnungsintervall des LF `SG6 DTM+Z20` | `[lf] eog_abrechnungsintervall_monate` |
| 55014 | Grundlage nach EnFG `SG8 SEQ+Z75 CCI+Z61` and, beside `ZF9`, the Grund der Privilegierung `SG10 CAV` | the operator, on the decision |

The 44014 carries no `CCI+Z36` and both of its facts are Muss (UTILMD AHB Gas
1.2 Kap. 5.9). The 55014's Grundlage nach EnFG is Muss too (UTILMD AHB Strom
2.2 Kap. 8.6, S. 138–139), and it is a fact about the Kunde — whether he meets
an EnFG privilege's prerequisites — that no Festlegung fixes for the supplier,
so it has no setting: every Strom E/G Zustimmung is queued for the operator to
state it. A fact that does not resolve queues the answer with its Frist and
the fact named.

`eog_auto_respond = true` in a Gas build without
`eog_abrechnungsintervall_monate` is refused at startup.

A queue entry for an
E/G Anmeldung starts its Bestätigung from the facts that resolved, frozen; the
view lists the rest in `fakten_freigeben` / `fakten_ablehnen`, and the operator
states them on the decision as `bilanzkreis`, `versorgungsart` (`ZC9`, `ZD0`,
`ZE3`), `abrechnungsintervall_monate` (1, 3, 6, 12) or `enfg` — `ZG0`, `ZG1`, or
`ZF9+<Grund>` with the Grund `ZU5`…`ZV3`, sent to makod as `enfg_grundlage` and
`enfg_grund` (the Grund rides only beside `ZF9`, Bedingung `[463]`). A value the segment does
not admit, a fact the command does not carry, and a fact replacing a frozen one
are `422`.

### Approval queue

The queue is shared by every compiled role. Each entry stores the `makod`
command for approve and for reject, resolved at enqueue, and the bodies:

| Entry | Approve sends | Reject sends |
|---|---|---|
| A held decision (`auto_accept` / `auto_respond` off, a § 20 EnWG affiliate, a Selbstzahler) | the answer the automatic path would have sent, **frozen** at enqueue (`answer_payload`) | the other command, with the operator's Antwortcode |
| An escalation | the operator's answer | the operator's answer |

The MeLo of a WiM order or the process, ESA, location, Messprodukt and BGM of an ESA decision are frozen on
both (`answer_payload`, `reject_payload`). The operator states the rest:

```json
{ "antwort_code": "A01", "antwort_tree": "E_0622", "antwort_codeliste": "E_0622", "bemerkung": "…" }
```

An E/G Bestätigung adds the facts its entry lists as missing (`bilanzkreis`,
`versorgungsart`, `abrechnungsintervall_monate`, `enfg`). An E/G Ablehnung
55015 takes a `bemerkung` beside `A99` and with no other code — `FTX+ACB` is
Bedingung `[48]` (UTILMD AHB Strom 2.2 Kap. 8.6, S. 127); `A99` without one,
or a note beside any other code, is `422`.

A Bestätigung Kündigung owes the Vorjahresverbrauch (`SG9 QTY+Z09`) — a 55017
at a verbrauchende Marktlokation (Bedingung `[480]`, UTILMD AHB Strom 2.2 Kap.
8.1, S. 63) and every Gas 44017 (UTILMD AHB Gas 1.2 Kap. 5.3, S. 33–34). mako
does not hold it: such a Kündigung is always queued, its frozen answer holds
`vorjahresverbrauch_kwh: null`, and the operator states it in whole kWh on the
decision. A held Bestätigung without it is `422`, and so is the figure on an entry
that does not owe it.

The body is optional and refuses unknown keys. A field the frozen answer
already holds cannot be replaced (`422`): an approval sends the answer that was
shown. Every queueable command has an answer contract (`ANSWER_CONTRACTS` in
`src/pg/approval.rs`) naming the fields `makod` needs; a decision missing one is
`422` with the claim released, before anything is sent. `cargo xtask
check-approval-commands` refuses an enqueue site naming a command without a
contract.

Each entry records the Entscheidungsbaum its module decided with
(`ablehnung_ebd`) — the NB the tree its walk stopped in, the LF and ESA the
tree of the process, the MSB `mako_pruefung::msb::baum` — and none where the
queue submits a complete commercial answer.

A stated `antwort_code` must come from that tree, in the cluster the answer
sends: Zustimmung for an escalated approval, Ablehnung for a refusal, the
other cluster when rejecting overrides a held answer. Anything else is `422`
with the claim released. The `Freigabe` view offers codes by the same rule.
The ESA Werteanfrage dispatches its refusal only; its Angebot goes through the
`makod` command API.

`expires_at` is the business Frist from `mako_fristen::antwort` less one hour:

| Trigger | Frist | Source |
|---|---|---|
| GPKE Anmeldung 55001 / 55077 | 11:00 Uhr des 1. WT nach dem ÜT | BK6-24-174 Teil 2, SD Lieferbeginn 5/6 |
| GPKE Abmeldung 55004 | 06:00 Uhr des 1. WT nach dem ÜT | BK6-24-174 Teil 2, SD Lieferende von LF an NB 2/3 |
| GPKE LF answer 55007 | 05:00 Uhr des 1. WT nach dem ÜT | BK6-24-174 Teil 2, SD Lieferende von NB an LF 2 |
| GPKE LFA answer 55010 | 09:00 Uhr des 1. WT nach dem ÜT | BK6-24-174 Teil 2, SD Lieferbeginn 4 |
| GPKE LFA answer 55016 | Ablauf des 1. WT nach dem ÜT | BK6-24-174 Teil 2, SD Kündigung 2 |
| GeLi Gas LF answer 44007 | Ablauf des 3. WT | AWH GeLi Gas 2.0 Kap. 2.3.2 Nr. 2 |
| GeLi Gas LFA answer 44010 | Ablauf des 3. WT | AWH GeLi Gas 2.0 Kap. 2.5.2 Nr. 4 |
| GeLi Gas LFA answer 44016 | Ablauf des 3. WT | GeLi Gas 3.0 Kap. 3.1 |
| GeLi Gas Anmeldung 44001 | Ablauf des 4. WT nach Eingang | BK7-24-01-009 Kap. 3.2.3 |
| GeLi Gas Abmeldung 44004 | Ablauf des 3. WT nach Eingang | BK7-24-01-009 Kap. 3.2.2 |
| WiM MSB-Wechsel 55039 / 55042 / 55051 / 55168 | 3 / 5 / 7 / 1 WT | WiM Strom Teil 1 |
| GPKE Neuanlage 55600 / 55601 | 00:00 Uhr des 61. WT nach dem ÜT | BK6-24-174 Teil 2 Kap. 2.2.2 (60 WT täglicher Prüflauf, `E_0608`) |
| GPKE Sperr-/Entsperrauftrag 17115 / 17117 / 39000 | spätester ÜT ist der 1. WT nach dem ÜT | BK6-24-174 Teil 2 Kap. 3.5.1.2 / 3.5.2.2 / 3.5.3.2 Nr. 2 |
| GPKE Anfrage Sperrung an den MSB 17116 | 3. WT nach dem ÜT — Fristverstreichen gilt als Zustimmung | BK6-24-174 Teil 2 Kap. 3.5.1.2 Nr. 4 |
| GPKE Teil 4 Stammdaten-Rückmeldung 55109 / 55230 / 55557 / 55639–55643 / 55693 | 2. WT nach dem ÜT | BK6-22-024 Anlage 1d (GPKE Teil 4) Kap. 1.4.3 / 1.4.4 Nr. 2 |
| GPKE Teil 2 Bearbeitungsstand Abrechnungsdaten 55156 / 55220 / 55673 | 2. WT nach dem ÜT | BK6-24-174 Teil 2 Kap. 3.1.1.2 / 3.1.2.2 / 3.1.3.2 |

The 45-minute APERAK window is a separate clock, owned by `makod`.

```
GET  /api/v1/queue                → pending entries, the earliest expires_at first
POST /api/v1/queue/{id}/approve   → dispatch the approve command via makod, mark Approved
POST /api/v1/queue/{id}/reject    → dispatch the reject command via makod, mark Rejected
```

`GET /api/v1/queue` answers `{ freigaben, gesamt, weiter }`: 50 entries, or
`limit` (1 to 200). `gesamt` counts every match, not the page. Pass `weiter`
back as `nach` for the next page; it is absent on the last. Without `status` you
get the pending entries. `marktrolle`, `process_id`, `malo_id` and `pid` narrow
the list, and a filter that does not parse is `400 invalid_queue_filter`.

Each entry says why it waits in `grund`: a stable `code`
(`affiliate_held`, `device_master_data_required`, …), its `params` and, where a
check produced a text, the English `finding`. Render the sentence from the
`code`; the document's `ApprovalReasonCode` lists every value.

A decision may carry an `Idempotency-Key` (the Desk sends one with every
held decision), as may `POST /api/v1/klaerfaelle/{id}/dispatch`: a resend with
the same key and request is answered with the first answer and dispatches
nothing again, the same key on another entry or body is `422
idempotency_key_reuse`, and one whose first request is still being decided is
`409 idempotency_request_in_flight`. A first request that fails with a `5xx`
keeps no record, so its retry decides again. Without the key a resend meets
the Pending claim and is `409 already_decided`.

Each entry also stores its proposal: `vorschlag_quelle` (the enqueuing rule,
`{"art":"regel","name":"nb-module"}`) and `vorschlag_sha256`, the SHA-256 of
the RFC 8785 canonical `{command, body}` an approval would send with no
operator input — null for an escalation. A decision is dispatched to makod
with `Mako-Akteur: {"principal": <decided_by>, "vorschlag": …, "unveraendert":
…}`; `unveraendert` is true exactly when the dispatched command and body hash
to `vorschlag_sha256`. This is the one definition of „Freigabe unverändert"
the KPI report counts. makod accepts the header because processd's key holds
Cedar `ActOnBehalf` (`[authz] act_on_behalf = ["processd"]`), which also makes
every command processd sends on its own the system's act. The claim also
stores `gesendet_sha256`, the same hash of what the decision dispatched, which
`get_queue_entry` returns: agentd reads a proposal's fate off it, against the
`body_sha256` its Prüfvermerk was taken for.

The handlers **claim** the entry (`status = 'Pending'` guard) before
dispatching and release the claim if the body is incomplete or the dispatch
fails, so a decided entry never re-sends and two operators cannot send both
answers. A decision on an entry somebody else decided first is a `409`
with `code` `already_decided` and the entry's `status`, `decided_by` and
`decided_at`, so the second operator learns who answered and when. `decided_by` records the deciding principal's `sub`. A task running
every 60 s marks stale entries `Expired`; expired entries log a `WARN` and are
reconciled manually.

---

## LF module — LFN bootstrap

### Strom: `POST /api/v1/start-supply`

Initiates a GPKE Lieferbeginn (UTILMD 55001) with LFW24 Vorlauffrist validation.

```bash
curl -X POST http://processd:8580/api/v1/start-supply \
  -H "Authorization: Bearer <token>" \
  -H "Content-Type: application/json" \
  -d '{"malo_id": "51238696012", "lieferbeginn_datum": "2026-10-01",
       "transaktionsgrund": "E03", "bilanzkreis": "11XBK-STD------Y",
       "haushaltskunde": true, "enfg_grundlage": "ZG1",
       "kunde": {"nachname": "Mustermann", "anschrift": {"strasse": "Hauptstraße",
         "hausnummer": "1", "postleitzahl": "50667", "ort": "Köln", "landescode": "DE"}}}'
```

| Field | Required | Notes (UTILMD AHB Strom 2.2 Kap. 8.2) |
|---|---|---|
| `malo_id` | ✓ | 11-digit Strom Marktlokations-ID |
| `lieferbeginn_datum` | ✓ | ISO-8601 date (YYYY-MM-DD) |
| `transaktionsgrund` | ✓ | `SG4 STS+7` — `E01` Ein-/Auszug (Umzug) or `E03` Wechsel, the two codes the column admits (S. 73); any other is `TRANSAKTIONSGRUND_UNZULAESSIG` |
| `bilanzkreis` | ✓* | `SG8 SEQ+Z79` Produktpaket, Produkt-Code `9991000002082` |
| `haushaltskunde` | ✓ | `SG8 SEQ+Z01 CCI+++Z15`/`Z18` Gruppenzuordnung (S. 83) |
| `enfg_grundlage` | ✓ | `SG8 SEQ+Z75 CCI+Z61` — `ZF9`, `ZG0`, `ZG1` (S. 85) |
| `enfg_grund` | with `ZF9` | `SG10 CAV` — `ZU5` … `ZV3`, beside `ZF9` only |
| `kunde` | ✓ | `SG12 NAD+Z09` Kunde des LF and `NAD+Z04` his Korrespondenzanschrift — name, Straße, Ort, PLZ, Ländercode (S. 86) |

A missing Kunde fact is a `422` with `code` `ANMELDEDATEN_UNVOLLSTAENDIG`
naming each in `fehlend`; one the column cannot carry is
`ANMELDEDATEN_UNGUELTIG` with `maengel`. The body processd forwards is makod's
door type `mako_markt::commands::GpkeLieferbeginnAnmelden`.

\* Optional only where the Strom fallback row of `[[lf.bilanzkreise]]` declares
exactly one `standard` entry (the Gas Anmeldung reads the Gas row). UTILMD AHB Strom 2.2 Kap. 5.3 makes the Produktpaket Muss on a 55001, so
a request resolving to none is a `422` with `code` `MISSING_BILANZKREIS`.

Every refusal is the shared problem body — `error`, `detail` (the sentence) and
`code` (the machine-readable reason: `MISSING_MALO_ID`, `MISSING_LIEFERBEGINN`,
`TRANSAKTIONSGRUND_UNZULAESSIG`, `ANMELDEDATEN_UNVOLLSTAENDIG`,
`ANMELDEDATEN_UNGUELTIG`, `MISSING_BILANZKREIS`, `INVALID_DATE`, `RETROACTIVE_DATE`, `VORLAUFFRIST_VIOLATION`, and for Gas
`MISSING_ZAEHLPUNKT`, `MISSING_PROCESS_DATE`). Each supply body is a fixed
struct: a key it does not declare is a `422` with `code` `unknown_field` and its
`paths`, a mandatory key left out is a `422` whose `detail` names the missing
field, and a mandatory key sent as an empty string is the `MISSING_*` refusal. A command `makod` refuses in the
process's current state is a `409`; `makod` failing or unreachable is a `502`
whose body names `upstream` and an `error_id`, never `makod`'s own text.

Vorlauffrist (BK6-24-174 GPKE Teil 2, SD Lieferbeginn Prozessschritt 1):
„Spätester ÜT ist der Tag vor dem letzten WT vor dem Zuordnungsbeginn" —
day-granular, no time-of-day cutoff. The earliest Lieferbeginn is the calendar
day after the next Werktag after today (Berlin date); a date before today is
`RETROACTIVE_DATE`, a date before the earliest `VORLAUFFRIST_VIOLATION`, which
carries `earliest_lieferbeginn` and `berlin_date`. On the same Berlin day, resubmit that date in `lieferbeginn_datum`. The `202` carries
`vorlauffrist.earliest_allowed` and `vorlauffrist.berlin_date_at_submission`.

### Gas: `POST /api/v1/start-supply-gas`

Initiates a GeLi Gas Lieferbeginn (UTILMD 44001). The body carries the
Lieferant's contract facts the Anmeldung NN makes Muss (UTILMD AHB Gas 1.2
Kap. 5.6); `vertragd` sends them from the supply contract.

```bash
curl -X POST http://processd:8580/api/v1/start-supply-gas \
  -H "Authorization: Bearer <token>" \
  -H "Content-Type: application/json" \
  -d '{
    "malo_id": "51238696012",
    "process_date": "20261201",
    "transaktionsgrund": "E03",
    "bilanzkreis": "9870000000006",
    "abrechnungsintervall_monate": 12,
    "haushaltskunde": true,
    "netznutzungsvertrag": "LIEFERANT_NB",
    "netznutzung_zahler": "LIEFERANT",
    "gemeinderabatt_prozent": "0",
    "kunde": { "vorname": "Erika", "nachname": "Mustermann",
               "anschrift": { "strasse": "Hauptstraße", "hausnummer": "1",
                              "postleitzahl": "50667", "ort": "Köln", "landescode": "DE" } },
    "ablesekarte": { "vorname": "Erika", "nachname": "Mustermann",
               "anschrift": { "strasse": "Hauptstraße", "hausnummer": "1",
                              "postleitzahl": "50667", "ort": "Köln", "landescode": "DE" } }
  }'
```

| Field | Required | Segment (UTILMD AHB Gas 1.2 Kap. 5.6) |
|---|---|---|
| `malo_id` | ✓ | `SG5 LOC+172` under `IMD++Z36+Z12` (S. 44, 46); supplied by the ERP |
| `process_date` | ✓ | `SG4 DTM+92`, YYYYMMDD (CET/CEST) |
| `transaktionsgrund` | ✓ | `SG4 STS+7` — a code the 44001 column admits (S. 45), read from the profile in force |
| `bilanzkreis` | ✓* | `SG10 CCI+Z19` (S. 50) — Gas has no Produktpaket |
| `abrechnungsintervall_monate` | ✓ | `SG6 DTM+Z20` — 1, 3, 6 or 12 (S. 48) |
| `haushaltskunde` | ✓ | `SG10 CCI+++Z15`/`Z18` Gruppenzuordnung nach EnWG (S. 51) |
| `netznutzungsvertrag` | ✓ | `CAV+Z74` — `LIEFERANT_NB` (`Z09`) or `KUNDE_NB` (`Z08`) (S. 52) |
| `netznutzung_zahler` | ✓ | `CAV+Z73` — `LIEFERANT` (`Z11`), or `KUNDE` (`Z10`) beside `KUNDE_NB` only (`[216]`) |
| `gemeinderabatt_prozent` | ✓ | `SG8 SEQ+Z12 QTY+Z16` — 0 to 10, two Nachkommastellen (S. 55) |
| `kunde` | ✓ | `SG12 NAD+Z09` and `NAD+Z04` Korrespondenzanschrift (S. 63–64) |
| `ablesekarte` | ✓ | `SG12 NAD+Z05` Name und Adresse für die Ablesekarte (S. 65) |

\* Same fallback as Strom. A `process_date` that is not a YYYYMMDD date is
`INVALID_DATE`. Every missing fact is named in one `422`
`ANMELDEDATEN_UNVOLLSTAENDIG` (`fehlend`), a value the column cannot carry in
`ANMELDEDATEN_UNGUELTIG` (`maengel`), and a Transaktionsgrund outside the column
— `e03` included — in `TRANSAKTIONSGRUND_UNZULAESSIG` (`zulaessig`). The body
forwarded to `makod` is `mako_markt::commands::GeliLieferbeginnAnmelden`. A
Lieferantenwechsel (`E03`) needs **ten full Werktage between the day of submission and the first day of supply**. In the published example, receipt on 4 July 2016 allows supply from 19 July. HTTP 422 returns `earliest_lieferbeginn` in ISO format. Resubmit it as `process_date` in YYYYMMDD. A move-in proceeds with a reminder to check the confirmed date if hourly balancing applies (AWH GeLi Gas 1.2, ch. 1.7 pp. 16–17, ch. 2.5.2 step 1 pp. 38–39, ch. 5.2 p. 122). The GNB answers 44002 / 44003 by **Ablauf des 4. WT** (Kap. 3.2.3).

An end date here is the Abmeldung's `DTM+93`: the day the supply ends at its
Tagesbeginn, **one after the last supplied day**. A supply to 31.12. is
`2027-01-01`.

`POST /api/v1/end-supply` takes `malo_id`, `lieferende_datum` (ISO-8601) and the
`transaktionsgrund` the Abmeldung 55004 makes Muss, and forwards
`gpke.lieferende.anmelden` as `LF`. `POST /api/v1/end-supply-gas` takes
`malo_id`, `process_date` (YYYYMMDD, `INVALID_DATE` otherwise) and the
`transaktionsgrund` the Abmeldung 44004 makes Muss (`SG4 STS+7`) — the fields
`geli.lieferende.anmelden` reads — and forwards it as `LFG`, the only role that
command is licensed to. For an ordinary Gas Wechsel (`E03`), the last assigned Gastag may be the seventh Werktag after submission. The exclusive end (`DTM+93`) falls on the next calendar day at 06:00. Receipt on 4 July 2016 permits `process_date=20160714`. HTTP 422 `VORLAUFFRIST_VIOLATION` returns that field as a ready-to-submit `earliest_possible` in YYYYMMDD format. The `DTM+92` date for cancelling a future assignment remains the confirmed start. Contractual notice periods are checked by vertragd. AWH GeLi Gas 1.2, ch. 1.7, pp. 16–17.

`POST /api/v1/kuendigung` sends the Kündigung beim Vorversorger, LFN → LFA
(55016, `gpke.kuendigung.anmelden`): `malo_id`, the previous supplier's
`lfa_mp_id` and the „Ende zum" `kuendigung_datum`. `kuendigung-gas` is the
44016 (`geli.kuendigung.anmelden` as `LFG`) with a `YYYYMMDD` `process_date`.
vertragd calls them when a contract asks for the Kündigung; the answer reaches
it as the process's outcome.

### Gas Datenabruf

Abrechnungsbrennwert and Zustandszahl are requested through `makod`'s command
API (`geli.datenabruf.anfragen`, ORDERS 17103, payload `malo_id`, `melo_id`,
`zeitspanne_von` and `zeitspanne_bis`): the GNB answers within ten Werktage, but
not before the 10. Werktag of the month after the Zeitspanne ends (GeLi Gas 3.0
Kap. 4.2). The Zeitspanne lies in the past and ended at most twelve months
before the Anfrage.
The answer is MSCONS 13007 or ORDRSP 19103; a delivery updates `edmd`
`meter_billing_periods` via `record_gas_quality`.

---

## Process read model

The read model is a module of every role build. Every `de.mako.engine.*` lifecycle
event the one `POST /webhook` receives is projected into one
`process_projections` row per business process **before** any decision module
sees it: the Antwortfrist at risk, the per-PID KPIs and the affiliate parity
are read from that row. A projection write that fails is not acknowledged, so the fan-out redelivers;
every module behind it is idempotent against a redelivery. The **STP rate** of
the read model is completions over the processes that *ended* in the window.

### Two deadline clocks

Every MaKo process carries **two independent deadlines**. The read model
measures the second; the first never reaches it.

| Clock | Window | A breach means | Where it shows |
|---|---|---|---|
| **APERAK Frist** | Strom UTILMD/ORDERS 45 min (Samstag: Sonntag 12:00), other Strom next Werktag 12:00; Gas Folgeprozess next Werktag 12:00, Initialprozess end of the 3. Werktag (APERAK AHB 1.1 Kap. 2.3.1 / 2.4.1) | the counterparty's acknowledgement did not arrive — a transport or validation fault | not in the read model: makod raises the delivery-window alert and keeps the message in its outbox |
| **Antwortfrist** | per PID — see below | the *business answer* is owed and has not been sent | `deadline_at`, computed on `process.initiated` |

`state = antwortfrist_abgelaufen` is set by `de.mako.engine.antwortfrist.abgelaufen`, which
`gpke-supplier-change` and `geli-gas-supplier-change` emit when **their
Antwortfrist** lapses unanswered — an Antwortfrist signal raised by the
workflow. `total_antwortfrist_abgelaufen` and `total_frist_breached` are separate fields
on every report; `antwortfrist_abgelaufen` is not terminal, so those processes stay in the
Antwortfrist sweep.

### ProcessProjection

| Field | Description |
|-------|-------------|
| `process_id` | UUID — the CloudEvent `subject` |
| `pid` | BDEW Prüfidentifikator (e.g. 55001) |
| `family` | `gpke`, `wim`, `geli-gas`, `wim-gas`, `gabi-gas`, `mabis`, `emob`, `redispatch`, `invoic-storno`, `unknown` — the Festlegung of the PID's Antwortfrist; a two-Sparten WiM PID by `data.sparte`, else the counterparty's coding authority (`293` / `332`) |
| `workflow_name` | From the `makoworkflow` CE extension |
| `state` | `initiated`, `running`, `antwortfrist_abgelaufen`, `completed`, `cancelled`, `rejected`, or `failed`. A confirmed withdrawal closes the original request as `cancelled`. A negative business verdict or a rejected APERAK yields `rejected`. |
| `malo_id` | 11-digit Marktlokations-ID |
| `partner_mp_id` | MP-ID of the counterparty |
| `mdm_role` | The operator's own Marktrolle in the process (`LF`, `NB`, `MSB`, `BIKO`), the `marktrole` marktd derives from the workflow name — not the counterparty's |
| `answered_at` | Occurrence of the coded business reply, including where the process still owes its LF/NB notifications. |
| `market_reference` | Original document, sender and receiver with roles, direction and Prüfidentifikator. A 21029 includes the CNI transaction. A 17116 is identified by its addressed document and omits `transaction`. The process and open-process MCP results retain this reference for the answer command. |
| `answer_context` | `owed` for a local answer, `expected` for a partner’s answer, `informational` for an addressed copy and `unresolved` when the evidence does not establish responsibility. |
| `eingriff` | The most human actor any event named (`makoakteur`): `system` < `freigabe` < `freigabe-geaendert` < `person`; never lowered |
| `started_at` / `last_event_at` | First and most recent event seen for this process |
| `deadline_at` | The **business Antwortfrist**. A missing deadline can indicate an informational copy, missing receipt time, unresolved responsibility or a process without a quantified window |
| `deadline_source` | The Festlegung `deadline_at` came from |
| `deadline_risk` | `unknown` \| `green` \| `amber` (< 24 h) \| `red` (past) |
| `erc_code` | APERAK ERC code when an APERAK refused the message — not the Antwortcode of a business refusal |
| `antwort_code` / `antwort_codeliste` | The Antwortcode of the counterparty's business answer and the tree or Codeliste it named (`SG4 STS+E01` on a UTILMD, `SG2 AJT` on an ORDRSP); one pair, see below |
| `bedeutung` | The BDEW's wording of `antwort_code` within `antwort_codeliste` (`mako_pruefung::codes::lies`), on `get_process` and `GET /obs/processes/{process_id}`. Absent when the answer named no list or the list does not publish the code — never read from another tree |
| `initiator_is_affiliate` | The Lieferant belongs to this operator's own undertaking |

`antwort_code` and `antwort_codeliste` are read from `data.antwortcode` /
`data.codeliste`. makod states them on the `de.mako.engine.process.completed` of an
answered Lieferbeginn (55002/55003, 44002/44003 and the other answers the LF
Anmeldung receives); every other event leaves them unchanged.

On an outgoing iMS 21029, a received A02, A03 or A04 emits `de.mako.engine.process.answered`, sets the process to
`running` and records its code and occurrence. The gMSB completes the regular
notification duty when it durably queues the LF/NB notices. A01 closes the
process on receipt. The counterparty record reports the time of the answer,
including while notices remain pending. See WiM Strom Teil 1 Kap. 3.5.2 Nr. 2–4,
pp. 62–64.

`completed_at` (not on the wire) is the time the first terminal event carries.
It feeds cycle time and caps the breach test
(`deadline_at < COALESCE(completed_at, now())`), so a process that closed late
counts as breached.

### The Antwortfrist

The read model computes no deadline of its own: `mako-fristen` does, from the
same per-PID table `makod` registers deadlines from and the approval queue is
sized by.

| Family | Window | Source |
|---|---|---|
| GPKE Strom | **a clock time on the 1. Werktag after the ÜT**: 11:00 Anmeldung (55001/55077), 06:00 Abmeldung (55004), 05:00 Lieferende NB→LF (55007), 09:00 Beendigung der Zuordnung (55010); Kündigung 55016 to the end of the 1. WT | BK6-24-174 GPKE Teil 2 |
| GeLi Gas | Ablauf des **4. WT** Anmeldung (44001), **3. WT** Abmeldung (44004), **2. WT** Ersatz-/Grundversorgung (44013), **3. WT** Kündigung (44016) | BK7-24-01-009 Kap. 3.1–3.3 |
| WiM (Strom + Gas) | **3 / 5 / 7 / 1 Werktage** (55039/55042/55051/55168 resp. 44039/44042/44051/44168), to the end of that Werktag in Berlin; REQOTE Preisanfrage 4/5/5 WT je PID; Rechnungsabwicklung 8 WT | BK6-24-174 Anlage 2a Kap. 2.2.2–2.5.2, 3.2.2, 3.6.3 · BDEW-AWH Änderung der Technik V1.1 Kap. 2.1.2 · AWH WiM Gas 2.0 |
| Ersteinbau iMS (21029) | Third Werktag after receipt by the wMSB. The gMSB record shows `eingang_unbestaetigt` until a signed partner receipt or the hosted wMSB’s durable receipt establishes that time. LF and NB receive informational copies. | [BK6-24-174, WiM Strom Teil 1 Kap. 3.5.2 Nr. 1–4, pp. 61–64](https://www.bundesnetzagentur.de/DE/Beschlusskammern/1_GZ/BK6-GZ/2024/BK6-24-174/Beschluss/BK6-24-174_WiM_Teil1_Lesefassung_korr.pdf?__blob=publicationFile&v=4#page=61) |
| Everything else | `null` — **unknown, never unbounded** | — |

A PID with no published window carries no deadline, is absent from every breach
sweep, and has `deadline_risk = unknown` — never `green`.

### § 7a Abs. 5 EnWG Gleichbehandlung parity

A vertically integrated undertaking's Gleichbehandlungsbeauftragte files a report
with the Bundesnetzagentur **by 31 March** for the preceding calendar year
(§ 7a Abs. 5 EnWG); the read model produces its Lieferantenwechsel evidence. The
underlying duties are **§ 6a EnWG** and **§ 20 Abs. 1 Satz 1 EnWG**.

A process belongs to the calendar year in which it **started, in
Europe/Berlin**: one initiated on 1 January at 00:30 belongs to the new year,
although the stored instant is 31 December 23:30 UTC. The `GET /obs/kpis` month
is bounded by Berlin dates the same way, and grouping by start makes a re-run of
a closed year reproduce it.

The comparison covers the processes the network arm answers for a Lieferant,
derived from the Antwortfrist table (`answered_by == "NB"` in GPKE and GeLi Gas):
55001, 55077, 55004, 44001 and 44004. `initiator_is_affiliate` is set when the
Lieferant's MP-ID (`new_supplier`, else the counterparty) is in
`[identity] verbundene_lieferanten` or `lf_mp_ids` — the set the NB module
holds an affiliate's Anmeldung on, so the evidence and the hold cannot disagree.

**`gap_pp = affiliate − third_party`, in percentage points; positive means the
affiliate fared better.** `gap_pp` covers the completion rate, `frist_gap_pp`
the share answered inside the Antwortfrist; both are `null` when either group
has fewer than 10 processes. The Bundesnetzagentur publishes no numeric parity
limit; `[obs] parity_threshold_pp` is the operator's own escalation policy.

```bash
# JSON, for the current year
curl -s "http://processd:8580/api/v1/audit/gleichbehandlung?year=2026" \
  -H "Authorization: Bearer $TOKEN" \
  | jq '.by_pid[] | {pid, process, gap_pp, frist_gap_pp, favours}'

# CSV, for the filing: 15 columns; an unstatable rate is an empty cell
curl -s "http://processd:8580/api/v1/audit/gleichbehandlung?year=2025&format=csv" \
  -H "Authorization: Bearer $TOKEN" > gleichbehandlung-2025.csv
```

### Who owes the answer to an original transaction?

```bash
curl -sG "http://processd:8580/obs/processes" -H "Authorization: Bearer $TOKEN" \
  --data-urlencode "document=IFT-21029" --data-urlencode "transaction=01" \
  | jq '.[] | {process_id, market_reference, answer_context, deadline_at}'
```

Search by the BGM document number. Add the original transaction when the
document carries several. Both fields match exactly, so `01` and `1` select
different transactions. A transaction without a document returns `400`.
Add `answer_context=owed` to find local responsibility. Filter by `state`
separately to distinguish open processes from history.

The MCP read `list_processes_by_family` takes these filters alongside `family`.
If several parties use the same numbers, compare both party IDs, their roles
and the direction before submitting the full `market_reference`.

For an MSB blocking order (17116), check the NB sender, MSB recipient,
sector and order document. Processd starts the Strom clock only on an
addressed initiation. A Gas order can show `owed` without a deadline.

### Queries

```bash
curl -s "http://processd:8580/obs/processes?family=gpke&state=initiated&pid=55001" \
  -H "Authorization: Bearer $TOKEN" | jq '.[] | {process_id, started_at, deadline_at}'
curl -s "http://processd:8580/obs/kpis?pid=55001&period=2026-07" -H "Authorization: Bearer $TOKEN"
curl -s "http://processd:8580/obs/overdue" -H "Authorization: Bearer $TOKEN"
```

A KPI report also carries `eingriff`: the processes of the PID that **ended**
in the period (by the Berlin day of their ending, not `started_at`), each
counted once by its most human actor — `ohne_eingriff`, `freigabe_unveraendert`,
`freigabe_geaendert`, `person`, summing to `beendet` — with `anteile` only from
20 ended processes and the `definition` the figure is read by.

`state` accepts exactly the six stored spellings; anything else is a `400` naming
them. In a KPI report, check `total_with_frist` before quoting
`frist_compliance_rate`: a small denominator means the bucket is mostly
*unmeasured*. A `null` rate means nothing measurable in the bucket — not `0`, and
not perfect performance.

### Gegenpartei-Akte

What one counterparty owed us in a period, and how it answered — the evidence
a complaint, a Schlichtung or a damages claim needs, process by process.

```bash
curl -s "http://processd:8580/api/v1/counterparties?von=2026-08-01&bis=2026-10-31" -H "Authorization: Bearer $TOKEN"
curl -s "http://processd:8580/api/v1/counterparties/9800468000003/NB?von=2026-08-01&bis=2026-10-31&format=csv" \
  -H "Authorization: Bearer $TOKEN" > akte.csv
```

- **Whose answer.** `deadline_at` is the PID's Antwortfrist whichever side
  started the process, and `mdm_role` is our own role in it (marktd reads it
  off the workflow name). A process counts in the partner's Akte only where
  `mako_fristen::antwort`'s `answered_by` names a role other than ours; one
  whose debtor cannot be told (no role, or one side of our own role — `LFA`,
  `MSBA`, …) and one without a Frist are counted apart in `ausserhalb`; one we
  owe is not in it.
- **Answered** is `completed` or `rejected` at `completed_at`; late is
  `completed_at > deadline_at`, to the minute, rounded up. A `failed` process
  is `abgebrochen`, never answered. The period is Berlin calendar days on
  `started_at`, at most 366.
- **Refusals** are grouped by Antwortcode and the list that named it, with the
  BDEW wording from `mako_pruefung::codes::lies`; an APERAK-refused process
  carries its ERC code under `APERAK`.
- Below 20 answered processes no share is stated, only counts. Every answer
  carries its `definitionen` and lists in `prozesse` every process a figure
  counts; the CSV is those rows, its code cells quoted (RFC 4180) and a
  leading `= + - @`, tab or CR neutralised.

### Rebuilding from marktd's event feed

The projection is a function of the events `marktd` fanned out, and `marktd`
serves its outbox as a feed, in commit order. `POST /api/v1/obs/rebuild` (Cedar
`rebuild-projection`, `ADMIN`) pages `marktd` `GET /api/v1/events?type=de.mako.engine.*`
by its cursor and hands each envelope to the projection function the webhook
calls — a truncated table rebuilt this way equals the original row for row. The
projection upserts on `process_id`, so a rebuild over a populated table repairs
it, and an interrupted rebuild is finished by sending it again.

The feed reaches back marktd's `[subscriptions] retention_days` (default 7): a
process whose events are older is not rebuilt. The answer names `oldest_event`,
the `time` of the oldest event the rebuild read, so the reach is visible.
`marktd` serves the feed only to a principal holding its `read-events` action,
so the `[marktd] api_key` processd uses must belong to one.

### Events produced

Two sweeps produce `de.mako.obs.*` CloudEvents when `[obs] outbound_url` is set (in
production `marktd`'s event ingest), HMAC-signed with `[obs] outbound_secret`:

| Event | When | Consumed by |
|-------|------|-------------|
| `de.mako.obs.deadline.approaching` | an open process has `deadline_at` within `deadline_warn_hours`, or already past it, and has not been alerted (`deadline_alerted_at`) | agentd `deadline-alert-agent` |
| `de.mako.obs.stp.parity.alert` | **either** gap — completion rate or Frist compliance — passes `parity_threshold_pp`, with both groups ≥ 10 processes | agentd `compliance-agent` |

Only a **delivered** alert is stamped, so a downed target cannot consume a
warning; a sweep returning a full batch reports `saturated`.

---

## Sperr-/Entsperrauftrag queue (NB role)

An NB build works the Sperr- and Entsperraufträge of both Sparten: Strom under
GPKE Teil 2 Kap. 3.5, Gas under the BDEW-AWH Sperrprozesse Gas V1.0. A market
order moves through the queue in three steps:

1. **It arrives.** A verified `de.mako.engine.process.initiated` with the facts
   of a 17115 or 17117 opens the order, keyed on its `process_id`.
2. **It is answered.** Until a person confirms it, the order is no field work:
   it stays off `?due=true` and out of `de.mako.sperr.auftrag.faellig`. See
   [Answering the Lieferant](#sperr-answer).
3. **It is carried out and reported.** `/execute` or `/fail` records the
   outcome, and makod sends the Lieferant an IFTSTA 21039. A successful visit is
   also reported to the MSB marktd names for the Marktlokation on that day.

An operator can create an order of its own. Nobody waits for its answer, and it
closes locally.

| `status` | Meaning |
|---|---|
| `pending` | Waiting for its answer, for its day, or for the visit |
| `rejected` | The NB refused it with an ORDRSP 19117 |
| `executed` · `failed` | Ended by the field report |
| `cancelled` | Withdrawn by a confirmed Stornierung, or by the operator who created it |

| Column | EDIFACT | Meaning |
|---|---|---|
| `sparte` | — | `STROM` or `GAS`; picks the Entscheidungsbäume. Required on `POST` |
| `order_type` | `BGM+Z51` / `Z52` | Sperrung / Entsperrung |
| `ausfuehrung_am` | `DTM+203` | A **fixed** date the LF requires (hint [533]: a Gerichtsvollzieher may have set it) |
| `fruehestens_am` | `DTM+469` | Execute at the next opportunity, but **not before** this date |
| `arbeitszeit` | `IMD+7081` `Z53`/`Z54` | Entsperrauftrag: within working hours, or also outside |
| `treffpunkt_*` | `SG2 NAD+Z24` | Where the technician goes |
| `hinweis` | `SG29 FTX+ACB` | The LF's free-text hints |

`ausfuehrung_am` and `fruehestens_am` are alternatives (AHB conditions
[55]/[56]), enforced in the API and by a `CHECK`.

### The next step

`GET /api/v1/sperr-orders` answers `{orders, saturated}`; `saturated: true`
means the `limit` cut the list. An order that is not settled names its next step in
`schritt` and that step's Frist in `schritt_faellig_at`, and
`?schritt=` lists the orders of one step:

| `schritt` | What is open |
|---|---|
| `stornierung` | The Stornierung waits for its answer |
| `antwort` | The Lieferant's order waits for its answer |
| `ausfuehrung` | The visit |
| `bericht` | The outcome is on its way to the Lieferant |

`GET /api/v1/sperr-orders/{id}` adds what each open step may say, so a client
holds no code list of its own:

| Field | Holds |
|---|---|
| `antwort_codeliste`, `antworten` | The Entscheidungsbaum and its codes with their wording, the proposed one marked, and whether a code asks for a reason or costs |
| `stornierungsantworten` | The same for a waiting Stornierung |
| `ergebnisse` | The outcomes a visit can have, each with its `pruefschritt_code` |
| `weiterer_versuch_moeglich` | Whether an unsuccessful visit leaves the order open |
| `darf_antworten`, `darf_berichten` | Whether the caller may answer or report (Cedar) |

### Answering the Lieferant {#sperr-answer}

`PUT /api/v1/sperr-orders/{id}/answer` takes the `antwortcode` of the published
Entscheidungsbaum, which decides between Bestätigung (ORDRSP 19116) and
Ablehnung (19117):

| Order | Strom | Gas |
|---|---|---|
| Sperrauftrag 17115 | `E_0470` | `E_1000` |
| Entsperrauftrag 17117 | `E_0497` | `E_1004` |
| Stornierung 39000 | `E_0468` | `E_1006` |

```bash
curl -X PUT "$PROCESSD/api/v1/sperr-orders/$ID/answer" \
  -H "Authorization: Bearer $TOKEN" -H 'Content-Type: application/json' \
  -d '{"antwortcode": "A09", "kosten": {"beschreibung": "Sperrung außerhalb der Regelarbeitszeit",
       "spanne": {"mindestbetrag": "80.00", "hoechstbetrag": "120.00"}}}'
```

- `bemerkung` goes with `A05` of a Sperrauftrag and with `A99`, `kosten` with
  `A09` of a Sperrauftrag. Beside any other code each is refused.
- A Sperrauftrag that came too late carries `antwort_vorschlag`: `A06` for a
  termingebundener order, `A07` for any other. It is a proposal: the tree asks
  questions before that one which only a person can answer.
- makod sends the message before the route answers. A refusal by makod comes
  back as `422 makod_refused`, and after a `502` the same answer can be sent
  again.
- `409 no_answer_owed` means the order is answered, has ended, or was created
  by an operator. `422 answer_not_in_tree` means the tree does not hold the
  code, or the code does not go with the reason or costs beside it.

A Stornierung holds the order back from the field until
`PUT /api/v1/sperr-orders/{id}/cancellation-answer` answers it. A confirmation
(19128) ends the order as `cancelled`; a refusal (19129) returns it to the
field. An order from the market has no other way to `cancelled`: `/cancel`
answers it with `409 order_from_market`.

- With a fixed Sperrtermin the day decides between the two confirmations of a
  Sperrauftrag: `A03` for a Stornierung received at latest the day before,
  `A04` for a later one (EBD 4.3 Kap. 6.14.1, Prüfschritte 4 and 5). Only the
  fitting code is offered and taken.
- While a reported outcome is on its way to makod, a confirmation answers
  `409 report_under_way`; a refusal is taken.
- A confirmation given at makod directly in that time ends the order as
  `cancelled`. An execution is kept beside it, as described under *An execution
  after the withdrawal*.

An answer given at makod directly moves the queue the same way, because the
queue follows makod's notices.

### Timing — four clocks, all published

GPKE Teil 2 Kap. 3.5.1.2 / 3.5.2.2 (BK6-24-174 Anlage 1b) and, for Gas,
AWH Sperrprozesse Gas V1.0 Kap. 3.2.2 / 3.3.2 state these deadlines, counted in
Werktagen on the BDEW-MaKo calendar:

| Clock | Frist | Tracked by |
|---|---|---|
| **ORDRSP** 19116 / 19117 answering the order | „spätester ÜT ist der 1. WT nach dem ÜT" (Prozessschritt 2) | `antwort_faellig_at` |
| **ORDRSP** 19128 / 19129 answering a Stornierung | 1 WT | `storno_faellig_at` |
| **The physical act** | „…spätestens innerhalb von 6 WT nach dem frühestmöglichen Sperrtermin" (Prozessschritt 1) | `ausfuehrung_faellig_am` |
| **IFTSTA 21039** | „spätester ÜT ist der 1. WT nach dem Abschluss des Sperrauftrags" (Prozessschritt 5) | `iftsta_faellig_am` |

`/stats` reports `antwort_offen`, `antwort_ueberfaellig` and
`stornierung_offen` for the answers, `overdue_pending` for the Lieferant's own `DTM+203` / `DTM+469`
and `frist_ueberschritten` for the regulatory window; a pending order past its
6 WT is announced once as `de.mako.sperr.ausfuehrung.ueberfaellig`. The
Vorlauffristen the *Lieferant* owes — 6 WT before the frühestmöglicher
Sperrtermin, **12 WT** before a termingebundener one (Prozessschritt 1) — are
recorded as `vorlauffrist_eingehalten` and counted as `vorlauffrist_verletzt`,
and proposed as the Antwortcode, never refused on their own. For a market order, `created_at` is the original CloudEvent occurrence. Both the recorded finding and the MSB window use its Berlin date, including when the webhook arrives late or is delivered again.

### `[policy] msb_vorlauf_lesart` {#policy-msb-vorlauf-lesart}

Without a generelle Zustimmung of the MSB, the Sperrtermin is „vom NB so festzulegen,
dass dem MSB noch eine fristgerechte Antwort auf Anfrage vor dem Sperrtermin
möglich ist (s. dazu Fristen der SD-Schritte 3 und 4)" (BK6-24-174 Anlage 1b
Kap. 3.5.1.2 Nr. 2, S. 106). Whether the Fristen of Nr. 3 and Nr. 4 add up is
the operator's reading:

| `msb_vorlauf_lesart` | Earliest Sperrtermin | Reading |
|---|---|---|
| `additiv` (default) | 6 WT after the order arrived | Anfrage ≥ 3 WT before the Sperrtermin (Nr. 3, S. 106), then the MSB's 3 WT to answer (Nr. 4, S. 107) |
| `wortlaut` | 3 WT after the order arrived | Nr. 3 alone; the answer only has to be possible before the Sperrtermin |

`GET /api/v1/sperr-orders` and `GET /api/v1/sperr-orders/{id}` state it per
Sperrauftrag as `msb_fenster`: the date asked for, `fruehester_sperrtermin`,
`eingehalten` and the `lesart` triple. processd records no Zustimmung, so the
field is stated, not enforced.

„Der NB führt bis zu zwei Sperrversuche innerhalb eines Sperrauftrags durch"
(Prozessschritt 5). `PUT .../fail` records the first unsuccessful visit and
leaves the order `pending`; the second closes it, as does `endgueltig: true` for
a legal or factual impossibility. An Entsperrauftrag stays open across further
visits until restoration succeeds or an impediment is confirmed (GPKE Teil 2
ch. 3.5.2.2, step 4, p. 111).

| Field of a report | Rule |
|---|---|
| `bisherige_versuche` | How many visits the reporter saw on the order. Send it with every report: another count answers `409 visit_already_reported`, so a repeat after a lost reply is no second visit. |
| `executed_at` | The actual time. In the future it answers `422 executed_at_in_future`, before the Lieferant's order (`beauftragt_at`, `DTM+137`) `422 executed_at_before_order`. |
| `reason` | At most the 2560 characters of the IFTSTA's `FTX+ACB`, else `422 reason_too_long`. Quotation marks, dashes and `€` are sent as `"`, `-` and `EUR`. |
| `responsible` | Whom the visit is put down to: `customer`, `contractor`, `operator` or `nobody`. The open order shows it with `letzter_versuch_grund`. |
| `msb_refused: true` | The MSB refused the Sperrung: nobody goes, and the Lieferant is told `Z32`. |
| `pruefschritt_code` | The EBD code of the terminal outcome of a market-linked order. |

### Carried out by another system

A workforce tool, an ERP or a contractor's portal works the queue over the
same routes and events; nothing here knows which.

- **Its reference.** `external_ref` is one opaque string, unique per tenant:
  given on `POST /api/v1/sperr-orders`, or attached to an order that came from
  the market with `PUT /api/v1/sperr-orders/{id}/external-ref`. Every
  `de.mako.sperr.*` event of the order echoes it, and
  `GET /api/v1/sperr-orders?external_ref=` finds the order.
- **When to go.** `de.mako.sperr.auftrag.faellig` is announced once on the day a
  confirmed order may be carried out: its requested date, or at once for an order
  that names none — an Entsperrauftrag is owed „unverzüglich" (§ 41f Abs. 7 EnWG).
  It carries the Sparte, the Treffpunkt, both dates, `ausfuehrung_faellig_am` and the
  Arbeitszeit, so the visit is planned from the event alone. `?due=true` lists
  the same orders.
- **Which came first.** A cancel, or a report, that reaches an order no longer
  pending answers `409 order_not_pending` with `status` and `executed_at`.
- **An execution after the withdrawal** is accepted, not refused: the supply
  was interrupted whatever the queue says. `execute` answers `202` with
  `conflict: "executed_after_cancel"`, the order stays `cancelled` and shows
  the report and the `conflict`, `de.mako.sperr.ausfuehrung.nach-storno` announces
  it, and no IFTSTA is queued — which Auftragsstatus a withdrawn order owes is
  a person's decision.

### Reporting the outcome

`PUT /api/v1/sperr-orders/{id}/execute` and `.../fail` claim a pending order
once. A successful visit records its completion time. A failed visit records
the reason. The field report identifies the order, MaLo, LF and operation.

A `202` response can record an attempt, a terminal outcome or an execution
after withdrawal. For a terminal market order the same transaction queues a
command to makod under `processd-sperr-iftsta-<order>`. `iftsta_dispatched_at`
and `iftsta_ref` record acceptance by makod. An operator-created order closes
locally with `204`.

The outbox retries the command with backoff. `iftsta_attempts` and
`iftsta_last_error` expose delivery to makod. A sweep announces
`de.mako.sperr.iftsta.ausstehend` when the command is dead-lettered or its
deadline passes. Inspect the error before requeueing.

Where makod refuses the report for good, report the outcome at makod directly
(`gpke.sperrung.ausfuehrung.melden`, `geli.sperrung.ausfuehrung.melden`). The
order takes over the status and time makod reported, and nothing is owed any
more.

### Emitted events

All go through the transactional outbox in the transaction of the state change.
The shared subscription module fans each one out to the webhook endpoint
`default` — `[sperr] erp_webhook_url`, signed with `erp_hmac_secret` — and to
every endpoint an `ADMIN` registers at `/api/v1/webhooks/endpoints`, as
[Standard Webhooks](https://www.standardwebhooks.com/) deliveries with a log,
replay and `GET /api/v1/events` as a feed. Without a URL startup warns: the
notices then reach only the registered endpoints.

| CloudEvent | Emitted when |
|---|---|
| `de.mako.sperr.auftrag.eingegangen` | An order entered the queue, from ORDERS or an operator |
| `de.mako.sperr.auftrag.beantwortet` | The Lieferant has its answer: Bestätigung or Ablehnung, with the code |
| `de.mako.sperr.stornierung.eingegangen` | The Lieferant asks to cancel; the order is held back until this is answered |
| `de.mako.sperr.auftrag.faellig` | The day a confirmed order may be carried out has come; once per order |
| `de.mako.sperr.ausgefuehrt` | Carried out — IFTSTA `Z14` |
| `de.mako.sperr.versuch.gescheitert` | The **first** Sperrversuch failed and the order stayed `pending` |
| `de.mako.sperr.fehlgeschlagen` | Not carried out — IFTSTA `Z13`, or `Z32` after the MSB's refusal, with the Prüfschritt code |
| `de.mako.sperr.storniert` | A pending order was withdrawn; no IFTSTA |
| `de.mako.sperr.ausfuehrung.ueberfaellig` | The 6-WT execution window closed with the order still open. The sweep claims each overdue order once, including across worker replicas. |
| `de.mako.sperr.ausfuehrung.nach-storno` | An execution was reported for an order withdrawn beforehand |
| `de.mako.sperr.iftsta.ausstehend` | The command to makod is dead-lettered or its deadline has passed |

Each type's `data` has a published schema, linked from the
[event catalog](@/docs/reference/events.md). `agentd`'s `sperrd-agent`
subscribes to the `de.mako.sperr.*` glob. All five
Sperrauftrag Cedar actions require the `NB` role and a tenant match;
`tests/it/sperr/authorization_guard.rs` fails the build if a handler loses its
`Claims` extractor or Cedar check.

## Feldaufträge (NB or MSB role) {#feldauftraege}

A Feldauftrag is work that needs a person on site. Any workforce tool can take
it: the tool subscribes to `de.mako.feld.*`, reads and plans orders over REST,
and posts what came of the visit. processd plans no routes and holds no staff.
A Sperrung has [its own queue](#sperr-entsperrauftrag-queue-nb-role), a meter
reading [edmd's](@/docs/services/edmd.md).

### Where an order comes from

- **The market.** When the MSB confirms an Auftrag Änderung der Technik
  (ORDERS 17011) with ORDRSP 19005, processd opens a `technikaenderung` with the
  Messlokation, the ordered Produkte and the confirmed period. Before the
  confirmation nobody is sent.
- **A person or an ERP**, with `POST /api/v1/feldauftraege`. The order needs a
  MaLo-ID, a MeLo-ID, or a street and a town.

```bash
curl -X POST "$PROCESSD/api/v1/feldauftraege" \
  -H "Authorization: Bearer $TOKEN" -H "Content-Type: application/json" \
  -d '{"art": "zaehlerwechsel", "rolle": "MSB", "sparte": "STROM",
       "einsatzort": {"malo_id": "51238696012", "bundesland": "BY"},
       "fenster": {"spaetestens_am": "2027-05-27", "quelle": "Eichfrist"},
       "external_ref": "WT-4711"}'
```

`external_ref` is the tool's own reference and unique per tenant, so creating
the same order twice answers `409 external_ref_taken`. `?external_ref=` finds
the order.

### The next step

Every order says what it waits for in `schritt` and until when in
`schritt_faellig_at`:

| `schritt` | The order waits for | Due |
|---|---|---|
| `planen` | somebody to take it or set an appointment | end of `letzter_arbeitstag`, else of `spaetestens_am` |
| `besuch` | the visit | end of the appointment, else as above |
| `melden` | the result: the appointment or the window is over | as `besuch` |
| `klaeren` | a person: makod refused the report on a market order | – |

The list puts a refused report first, then the earliest due. `?schritt=` narrows
it to one step, `?zu_tun=true` to the three that wait for a person here, and
`?rolle=` to one of the caller's Marktrollen. The MCP tool `list_feldauftraege`
is the same read. In the Desk, the Netzbetreiber and the Messstellenbetreiber
work them under [**Feldaufträge**](@/docs/guide/desk/index.md).

### Kinds and their results

`GET /api/v1/feldauftraege/arten` lists every kind with the JSON Schema of its
result. A tool that builds its form from the schema handles a new kind without
a release.

| `art` | Work | `angaben` of a result `erledigt` |
|---|---|---|
| `zaehlereinbau` | A meter where there was none | `eingebaut` |
| `zaehlerwechsel` | One meter for another | `ausgebaut`, `eingebaut` |
| `imsys_einbau` | An intelligentes Messsystem | `eingebaut`, `smgw_id`, `gateway_erreichbar`; `ausgebaut` where there was a meter |
| `inbetriebsetzung` | A connection or plant goes into operation | `in_betrieb_seit` |
| `technikaenderung` | The metering equipment is changed | `ausgefuehrt`; `geraetenummern` where any was installed |

`eingebaut` and `ausgebaut` name the `geraetenummer` and its `zaehlerstaende`,
each an `obis` and a `stand` as a decimal string (`"12.5"`).

### Planning the visit

`PUT /api/v1/feldauftraege/{id}/planung` sets `external_ref` and `termin`; an
absent field is taken back. The status follows: `terminiert` with an
appointment, `vergeben` with a reference alone, `angelegt` with neither.

`fenster` states the first and last day, what sets them (`quelle`) and
`letzter_arbeitstag`: the last Monday to Friday in the window that is no public
holiday in the Land of the visit. Without a `bundesland` a holiday of any Land
counts. An appointment outside the window answers `422 ausserhalb_fenster`.
A visit made after the window is still reported, with its real day.

### Reporting the result

```bash
curl -X POST "$PROCESSD/api/v1/feldauftraege/$ID/ergebnis" \
  -H "Authorization: Bearer $TOKEN" -H "Content-Type: application/json" \
  -d '{"ausgang": "gescheitert", "besuch_am": "2027-01-05", "bericht": "WT-4711/2",
       "grund": "kein_zugang"}'
```

- `gescheitert` means that no further visit is planned. For another try, move
  the appointment instead.
- `grund` is `kein_zugang`, `keine_kommunikationsverbindung`,
  `mapping_nicht_umsetzbar` or `sonstiges`, the last with a `bemerkung`.
- `besuch_am` is the day somebody was there. On a market order a day before the
  window answers `422 besuch_vor_fenster`; a later one than its last day is
  taken as it is.
- A result that breaks the schema is refused whole: `422 ergebnis_ungueltig`
  lists every place under `fehler`, as a JSON Pointer and a message.
- The same result sent again is answered like the first time. A different one
  answers `409 auftrag_abgeschlossen`.

A result on a market order commits together with the command that tells makod
(`wim.technik-aenderung.ausfuehrung-melden`). A failure reaches the ordering NB
or LF as IFTSTA 21027 or 21025. `meldung` says where that report stands:
`unterwegs`, `zugestellt`, or `abgewiesen` with makod's reason in
`meldung_fehler`. A report made at makod directly closes the order too.

### Withdrawing an order

`PUT /api/v1/feldauftraege/{id}/stornierung` withdraws an order opened by hand,
with a `grund`. A market order answers `409 auftrag_vom_markt`; it ends with its
result.

A result that comes in after the withdrawal is answered `202` and kept in
`ergebnis_nach_storno` for a person. It reaches no other order at the location
and no market process.

### Events

`data` is always the order as it stands, as `GET /api/v1/feldauftraege/{id}`
answers it. Each event commits with its change and goes to every endpoint
registered at `/api/v1/webhooks/endpoints`.

| CloudEvent | Emitted when |
|---|---|
| `de.mako.feld.auftrag.angelegt` | An order was opened |
| `de.mako.feld.auftrag.geaendert` | Its reference or appointment changed |
| `de.mako.feld.auftrag.erledigt` | The work is done |
| `de.mako.feld.auftrag.gescheitert` | It is not done and nobody goes again |
| `de.mako.feld.auftrag.storniert` | It was withdrawn |
| `de.mako.feld.ergebnis.nach-storno` | A result came in after the withdrawal |

---

## Configuration reference

`processd` reads a TOML file (`PROCESSD_CONFIG`, default `./processd.toml`);
`"env:VAR_NAME"` values defer secrets to the environment, and any key can be
overridden by `PROCESSD_<SECTION>__<KEY>` (e.g. `PROCESSD_DATABASE__URL`).
Unknown keys are refused, and a config error names every offending field.
`cargo test -p processd --test it -- published_config` parses the block below.
`just test-processd-db` runs the DB suites — the approval queue, the read
model's sweeps and rebuild, the webhook fan-out, the Sperrauftrag queue and the
Feldaufträge.

### Full `processd.toml` reference

```toml
[http]
addr = "0.0.0.0:8580"          # default

[database]
url       = "env:DATABASE_URL"  # required
pool_size = 10                  # default

[identity]
tenant     = "stadtwerke-musterstadt"           # required, non-empty — the data-isolation key
# One list per Marktrolle, one MP-ID per Sparte (99… Strom, 98… Gas), each
# matching a makod.toml [[party]]. A role this deployment does not act in stays
# empty; at least one is set, and no MP-ID is in two lists (Allgemeine
# Festlegungen 6.1d Kap. 2.13).
nb_mp_ids  = ["9900357000004", "9800357000004"] # NB, Neuanlage, EoG modules
lf_mp_ids  = ["9900357000028", "9800357000028"] # LF module
msb_mp_ids = ["9900357000035", "9800357000035"] # MSB and ESA modules
# required, [] included — the affiliated Lieferanten beyond the own
# lf_mp_ids, which count as affiliated anyway. Their Anmeldungen are held for
# a person and grouped as affiliate in the § 7a Abs. 5 EnWG evidence.
verbundene_lieferanten = ["9912345000005"]

[makod]
url     = "http://makod:8080"   # required
api_key = "env:MAKOD_API_KEY"   # required

[marktd]
url     = "http://marktd:8180"  # required
api_key = "env:MARKTD_API_KEY"  # required

# Optional. The LF and MSB modules read contract facts from it; without it
# every contract fact is `Unbekannt` and the decisions asking one escalate.
[vertragd]
url     = "http://vertragd:9780"
api_key = "env:VERTRAGD_API_KEY"

[webhook]
inbound_secret = "env:INBOUND_WEBHOOK_SECRET"   # required unless allow_insecure_no_auth
# marktd delivers to processd through processd's entry in its own
# [[subscriptions.endpoints]] — url http://processd:8580/webhook, this secret,
# and every type processd reads (see marktd's „Fan-out"); processd registers
# nothing.

[nb]
auto_accept              = false  # true → dispatch bestaetigen automatically on Accept
gas_bearbeitungsfrist_wt = 3      # AWH GeLi Gas 2.0 Kap. 2.2
einsd_url                = ""     # EEG-/KWKG-Register; without it every 55077 escalates
einsd_api_key            = ""

[lf]
auto_respond = true   # false → every inbound LF process routed to approval_queue
# NB MP-IDs whose area this supplier is Grund-/Ersatzversorger in (E_0615
# Prüfschritt 20). Empty → every 55013 / 44013 escalates.
grundversorgungs_netzgebiete = ["9900000000001"]
eog_auto_respond = false          # E_0615 / E_3008 dispatch, on top of auto_respond
# SG10 CCI+Z36 on a 55014: ZC9 §38 Ersatzversorgung, ZD0 §36 Grundversorgung,
# ZE3 vertragliche Ersatzbelieferung. Unset → an automatic Zustimmung is queued.
eog_versorgungsart = "ZD0"
# SG6 DTM+Z20 on a 44014 — this supplier's E/G billing interval in months:
# 1, 3, 6 or 12 (UTILMD MIG Gas G1.2). Required with eog_auto_respond in a Gas
# build; unset → an automatic Gas Zustimmung is queued.
eog_abrechnungsintervall_monate = 12

# The Bilanzkreise an answer (and a start-supply default) may name, by Sparte,
# Bilanzierungsgebiet and regime. Omit `bilanzierungsgebiet` for the Sparte's
# fallback row; eeg/kwkg are Strom only; no table → every 55607 escalates.
[[lf.bilanzkreise]]
sparte = "strom"
bilanzierungsgebiet = "11YN-BG-EON----A"
eeg      = ["11XBK-EEG------Q"]
kwkg     = ["11XBK-KWKG-----N"]
standard = ["11XBK-STD------Y"]

[msb]
auto_accept       = false   # true → dispatch the MSB-Wechsel Bestätigung

[esa]                                 # WiM Teil 2 Kap. 4 — the MSB's answers to an ESA
auto_accept                = false    # true → dispatch the E_0256/E_0257/E_0254 Zustimmungscode
auto_reject                = false    # true → dispatch a deterministic Ablehnungscode
accept_after_bindungsfrist = false    # E_0256 Prüfschritt 2 — a commercial decision

[eog]                                     # §36/§38 EnWG gap closure (NB role)
auto_activate             = false         # true → dispatch gpke.eog.anmelden on gap-detected
default_transaktionsgrund = "ZT6"         # SG4 STS DE9013 for automatic Anmeldungen
warn_days_before_expiry   = 14            # §38 Abs. 4 3-month warning lead
# notify_webhook_url      = "https://erp.example/hooks/eog"   # ersatz-auslaufend CloudEvents
# notify_webhook_secret   = "env:EOG_WEBHOOK_SECRET"

[obs]                               # the process read model's de.mako.obs.* producers
# Target for de.mako.obs.deadline.approaching and de.mako.obs.stp.parity.alert, in
# production marktd's event ingest; omit to disable both sweeps.
outbound_url        = "http://marktd:8180/api/v1/mako/events"
outbound_secret     = "env:PROCESSD_OBS_OUTBOUND_SECRET"  # HMAC; the target's inbound secret
deadline_sweep_secs = 900     # default
deadline_warn_hours = 24      # alert when an Antwortfrist is within this many hours
parity_sweep_secs   = 86400   # default
parity_threshold_pp = 5.0     # the operator's own escalation threshold, not a regulatory one
parity_window_days  = 90      # parity look-back window

[sperr]                             # NB Sperrauftrag queue — de.mako.sperr.* to the ERP
# erp_webhook_url = "https://erp.internal/hooks/sperr"     # the webhook endpoint `default`
# erp_hmac_secret = "env:PROCESSD_SPERR_ERP_HMAC_SECRET"   # required with erp_webhook_url

[subscriptions]                     # endpoints registered at /api/v1/webhooks/endpoints
retention_days = 7                 # default — how long delivered events stay replayable
# allow_loopback = true             # `just dev`'s local receivers; never in production
# proxy = "http://egress:3128"       # the only way out; it must refuse internal addresses

[policy]
msb_vorlauf_lesart = "additiv"      # or "wortlaut" — the Sperrtermin without MSB-Zustimmung

# Required unless allow_insecure_no_auth = true.
[oidc]
issuer   = "https://login.microsoftonline.com/{tenant-id}/v2.0"
audience = "api://mako-processd"
# jwks_refresh_secs = 300       # default

# [mcp]                 # optional /mcp bearer keys beside OIDC
# api_key = "env:PROCESSD_MCP_API_KEY"
# [[mcp.named_keys]]    # one named key per agent, so audit logs say which
# name    = "agentd"
# api_key = "env:AGENTD_MCP_KEY"
# roles   = ["NB"]      # required
```

| Flag / Env var | Default | Description |
|----------------|---------|-------------|
| `--check` | — | Probe the running instance's `/health/ready` on loopback and exit 0/non-zero (container HEALTHCHECK) |
| `PROCESSD_CONFIG` | `processd.toml` | Path to the config file |
| `RUST_LOG` / `LOG_LEVEL` | `info` | Log level |
| `OTEL_EXPORTER_OTLP_ENDPOINT` | — | OTLP endpoint; unset disables tracing export |

---

## Klärfälle {#klaerfaelle}

One case per message mako could not bring to its end, with a cause, an action
and a due date from code tables — never from a model (`src/klaerfall.rs`):

| Origin | Signal | Cause (code table) | Key |
|---|---|---|---|
| `aperak` | `de.mako.engine.aperak.rejected` | ERC code → `mako_engine::erc::recommended_action` | the rejected message |
| `dead_letter` | `de.mako.engine.dead-letter.recorded` | reason → `mako_engine::dead_letter::action_for_label` | the message, else `dead-letter:<reason>` |
| `refusal` | `de.mako.engine.process.completed` whose Antwortcode refuses (`outcome = rejected`, or the code's cluster in its list) | the code in its tree, worded by `mako_pruefung::codes::lies` | the process |
| `frist_missed` | `de.mako.engine.antwortfrist.abgelaufen` | the lapse | the process |
| `operator_decision` | an `approval_queue` row, opened in the enqueue's transaction | the Freigabe | the process |

- **Key.** The message and the MP-ID that sent the signal (`partner_mp_id`): an
  APERAK from another partner citing the same reference opens that partner's own
  case. A dead letter that names no message keys on its reason, so a flood from
  one partner is one case.
- **Further signals.** A signal for the same key, from any origin, attaches to
  the open case (`occurrences`, `origins`), and the first cause stands. Once the
  case is closed, the next signal opens a new one.
- **Frist.** `due_at` is the process's Antwortfrist from the read model, or null
  for „keine Frist". `operator_window_ends_at` is the Freigabe's `expires_at`,
  the Frist less an hour. A case whose Freigabe expired stays open and reads
  `overdue` once its Frist passed.
- **Content.** Only codes are stored, never a counterparty's free text;
  `bedeutung` is the BDEW's own wording.

**Correction.** `korrektur` names the correcting command only where mako's
outbound answer is one a Freigabe sends: a pending Freigabe proposes its
approve command, an answer the counterparty refused by APERAK is re-sent from
the decided Freigabe; `erlaubt` is the Freigabe's approve/reject pair. Every
other case has `korrektur: null` and escalates.

**Working a case.**

- **Read.** `GET /api/v1/klaerfaelle`, `GET /api/v1/klaerfaelle/{id}` (with its
  `verlauf`), MCP `list_klaerfaelle` and `get_klaerfall` return a case whose
  process mako ran in one of the caller's Marktrollen. Another role's case reads
  as absent; a case on no process is for `ADMIN` alone.
- **Find.** The list is paged like the queue (`limit`, `nach` / `weiter`,
  `gesamt`) and filters by `partner_mp_id`, `ursache_code` and
  `originating_process_id`; a filter that does not parse is
  `400 invalid_case_filter`. `gruppen` names the most frequent causes per partner
  with their `anzahl`.
- **Assign and close.** `POST …/assign` (`{ "assignee": … }`, null releases) and
  `POST …/resolve` (`{ "begruendung": … }`, required) change no market state.
- **Correct and send.** `POST …/dispatch` (`{ "befehl"?, "begruendung"?,
  "antwort"? }`) sends `korrektur.befehl`, or another command of `erlaubt` with a
  `begruendung`.

`/dispatch` takes the Freigabe decision path: a pending Freigabe is decided by its
own approve or reject route, and a refused answer is rebuilt with
`decision_body` and checked against its tree and by makod before it is sent.

| Refusal of `/dispatch` | Cause |
|---|---|
| `422 begruendung_required` | another command of `erlaubt` without a reason |
| `422 command_not_allowed` | a command outside `erlaubt` |
| `422 no_correction` | the case has no correction |
| `422 pruefung_abgelehnt` | makod's check refused the answer; the case stays open |

Deciding a Freigabe on the queue routes closes its case too. Every step appends
to `klaerfall_verlauf` with the authenticated principal, the proposal beside the
command sent, and the reason. A body naming `decided_by` is refused.

**Equal treatment.** `GET /api/v1/audit/gleichbehandlung` adds `klaerfaelle`:
per class of the initiating Lieferant (`affiliate`, `third_party`,
`unattributed` — a case on no process or on a process no Lieferant initiates),
the cases opened in the year, those closed and the median time to resolve. The
three sum to the cases opened; § 7a Abs. 5 EnWG does not name Klärfälle, so
this is supporting evidence.

## MCP tools

`/mcp` (Streamable HTTP) takes an OIDC token or an `[mcp]` API key. The
transport checks `use-mcp`, then each `tools/call` against the tool's own Cedar
action; a tool with no mapped action is refused `403`. `approve_queue_entry` /
`reject_queue_entry` stamp the verified caller as `decided_by` (an
unattributable decision is refused) and call processd's own
`POST /api/v1/queue/{id}/approve` / `/reject` over the loopback, so the REST
handler's `decide-queue` check runs as well. A decision is posted as
`application/json` and nothing else — a cross-site form cannot send it — and
one that states `body_sha256` (from `rehearse_decision`) is refused `412
stale_body` when the body it would dispatch is another.

Every check runs before the entry is claimed, so a refused decision leaves it
pending and marks nothing: processd's own (the frozen answer, the facts the
command needs, the Antwortcode against the entry's Entscheidungsbaum, the body
shown), then makod's pre-send check on exactly the message the decision
dispatches (`POST /api/v1/probe/{command}`). A refusal is `422
pruefung_abgelehnt` with makod's sentence, `stufe` and the profile `regeln`; a
body makod did not rehearse is `422 nicht_geprueft` with makod's `code`. So
no body the gate has not passed is approved — whoever proposed it, with agentd
switched off as well. makod grants the rehearsal with `ActOnBehalf`
(`[authz] act_on_behalf`). The MCP tools return the route's refusal body as
the tool error.

| Tool | Cedar action | Description |
|------|------|-------------|
| `get_policy` | `use-mcp` | The operator policy and posture this deployment runs under, as `GET /api/v1/policy` serves it |
| `list_decisions` | `read-decisions` | Last N Anmeldung decisions with ERC codes and affiliate flag |
| `get_decision` | `read-decisions` | Single Anmeldung decision by `process_id`, its Antwortcode with tree and BDEW wording |
| `get_stp_rate` | `read-decisions` | Typed `{ stp_rate, window_days, target, compliant }`: the Anmeldung STP rate over N days against processd's own 95 % operating target, `null` when nothing was decided |
| `get_stp_breakdown_by_erc` | `read-decisions` | Refusals per Entscheidungsbaum and Antwortcode, each with the BDEW wording |
| `list_affiliate_decisions` | `read-decisions` | Decisions involving affiliated suppliers (Gleichbehandlung evidence) |
| `list_pending_approvals` | `read-queue` | Typed `{ freigaben, gesamt, weiter }`, pending only unless `status` says otherwise, earliest `expires_at` first; filters `marktrolle`, `process_id` (one process's Freigaben), `malo_id`, `pid`; paged by `nach`, `limit` ≤ 200. Each `Freigabe`: `grund` (`code`, `params`, `finding`), `art` (`gehalten` with its frozen `antwort`, or `eskaliert`) and per action the codes its tree allows (`codes_freigeben`, `codes_ablehnen`) |
| `get_queue_entry` | `read-queue` | One `Freigabe` by UUID |
| `approve_queue_entry` | `decide-queue` | Dispatch the entry's answer; takes `antwort_code` / `antwort_tree` / `antwort_codeliste` / `bemerkung` for an escalation, and the E/G facts the entry lists as missing |
| `reject_queue_entry` | `decide-queue` | Dispatch the refusal with the operator's `antwort_code`, or `bemerkung` as the Begründung |
| `rehearse_decision` | `read-queue` | A decision rehearsed with the route's own checks: `urteil` `besteht` with the makod `command`, `payload` and `body_sha256`, `abgelehnt` with `grund` (`code`, text, tree), or `ohne_nachricht`; claims and sends nothing |
| `get_counterparty_record` | `read-counterparty` | Typed `CounterpartyRecord`: one counterparty's Akte in one role over a Berlin period, kept to the caller's Marktrollen |
| `list_counterparties` | `read-counterparty` | Every counterparty and role that owed answers in a period, most late and unanswered first, kept to the caller's Marktrollen |
| `get_process` | `read-process` | Full process projection — state, deadline, `deadline_source`, ERC code, the counterparty's Antwortcode with its list and `bedeutung` |
| `list_processes_by_family` | `read-process` | Filter a family by state, document, transaction and answer responsibility. The structured result sets `saturated` when more rows match. |
| `list_open_processes` | `read-process` | Open processes with given PIDs, earliest Frist first, a keyset page at a time (`nach` / `weiter`) |
| `count_open_processes` | `read-process` | The same filter counted: open in total, Fristen ending before the Berlin day does, and the earliest of them |
| `list_overdue_processes` | `read-overdue` | Past the business Antwortfrist, most urgent first; reports `saturated` |
| `get_kpi_report` | `read-kpi` | Typed per-PID KPIs for a `YYYY-MM` month, both clocks separately, and `eingriff` — the ended processes by their most human actor, with its `definition` |
| `list_klaerfaelle` | `read-case` | Typed `{ klaerfaelle, gesamt, gruppen, weiter }`: the open Klärfälle, the earliest `due_at` first, and the most frequent causes per partner; filters `partner_mp_id`, `ursache_code`, `originating_process_id`; paged by `nach`, `limit` ≤ 200. See [Klärfälle](#klaerfaelle) |
| `get_klaerfall` | `read-case` | Typed `KlaerfallAkte { klaerfall, verlauf }`: one case with its history |
| `assign_klaerfall` | `assign-case` | Take a case (`assignee`) or release it, over `POST …/assign` |
| `resolve_klaerfall` | `resolve-case` | Close a case without a market message, `begruendung` required, over `POST …/resolve` |
| `dispatch_klaerfall` | `dispatch-case` | „Korrigieren & senden" over `POST …/dispatch`; the route also checks `decide-queue` in the Freigabe's Marktrolle |
| `get_parity_report` | `read-kpi` | § 7a Abs. 5 parity; `gap_pp` = affiliate − third_party |
| `get_process_stp_rate` | `read-kpi` | Typed: completions over the processes that **ended** in the window, `null` when none did |
| `list_feldauftraege` | `read-feldauftrag` | The Feldaufträge of the caller's Marktrollen with each order's next step |
| `list_sperr_orders` | `read-sperr-order` | The Sperrauftrag queue with each order's next step (NB build) |
| `get_sperr_order` | `read-sperr-order` | One order, with its answer, its Stornierung and the IFTSTA state |
| `get_sperr_stats` | `read-sperr-order` | Counters, incl. `antwort_ueberfaellig`, `stornierung_offen` and `iftsta_stuck` |
| `list_due_orders` | `read-sperr-order` | The field-dispatch list: confirmed, not held by a Stornierung, and due; with the Treffpunkt |
| `list_webhook_endpoints` | `manage-subscription` | The webhook endpoints, as `GET /api/v1/webhooks/endpoints` lists them; secrets never |
| `list_webhook_deliveries(id)` | `manage-subscription` | One endpoint's deliveries, as `GET /api/v1/webhooks/endpoints/{id}/deliveries` lists them |

Guided prompts ship alongside them — `triage-nb-rejection`,
`investigate-stp-drop`, `triage-msb-wechsel`, `trigger-lieferbeginn`, the read
model's `audit-kpi` and `investigate-aperak-violation`, and in an NB build the
queue's `execute-sperrung` and `iftsta-sweep`. An agent key reading the
Sperrauftrag tools carries the `NB` role (`[mcp] api_key_roles` or a named
key's `roles`).

---

## Monitoring

These metrics carry `service="processd"`.

| Metric | Type | Description |
|--------|------|-------------|
| `mako_process_decisions_total{decision,pid}` | counter | NB STP decisions by outcome (`Accept`/`Reject`/`Escalate`) and PID (`55001`/`55077`/`55004`/`44001`/`44004`) |
| `mako_process_approval_queue_pending` | gauge | Processes waiting for an operator decision |
| `mako_process_approval_queue_overdue` | gauge | Pending entries past `expires_at` — the answer deadline has been missed |
| `mako_process_eog_open` | gauge | Ersatz-/Grundversorgung cases not yet closed (§ 36/§ 38 EnWG) |
| `mako_process_completions_total{pid,eingriff}` | counter | Processes that ended, once each, by their most human actor (`system`, `freigabe`, `freigabe-geaendert`, `person`) — the share that ran without a person is `eingriff="system"` over all |

`GET /obs/metrics` on the operations listener serves the read model's gauges, computed from the store on
each scrape: `processd_obs_process_projections_total`,
`processd_obs_open_processes_total`, `processd_obs_overdue_processes_total`
(open and past their Antwortfrist), and `processd_obs_db_pool_size` /
`processd_obs_db_pool_idle`. It is unauthenticated — restrict it at the ingress.

| Alert | Condition | Usual cause |
|---|---|---|
| STP rate | `Accept / total` < 90 % (target ≥ 95 %) | missing `malo_grid` records |
| Escalation share | `Escalate / total` > 5 % | grid or register coverage |
| Overdue | `mako_process_approval_queue_overdue` > 0 | a business answer Frist was missed |
| Decision latency | > 10 s | marktd connectivity |

---

## MSB module — WiM MSB-Wechsel STP

An NB build (`role-nb-strom` / `role-nb-gas`) answers 55042/44042 (Anmeldung
MSB) and 55051/44051 (Ende MSB); `role-msb` answers 55039/44039 (Kündigung MSB)
and 55168/44168 (Verpflichtungsanfrage). One handler serves both Sparten
because AWH WiM Gas 2.0 restates WiM Strom Teil 1 use-case for use-case. The
Prüfschritte are `mako_pruefung::msb`.

Refusals and the Bestätigung Ende MSB go out on their own. Every other
Bestätigung carries the answering party's record of the Messlokation, so it
waits in the queue with `stammdaten` named as the missing fact, even with
`auto_accept`.

```
de.mako.engine.process.initiated (PID 55039 / 55042 / 55051 / 55168)
  → GET marktd /api/v1/melos/{melo_id}          ← MeLo known?
  → GET marktd /api/v1/msb-rahmenvertraege/check ← Rahmenvertrag § 9 Abs. 1 Nr. 3 MsbG?
      (55042/44042: Sparte, NB, MSBN, Zuordnungsbeginn)
  → mako_pruefung::msb::pruefe_{anmeldung,abmeldung,kuendigung}
      Accept   → wim.geraetewechsel.bestaetigen (antwortcode) [Ende MSB, if auto_accept]
                 else approval_queue with the WiM Frist
      Reject   → wim.geraetewechsel.ablehnen (antwortcode from the process's EBD)
      Escalate → approval_queue with the WiM Frist
```

An operator states what the code asserts: `abweichender_termin` (`YYYY-MM-DD`)
beside `Z01`, `Z12` and `Z14`, and `kuendigungsfrist` beside the `Z12` of a
Kündigung — `03MQ`, or `03MT+0930` where the Frist runs to a day. The queue
entry lists each fact with the codes it belongs to (`nur_codes`), so the Desk
asks for it only there. A gMSB is never offered `Z01`: it commits to the
Zuordnungsende the inquiry names.

A Gas Kündigung or Anmeldung may name the meter, or for a Neuanlage only an
address, in place of the Messlokation (UTILMD AHB Gas 1.2 Kap. 6.1–6.2). Its
entry names the Gerätenummer and lists `melo_id` as a missing fact: the
operator finds the Messlokation and states it with the answer.

An order is read only when its `market_reference`, `own_role`, `own_mp_id`,
`partner_mp_id` and `vorgangsnummer` agree with one another and with its PID.
An order addressed to this deployment that does not is refused with `422
assignment_receipt_invalid`; one addressed to somebody else is ignored.

The Frist runs from the Übertragungstag in the CloudEvent's `time`, so a
redelivery does not restart it.

**Anmeldung MSB (55042/44042), `E_0201`/`E_2002`, answered by the NB** (WiM
Strom Teil 1 Kap. 2.3.2 Nr. 2; AWH WiM Gas 2.0 Kap. 3.5.2 Nr. 2):

| Check | Outcome on failure |
|---|---|
| Messlokation known to this NB | `ZC9` |
| Versicherung über die Beauftragung durch den AN vorhanden — `SG4 AGR+9:Z04`, or the Transaktionsgrund `ZJ4` | Escalate. `ZB6` is the operator's to send: an order that states no Versicherung does not say that there is none |
| Mindestvorlaufzeit eingehalten — 15 WT, 7 WT bei erstmaliger Einrichtung | `E17`, naming the earliest reachable Zuordnungsbeginn |
| Vertrag nach § 9 Abs. 1 Nr. 3 MsbG mit dem MSBN — `marktd` `msb-rahmenvertraege/check` for the order's Sparte, NB and MSBN, `abgeschlossen` and valid on the Zuordnungsbeginn | Escalate — `E_0201` publishes no code. The reason names `marktd`'s `befund`: no contract, one only `angeboten`, one `beendet`, or a Gas one still to be adapted to the Fassung GeLi Gas 3.0 Tenor 15 requires (`anpassung_erforderlich`); an order naming no NB or MSBN MP-ID escalates as an unknown Vertragslage. A `marktd` failure is a redelivery, never a finding |

The metering technology is not a ground: §5 MsbG gives the Anschlussnutzer a
free choice of MSB, §14 MsbG the right to switch.

**Ende MSB (55051), `E_0202`, answered by the NB.** A Zuordnungsende inside the
20-Werktage Mindestvorlauffrist is set to the nächstmögliche Zuordnungsende and
confirmed `Z01` (Kap. 2.4.2 Nr. 2). An Außerbetriebnahme (`Z33`) has no lead
time. An Aufhebung einer zukünftigen Zuordnung (`ZG9`, `ZH1`, `ZH2`) names the
confirmed Zuordnungsbeginn instead of an end and goes to an operator.

**Kündigung MSB (55039), `E_0200`, answered by the MSBA.** Every Prüfschritt is
about the MSBA's Messstellenbetriebsvertrag in `vertragd`
(`GET /api/v1/messstellenvertraege/{melo_id}/{msb_mp_id}`):

| Contract state | Outcome |
|---|---|
| `vertragd` unreachable or unconfigured | Escalate |
| `404` — this MSB holds no contract here | `ZC9` |
| `beendet_am` set | `Z29` |
| `kuendigung_zum` set | the Kap. 2.2.3 table — `E15`, `Z01` to an earlier date, or `Z34` |
| Live, requested date on or after `naechstmoeglich` | `E15` |
| Live, requested date inside the binding | `Z12`, naming `naechstmoeglich` and the notice period (`wirksame_kuendigungsfrist_monate`); without one it escalates |
| Live, no `naechstmoeglich` recorded | Escalate |
| „Nächstmöglicher Termin" requested (`DTM+471`) | `Z01`, naming the date |

`vertragd` derives `naechstmoeglich` from the notice period, capped by § 309
Nr. 9 lit. c BGB.

**Verpflichtungsanfrage (55168 / 44168).** Processd checks the signed receipt for the addressed gMSB. The NB’s transaction and its own SG4 DTM+76 fix the assignment end. A request received after the fifth preceding Werktag is refused on 55170 or 44170 with E17. The gMSB decides within one Werktag. An arrival before the eighth preceding Werktag is flagged for review. Approval and refusal retain the process ID and the original `market_reference`. Check the BGM document and IDE transaction before deciding between requests at the same MeLo. To confirm, select the JSON master-data export for the assigned Messlokation in the Desk. [WiM Strom Teil 1, chapter 2.4.2, steps 3–4, pp. 34–35](https://www.bundesnetzagentur.de/DE/Beschlusskammern/1_GZ/BK6-GZ/2024/BK6-24-174/Beschluss/BK6-24-174_WiM_Teil1_Lesefassung_korr.pdf?__blob=publicationFile&v=4#page=34) · [AWH WiM Gas 2.0, chapter 3.6.2, steps 3–4, pp. 31–32](https://www.bdew.de/media/documents/AWH-WiM-Gas_Version_2.0_20250804_final_1_dh7KDjj.pdf#page=31)


---

## Commercial price requests

On an ESA subscription, the Desk shows each held order or withdrawal separately. Check its document number and deadline before approving. Redelivery preserves the original decision.

For REQOTE 35001, 35002, 35004 and 35005, the MSB sees the request document, its sender and the delivery point in the Desk. Preview the complete QUOTES offer (UNH through UNT) before dispatch. For 35002, 35004 and 35005 you can instead submit the reviewed IFTSTA 21033 refusal. A refusal requires a verified requester role. The queue retains the original process ID and receipt time across redelivery. A pricing system can approve the same queue entry through `POST /api/v1/queue/{id}/approve` or send a refusal through `POST /api/v1/queue/{id}/reject`. Both accept the reviewed message in `nachricht`.

## MSB module — ESA Wertebestellung (WiM Teil 2 Kap. 4)

Serving an Energieserviceanbieter is a mandatory Zusatzleistung (§34 Abs. 2
S. 2 Nr. 10 MsbG), so `role-msb` always carries:

| Inbound PID | Process | Answered with | Frist | EBD |
|---|---|---|---|---|
| **35003** | Werteanfrage (REQOTE) | QUOTES 15003 / IFTSTA 21033 | 5 WT | `E_0252` |
| **17007** | Bestellung von Werten | ORDRSP 19011/19012 | 2 WT | `E_0256` |
| **39002** | Stornierung der Bestellung | ORDRSP 19013/19014 | 2 WT | `E_0257` |
| **17008** | Abbestellung von Werten | ORDRSP 19011/19012 | 2 WT | `E_0254` |

```
de.mako.engine.process.initiated (PID 35003 / 17007 / 17008 / 39002)
  → GET marktd /api/v1/esa/framework/{msb}/{esa}   ← Rahmenvertrag established?   (E_0256 Nr. 6)
  → GET marktd /api/v1/esa/consent-check           ← Einwilligung still valid?    (E_0256 Nr. 8)
  → GET marktd /api/v1/melos/{melo}/msb?at=        ← MSB assigned for the period? (E_0256 Nr. 7)
  → GET marktd /api/v1/malos/{malo}/buendel?at=    ← one MSB across the bundle?  (E_0256 Nr. 11)
  → mako_pruefung::esa::wertebestellung::pruefe_{anfrage,bestellung,stornierung,beendigung}
      Accept   → wim.wertebestellung.*-beantworten (Zustimmungscode) [if auto_accept]
                 else approval_queue with the WiM Frist
      Reject   → the same command with the tree's Ablehnungscode      [if auto_reject]
      Escalate → approval_queue with the WiM Frist
```

The code's Cluster picks the answer PID, so Accept and Reject share one command.
`[esa] auto_accept` and `auto_reject` both default to `false` and are separate:
a wrong Bestätigung commits the MSB to a delivery, a wrong Ablehnung denies a
mandated Zusatzleistung.

**The Werteanfrage is `E_0252`** („Anfrage prüfen", refusals `A02`–`A07`, EBD
4.3 Kap. 8.25.1), the MSB's tree. `E_0253` and `E_0258` are the ESA's checks of
the offer and the ORDRSP. A refusal goes out as
`wim.wertebestellung.anfrage-ablehnen` with the code in IFTSTA 21033 `STS+Z20+Z32` and the original REQOTE in `RFF+AAV` (IFTSTA AHB 2.1 ch. 6.8, pp. 36–38). A surviving Anfrage queues with its 5-WT window: the
Angebot's Bindungsfrist, start, prices and OBIS registers are commercial terms. Each quoted article carries its own setup, operating or transaction price. Backend offers (Z67) include OBIS registers. Smart-meter gateway offers (Z68) identify the requested product and omit those registers. [QUOTES AHB 1.1a, ch. 4.3, pp. 21–24](https://www.bdew-mako.de/api/downloadFile/12209#page=21)
`A02`–`A07` mean different things in `E_0252` and `E_0256`.

**The Messprodukt-Katalog.** Whether this MSB offers an optional Kapitel-4.6
product is stated in `marktd`'s `esa_messprodukt_katalog`
(`PUT /api/v1/esa/messprodukte/{msb_mp_id}`, dated, with separate flags for the
two Abo modes: `A04` declined Abo, `A05` declined one-shot). An absent row
escalates; only a catalogue that omits the product yields `A02`/`A04`/`A05`.
The seven Pflichtprodukte (BNetzA *Mitteilung Nr. 3*) are served whatever the
catalogue holds, from their dated cut-over (`9991 00000 077 1` and `078 9`:
„Optional ab 01.10.2023, Pflicht ab 06.08.2024").

**Gerätetechnik** (`E_0252` Nr. 6, `E_0256` Nr. 9) is judged on the union of
the Messlokation's registers:

| Rule | Source |
|---|---|
| A Kapitel-**4.6.2** product without an **iMS** cannot be served | UC 4.1.1 Vorbedingung: „Bei Übermittlung von Werten aus dem iMS: Alle … benötigten Messlokationen sind mit einem iMS ausgestattet." |
| A **direction** with no register | `Zaehlwerk.richtung` — `AUSSP` Verbrauch, `EINSP` Erzeugung |
| **Blindarbeit** with no Blindarbeit register | the OBIS **C group**: `1`/`2` Wirkarbeit, `3`–`8` Blindarbeit |

Still escalated: a ¼h Lastgang on a non-iMS meter (mako holds the
`Zaehlertyp`, not the RLM capability); no meter or no registers on record; an
unknown Abo start on a 17008 (`E_0254` Prüfschritt 2 compares against the
Bestellung's `DTM+203`, carried as `abo_beginn`).

---

## Who confirms a Steuerungsauftrag?

The MSB sends its decision to `makod` with the original transaction ID.
A positive answer requires the execution record. A product contract alone
cannot establish that a device performed an operation.

### Switch briefing

Open **Antwort des Altlieferanten** on the grid operator’s Lieferbeginn record.
Choose a point in the history or enter an RFC 3339 instant with its UTC offset.
The same evidence is available through `get_switch_briefing` and
`GET /api/v1/switches/{application_id}/briefing?as_of=…`. Supply the original
Anmeldung UUID. Each inquiry shows the former supplier, due time, receipt at
the grid operator, and when that evidence reached the read model.

A missing receipt leaves timeliness unknown. A recorded expiry counts as
confirmation even if a reply subsequently arrives late. A timely receipt
discovered after a recorded expiry requires review. The raw interchange is
available to an authorized caller by its archive reference. [GPKE Teil 2,
Kap. 2.1.2 Nr. 4, pp. 20–22](https://www.bundesnetzagentur.de/DE/Beschlusskammern/1_GZ/BK6-GZ/2024/BK6-24-174/Beschluss/BK6-24-174_GPKE_Teil2_Lesefassung.pdf?__blob=publicationFile#page=20)

Counts cover the application’s operator cases and the cases on its visible
inquiries. A case is explained when the related reply outcome is established.
A new case on the same partner and message after closure counts as reopened.
