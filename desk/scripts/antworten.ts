// The recorded service answers the Desk's browser checks and `npm run
// dev:fixtures` both run on: every typed tool answers in the shape its
// mcp.snapshot.json declares, makod's checklist and a rehearsal's verdict are
// desk/fixtures/, agentd's runs are the recorded streams (`aufzeichnung.ts`).
// No service has to run.

import { readFileSync } from "node:fs";
import type { IncomingMessage, ServerResponse } from "node:http";
import { resolve } from "node:path";
import { isDeepStrictEqual } from "node:util";
import billingWatch from "../fixtures/billing-watch.json" with { type: "json" };
import lfAkte from "../fixtures/klaerfall-lf.json" with { type: "json" };
import shadowReview from "../fixtures/shadow-review.json" with { type: "json" };
import supplierChanges from "../fixtures/supplier-change-previews.json" with { type: "json" };
import type { ProcessProjectionView } from "../src/data/gen/processd.ts";
import { lesen } from "../src/test-support/aufzeichnung.ts";
import { FELDAUFTRAEGE, feldSeite } from "../src/test-support/feldauftraege.ts";
import { AUFTRAEGE, seite } from "../src/test-support/sperrauftraege.ts";

const desk = resolve(import.meta.dirname, "..");
const FIXTURES = resolve(desk, "fixtures");

/** The Freigabe every check decides: one Anmeldung, the codes its two trees publish. */
export const FREIGABE = {
  id: "q-1",
  process_id: "p-1",
  pid: 55001,
  malo_id: "51238696012",
  marktrolle: "NB",
  grund: { code: "affiliate_held", params: { supplier: "9900077000006" } },
  art: "eskaliert",
  antwort: null,
  codes_freigeben: {
    ebd: "E_0623",
    codes: [{ code: "A51", bedeutung: "Zustimmung (Prüfschritt 60)" }],
  },
  codes_ablehnen: {
    ebd: "E_0622",
    codes: [
      { code: "A07", bedeutung: "Vorlauffrist wurde nicht eingehalten" },
      { code: "A02", bedeutung: "nimmt nicht an der Marktkommunikation teil" },
    ],
  },
  fakten_freigeben: [],
  fakten_ablehnen: [],
  bemerkung_freigeben: true,
  bemerkung_ablehnen: true,
  kann_freigeben: true,
  kann_ablehnen: true,
  status: "Pending",
  expires_at: "2026-11-05T10:00:00Z",
  created_at: "2026-11-04T08:00:00Z",
  decided_by: null,
  decided_at: null,
};

/** makod's checklist and a rehearsal's verdict, as makod answered them (desk/fixtures/). */
const fixture = (name: string): unknown =>
  JSON.parse(readFileSync(resolve(FIXTURES, name), "utf8"));
export const gasRehearsal = {
  malo_id: FREIGABE.malo_id,
  process_date: "20261231",
  transaktionsgrund: "E03",
};
const PROBE = fixture("probe-44004-abgelehnt.json");
/** agentd's answer to the Einrichtung's pre-fill run (desk/fixtures/, held to agentd). */
export const VORBELEGT = fixture("vorbelegen.json");

// What each typed tool answers, by name; any other read is a process's Verlauf, empty.
const ANTWORTEN: Record<string, unknown> = {
  list_unbilled_periods: billingWatch,
  summarize_billing_deadlines: {
    discovery: billingWatch.discovery,
    lieferanten: billingWatch.periods.map(({ lf_mp_id }) => ({
      lf_mp_id,
      owed: 1,
      overdue: 0,
      issued_on_time: 0,
      issued_late: 0,
    })),
  },
  einrichtung_checkliste: fixture("einrichtung-checkliste.json"),
  einrichtung_vorschlag: fixture("einrichtung-vorschlag.json"),
  list_pending_approvals: { freigaben: [FREIGABE], gesamt: 1 },
  list_klaerfaelle: { klaerfaelle: [], gesamt: 0, gruppen: [] },
  list_disputes: { disputes: [], count: 0, saturated: false },
  list_review_queue: { records: [], count: 0, saturated: false },
  list_parked_bookings: { buchungen: [], count: 0, saturated: false },
  list_open_processes: { prozesse: [], weiter: null },
  list_overdue_processes: { overdue: [], count: 0, saturated: false, limit: 500 },
  list_anmeldungen: { anmeldungen: [], gesamt: 0 },
  list_korrekturbedarf: { korrekturbedarf: [] },
  kunden_zu_malos: { kunden: [] },
  partner_namen: { partner: [] },
};
// The process the Freigabe is held on, as makod and processd state it.
const PROZESS = {
  "makod/get_process": {
    business_key: "51238696012",
    processes: [
      {
        stream_id: "process/buehne/p-1",
        workflow_name: "gpke-supplier-change",
        process_id: "p-1",
        deadlines: [
          {
            deadline_id: "d-1",
            label: "gpke-antwortfrist",
            art: "prozess",
            due_at: "2026-11-05T10:00:00Z",
          },
        ],
      },
    ],
  },
  "processd/get_process": {
    process_id: "p-1",
    pid: 55001,
    family: "gpke",
    workflow_name: "gpke-supplier-change",
    state: "running",
    malo_id: "51238696012",
    partner_mp_id: null,
    mdm_role: null,
    deadline_at: "2026-11-05T10:00:00Z",
    deadline_source: null,
    answer_context: "unresolved",
    market_reference: null,
    answered_at: null,
    deadline_risk: "ok",
    started_at: "2026-11-04T08:00:00Z",
    last_event_at: "2026-11-04T08:00:00Z",
    erc_code: null,
    antwort_code: null,
    antwort_codeliste: null,
    bedeutung: null,
    initiator_is_affiliate: true,
  } satisfies Record<keyof ProcessProjectionView, unknown>,
};
// The Lokation page's REST reads and the MCP answers of the Nachrechnen and
// Gegenpartei views, recorded in the shapes the services declare.
const WEITERE = fixture("routen.json") as Record<"rest" | "werkzeuge", Record<string, unknown>>;
const REST: Record<string, unknown> = {
  ...(fixture("lokation.json") as Record<string, unknown>),
  ...WEITERE.rest,
  "/svc/makod/api/v1/format-candidates/fv20270401/impact": fixture("format-impact.json"),
};
const ANSICHTEN: Record<string, unknown> = {
  ...(fixture("ansichten.json") as Record<string, unknown>),
  ...WEITERE.werkzeuge,
};

const VERLAUF = {
  process_id: "p-1",
  workflow_name: "gpke-supplier-change",
  eintraege: [
    {
      sequence: 1,
      recorded_at: "2026-11-04T08:00:00Z",
      event_type: "SupplierChangeInitiated",
      richtung: "eingang",
      pid: 55001,
      message_ref: "UTILMD-2026-11-04-0001",
      antwortcode: null,
      codeliste: null,
      bedeutung: null,
    },
  ],
};

const katalog = readFileSync(resolve(import.meta.dirname, "katalog.fixture.json"), "utf8");

/** The answer a recorded run ends with — what `GET …/antwort` reads where no stream is. */
function antwortAus(run: string): unknown {
  const lines = lesen(readFileSync(resolve(FIXTURES, `run-${run}.jsonl`), "utf8"));
  return lines.find((l) => l.event === "antwort")?.data ?? null;
}

/** One request to a service door, as the stage sees it. */
export interface Anfrage {
  pathname: string;
  /** The query string, with or without its `?`. */
  suche: string;
  method: string;
  body: string | null;
}

/** One recorded answer. */
export interface Antwort {
  status: number;
  contentType?: string;
  headers?: Record<string, string>;
  body?: string;
}

/**
 * The recorded answer to `anfrage`; a question starts the recorded run `run`,
 * whose stream `aufzeichnungen()` plays. A door the stage does not know is
 * taken (204).
 */
export function beantworten(anfrage: Anfrage, run: string): Antwort {
  const { pathname } = anfrage;
  const json = (body: unknown, status = 200): Antwort => ({
    status,
    contentType: "application/json",
    body: JSON.stringify(body),
  });
  if (pathname.endsWith("/mcp")) {
    const m = JSON.parse(anfrage.body ?? "{}");
    if (m.id === undefined) return { status: 202 };
    const name = m.method === "tools/call" ? (m.params?.name as string) : null;
    const dienst = pathname.split("/")[2] ?? "";
    const faelle = run === "klaerfall-lf" && dienst === "processd";
    const fall =
      faelle && name === "list_klaerfaelle"
        ? { klaerfaelle: [lfAkte.klaerfall], gesamt: 1, gruppen: [] }
        : faelle && name === "get_klaerfall" && m.params?.arguments?.id === lfAkte.klaerfall.id
          ? lfAkte
          : undefined;
    if (dienst === "processd" && name === "rehearse_decision") {
      const args = m.params.arguments;
      const record = supplierChanges.find(
        ({ payload, preview }) =>
          payload.antwort_code === args.antwort_code &&
          payload.antwort_codeliste === args.antwort_tree &&
          (preview.command === "gpke.lieferbeginn.bestaetigen") === args.freigeben,
      );
      if (!record) return json({ code: "fixture_unavailable" }, 404);
      const result = {
        id: args.id,
        freigeben: args.freigeben,
        command: record.preview.command,
        marktrolle: record.preview.marktrolle,
        urteil: "besteht",
        grund: null,
        payload: record.payload,
        body_sha256: record.body_sha256,
      };
      return json({ jsonrpc: "2.0", id: m.id, result: { content: [], structuredContent: result } });
    }
    const antwort =
      fall ??
      (PROZESS as Record<string, unknown>)[`${dienst}/${name}`] ??
      (name ? (ANTWORTEN[name] ?? ANSICHTEN[name]) : undefined) ??
      VERLAUF;
    const result = name ? { content: [], structuredContent: antwort } : {};
    return {
      status: 200,
      contentType: "application/json",
      headers: { "mcp-session-id": "buehne" },
      body: JSON.stringify({ jsonrpc: "2.0", id: m.id, result }),
    };
  }
  if (
    run === "klaerfall-lf" &&
    anfrage.method === "POST" &&
    pathname === `/svc/processd/api/v1/klaerfaelle/${lfAkte.klaerfall.id}/dispatch`
  ) {
    return json({ code: "case_closed", detail: "the case has already been closed" }, 409);
  }
  if (pathname === "/svc/outputd/api/v1/documents/by-subject/INVOICE")
    return json({
      kind: "INVOICE",
      subject_ref: "R-2026-0042",
      deliveries: [
        {
          channel: "EMAIL",
          status: "FAILED",
          delivered_at: null,
          read_at: null,
          first_sent_at: null,
        },
        {
          channel: "POST",
          status: "SUPPRESSED",
          delivered_at: null,
          read_at: null,
          first_sent_at: null,
        },
      ],
    });
  if (pathname === "/svc/processd/api/v1/shadow/review") return json(shadowReview);
  const sperr = "/svc/processd/api/v1/sperr-orders";
  if (pathname === sperr) return json(seite(new URLSearchParams(anfrage.suche).get("schritt")));
  const auftrag = AUFTRAEGE.find((o) => pathname === `${sperr}/${o.id}`);
  if (auftrag) return json(auftrag);
  const feld = "/svc/processd/api/v1/feldauftraege";
  if (pathname === feld) return json(feldSeite(new URLSearchParams(anfrage.suche)));
  const feldauftrag = FELDAUFTRAEGE.find((o) => pathname === `${feld}/${o.id}`);
  if (feldauftrag) return json(feldauftrag);
  if (pathname in REST) return json(REST[pathname]);
  if (pathname.startsWith("/svc/makod/api/v1/probe/")) {
    const command = pathname.split("/").at(-1);
    const { marktrolle, payload } = JSON.parse(anfrage.body ?? "{}");
    const record = supplierChanges.find(
      (r) =>
        r.preview.command === command &&
        r.preview.marktrolle === marktrolle &&
        isDeepStrictEqual(r.payload, payload),
    );
    if (record) return json(record.preview);
    if (command === "geli.lieferende.anmelden" && isDeepStrictEqual(payload, gasRehearsal))
      return json(PROBE);
    return json(
      { code: "fixture_unavailable", detail: "No recorded rehearsal for this request." },
      404,
    );
  }
  if (pathname === "/svc/agentd/api/v1/agents/catalog")
    return { status: 200, contentType: "application/json", body: katalog };
  if (
    pathname === "/svc/agentd/api/v1/runs" &&
    anfrage.method === "POST" &&
    JSON.parse(anfrage.body ?? "{}").agent === "einrichtung-assistent"
  )
    return json(
      [
        {
          agent_name: "einrichtung-assistent",
          run_id: "vorbelegen",
          fresh: true,
          retryable: false,
        },
      ],
      202,
    );
  if (pathname.endsWith("/vorbelegen/antwort")) return json(VORBELEGT);
  if (pathname === "/svc/agentd/api/v1/runs" && anfrage.method === "POST")
    return json(
      [{ agent_name: "desk-assistant", run_id: run, fresh: true, retryable: false }],
      202,
    );
  if (pathname.endsWith("/antwort")) return json(antwortAus(run));
  if (pathname.endsWith("/stopp")) return { status: 202 };
  if (pathname.startsWith("/svc/agentd/api/v1/vorschlaege")) return json({});
  if (pathname.startsWith("/svc/agentd/")) return json([]);
  // A decision's door: taken. The checks end each page before a hold ends.
  return { status: 204 };
}

/** A Connect middleware answering every `/svc/` door but a run's stream from the recording. */
export function fixturen(run = process.env.MAKO_DESK_FIXTURE ?? "beantwortet") {
  return (req: IncomingMessage, res: ServerResponse, next: () => void) => {
    const [pathname = "", suche = ""] = (req.url ?? "").split("?");
    if (!pathname.startsWith("/svc/") || pathname.endsWith("/schritte")) return next();
    const teile: Buffer[] = [];
    req.on("data", (c: Buffer) => teile.push(c));
    req.on("end", () => {
      const a = beantworten(
        {
          pathname,
          suche,
          method: req.method ?? "GET",
          body: Buffer.concat(teile).toString("utf8"),
        },
        run,
      );
      res.writeHead(a.status, {
        ...(a.contentType ? { "content-type": a.contentType } : {}),
        ...a.headers,
      });
      res.end(a.body);
    });
  };
}
