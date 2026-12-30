// Writes the Desk's screenshots for the docs site into
// site/content/docs/guide/desk/, each in light and dark.
//
//   just desk-screenshots
//
// The docs show what an operator sees: the production build under
// `vite preview` (`buehne.ts`), so no development-only entry is on screen.
// Only the gallery — a development page the build leaves out — is taken from
// the dev server.
//
// Deterministic by construction: Vite serves the Desk, each service's MCP
// answers are recorded responses in the schema it declares
// (services/<name>/mcp.snapshot.json), agentd's stream is the recorded run
// `fixtures/run-bebildert.jsonl` played by the middleware of `aufzeichnung.ts`,
// the browser clock is fixed, the zone is Europe/Berlin. No service has to run.
// Any read the scenes below do not answer gets the stage's empty answer
// (`buehne.ts`), so no request reaches a real port.

import { mkdirSync, readFileSync } from "node:fs";
import { resolve } from "node:path";
import { type BrowserContext, chromium, type Page } from "playwright";
import { createServer } from "vite";
import { aufzeichnungen } from "./aufzeichnung.ts";
import { aufnehmen, buehne, selectGasRehearsal } from "./buehne.ts";

const desk = resolve(import.meta.dirname, "..");
const out = resolve(desk, "../site/content/docs/guide/desk");
const NOW = "2026-11-04T09:20:00Z"; // 10:20 in Berlin

const KEY = "51238696012";
const acceptedMeaning = "Zustimmung (Prüfschritt 60)";
const confirmedSwitch = {
  malo: "51238696781",
  id: "f1838ab8-0b4a-409f-90aa-48fdfcb27503",
};
// The recorded run every question here starts: four reads about KEY's two
// processes, then the answer after a pause the trail is photographed in.
const RUN = "bebildert";
const UNKNOWN = "51238696782";

// Two processes under one MaLo, with the deadline labels their workflows declare.
const processes = {
  business_key: KEY,
  processes: [
    {
      stream_id: "process/9900357000004/2f6c1e4a-0b5d-4c1e-9a77-3d2b8f1c6e10",
      workflow_name: "gpke-anfrage-bestellung",
      process_id: "2f6c1e4a-0b5d-4c1e-9a77-3d2b8f1c6e10",
      deadlines: [
        {
          deadline_id: "d-ab-1",
          label: "gpke-anfrage-bestellung-antwort",
          art: "prozess",
          due_at: "2026-11-07T10:00:00Z",
        },
      ],
    },
    {
      stream_id: "process/9900357000004/43991093-7780-467a-a6e6-38701f9587ef",
      workflow_name: "gpke-supplier-change",
      process_id: "43991093-7780-467a-a6e6-38701f9587ef",
      deadlines: [
        {
          deadline_id: "d-sc-1",
          label: "gpke-antwortfrist",
          art: "prozess",
          due_at: "2026-11-05T10:00:00Z",
        },
        {
          deadline_id: "d-sc-2",
          label: "aperak-strom-45min-window",
          art: "aperak",
          due_at: "2026-11-04T09:50:00Z",
        },
      ],
    },
  ],
};

// One customer with three Lieferstellen in different states, as vertragd
// declares them (services/vertragd/mcp.snapshot.json).
const stelle = (
  malo_id: string,
  standort: string,
  status: string,
  lieferbeginn: string,
  lieferende: string | null,
) => ({
  malo_id,
  sparte: "STROM",
  vertrags_nr: `VV-2026-${malo_id.slice(0, 4)}`,
  standort,
  lieferbeginn,
  lieferende,
  status,
});
const erika = {
  id: "7c1e2b0a-4d6f-4e3a-9b8c-2f5d1a6e9c30",
  kunden_nr: "K-10042",
  kundentyp: "B2C",
  haushaltskunde: true,
  name: "Erika Mustermann",
  lieferstellen: [
    stelle(KEY, "Wohnung Lindenstraße 4", "ANGEMELDET", "2026-12-01", null),
    stelle("41203768152", "Ferienhaus Kühlungsborn", "AKTIV", "2025-04-01", null),
    stelle("30871225644", "Altbau Gartenweg", "BEENDET", "2021-07-01", "2026-01-31"),
  ],
  lieferstellen_gesamt: 3,
};

// Who supplies which MaLo, as vertragd's `kunden_zu_malos` names them.
const MAX = "62358177402";
const BAECKEREI = "51238696020";
const kunden: Record<string, { customer_id: string; name: string; kunden_nr: string }> = {
  [KEY]: { customer_id: erika.id, name: "Erika Mustermann", kunden_nr: "K-10042" },
  [MAX]: {
    customer_id: "1b9f6c3e-8a2d-4f71-b5e0-6c4a9d2e7f18",
    name: "Max Mustermann",
    kunden_nr: "K-10187",
  },
  [BAECKEREI]: {
    customer_id: "e4a7d2c9-5f3b-4a81-9c6e-0b2f7d1a8e53",
    name: "Musterbäckerei Ostsee GmbH",
    kunden_nr: "K-20311",
  },
};
const treffer = [
  {
    id: erika.id,
    kunden_nr: "K-10042",
    kundentyp: "B2C",
    name: "Erika Mustermann",
    lieferstellen: 3,
  },
  {
    id: "1b9f6c3e-8a2d-4f71-b5e0-6c4a9d2e7f18",
    kunden_nr: "K-10187",
    kundentyp: "B2C",
    name: "Max Mustermann",
    lieferstellen: 1,
  },
  {
    id: "e4a7d2c9-5f3b-4a81-9c6e-0b2f7d1a8e53",
    kunden_nr: "K-20311",
    kundentyp: "B2B_SLP",
    name: "Musterbäckerei Ostsee GmbH",
    lieferstellen: 2,
  },
];

function vertragdAnswer(message: {
  method: string;
  params?: {
    name?: string;
    arguments?: { query?: string; malos?: string[]; ohne_prozess?: boolean };
  };
}) {
  if (message.method !== "tools/call") return {};
  if (message.params?.name === "kunden_zu_malos") {
    const malos = message.params.arguments?.malos ?? [];
    return {
      content: [],
      structuredContent: {
        kunden: malos.flatMap((malo_id) => {
          const k = kunden[malo_id];
          return k ? [{ malo_id, ...k, sparte: "STROM", status: "ANGEMELDET" }] : [];
        }),
      },
    };
  }
  if (message.params?.name === "list_anmeldungen") {
    const anmeldung = (
      name: string,
      kunden_nr: string,
      malo_id: string,
      mako_process_id: string | null,
    ) => ({
      customer_id: erika.id,
      name,
      kunden_nr,
      malo_id,
      sparte: "STROM",
      vertrags_nr: `VV-2026-${malo_id.slice(0, 4)}`,
      mako_process_id,
    });
    return {
      content: [],
      structuredContent: {
        anmeldungen: [anmeldung("Musterbäckerei Ostsee GmbH", "K-20311", "40719432813", null)],
        // Three carried by a process (Heute's first list) and this one.
        gesamt: message.params?.arguments?.ohne_prozess ? 1 : 4,
      },
    };
  }
  if (message.params?.name === "search_kunden") {
    return {
      content: [],
      structuredContent: { query: message.params.arguments?.query ?? "", treffer, mehr: false },
    };
  }
  return { content: [], structuredContent: erika };
}

// What each process recorded, as the workflow stated its messages
// (makod `get_process_history`).
const histories: Record<string, unknown> = {
  [confirmedSwitch.id]: {
    process_id: confirmedSwitch.id,
    workflow_name: "gpke-supplier-change",
    eintraege: [
      {
        sequence: 1,
        recorded_at: "2026-11-04T08:12:00Z",
        event_type: "SupplierChangeInitiated",
        richtung: "eingang",
        pid: 55001,
        message_ref: "UTILMD-2026-11-04-0018",
        akteur: "system",
      },
      {
        sequence: 2,
        recorded_at: "2026-11-04T08:12:01Z",
        event_type: "SupplierChangeValidationPassed",
        richtung: "ausgang",
        pid: null,
        message_ref: null,
        akteur: "system",
      },
      {
        sequence: 3,
        recorded_at: "2026-11-04T08:12:02Z",
        event_type: "SupplierChangeAntwortGesendet",
        richtung: "ausgang",
        pid: 55002,
        message_ref: null,
        antwortcode: "A51",
        codeliste: "E_0623",
        bedeutung: acceptedMeaning,
        akteur: "system",
      },
    ],
  },
  "43991093-7780-467a-a6e6-38701f9587ef": {
    process_id: "43991093-7780-467a-a6e6-38701f9587ef",
    workflow_name: "gpke-supplier-change",
    eintraege: [
      {
        sequence: 1,
        recorded_at: "2026-11-03T10:12:00Z",
        event_type: "SupplierChangeInitiated",
        richtung: "eingang",
        pid: 55001,
        message_ref: "UTILMD-2026-11-03-0042",
      },
      {
        sequence: 2,
        recorded_at: "2026-11-03T10:12:01Z",
        event_type: "SupplierChangeValidationPassed",
        richtung: null,
        pid: null,
        message_ref: null,
      },
    ],
  },
  // The first overdue process on Fristen: the Anmeldung that came in and the
  // answer that never went out.
  "5a6f0c1e-0000-4000-8000-000000000000": {
    process_id: "5a6f0c1e-0000-4000-8000-000000000000",
    workflow_name: "gpke-supplier-change",
    eintraege: [
      {
        sequence: 1,
        recorded_at: "2026-10-27T09:40:00Z",
        event_type: "SupplierChangeInitiated",
        richtung: "eingang",
        pid: 55001,
        message_ref: "UTILMD-2026-10-27-0017",
      },
      {
        sequence: 2,
        recorded_at: "2026-10-27T09:40:01Z",
        event_type: "SupplierChangeValidationPassed",
        richtung: null,
        pid: null,
        message_ref: null,
      },
    ],
  },
  "2f6c1e4a-0b5d-4c1e-9a77-3d2b8f1c6e10": {
    process_id: "2f6c1e4a-0b5d-4c1e-9a77-3d2b8f1c6e10",
    workflow_name: "gpke-anfrage-bestellung",
    eintraege: [
      {
        sequence: 1,
        recorded_at: "2026-11-02T14:30:00Z",
        event_type: "AnfrageBestellungInitiated",
        richtung: null,
        pid: null,
        message_ref: null,
      },
    ],
  },
};

function answer(message: {
  id?: number;
  method: string;
  params?: { name?: string; arguments?: { business_key?: string; process_id?: string } };
}) {
  if (message.method !== "tools/call") return {};
  if (message.params?.name === "einrichtung_checkliste") {
    return { content: [], structuredContent: CHECKLISTE };
  }
  if (message.params?.name === "einrichtung_vorschlag") {
    return { content: [], structuredContent: VORSCHLAG };
  }
  if (message.params?.name === "get_process_history") {
    return {
      content: [],
      structuredContent: histories[message.params.arguments?.process_id ?? ""],
    };
  }
  if (message.params?.arguments?.business_key === confirmedSwitch.malo) {
    return {
      content: [],
      structuredContent: {
        business_key: confirmedSwitch.malo,
        processes: [
          {
            stream_id: `process/9900357000004/${confirmedSwitch.id}`,
            process_id: confirmedSwitch.id,
            workflow_name: "gpke-supplier-change",
            deadlines: [],
          },
        ],
      },
    };
  }
  if (message.params?.arguments?.business_key === KEY) {
    return { content: [], structuredContent: processes };
  }
  return {
    isError: true,
    content: [
      {
        type: "text",
        text: `process_not_found: No process for business key '${message.params?.arguments?.business_key}'.`,
      },
    ],
  };
}

async function recordedVertragd(context: BrowserContext) {
  await context.route("**/svc/vertragd/mcp", async (route) => {
    const message = JSON.parse(route.request().postData() ?? "{}");
    if (message.id === undefined) return route.fulfill({ status: 202 });
    await route.fulfill({
      contentType: "application/json",
      headers: { "mcp-session-id": "screenshots" },
      body: JSON.stringify({ jsonrpc: "2.0", id: message.id, result: vertragdAnswer(message) }),
    });
  });
}

// makod's checklist for a planted deployment and a rehearsal's verdict, as
// makod answered them (desk/fixtures/, held to makod by its tests).
const CHECKLISTE = JSON.parse(
  readFileSync(resolve(desk, "fixtures/einrichtung-checkliste.json"), "utf8"),
);
const VORBELEGT = readFileSync(resolve(desk, "fixtures/vorbelegen.json"), "utf8");
const VORSCHLAG = JSON.parse(
  readFileSync(resolve(desk, "fixtures/einrichtung-vorschlag.json"), "utf8"),
);

async function recordedMakod(context: BrowserContext) {
  await context.route("**/svc/makod/mcp", async (route) => {
    const message = JSON.parse(route.request().postData() ?? "{}");
    if (message.id === undefined) return route.fulfill({ status: 202 });
    await route.fulfill({
      contentType: "application/json",
      headers: { "mcp-session-id": "screenshots" },
      body: JSON.stringify({ jsonrpc: "2.0", id: message.id, result: answer(message) }),
    });
  });
}

// processd's read model: open processes past their Antwortfrist, each with the
// Fundstelle `mako_fristen` resolved it from.
const overdue = [
  {
    malo_id: "41203768152",
    pid: 55001,
    deadline_at: "2026-11-02T10:00:00Z",
    source: "BK6-24-174 GPKE Teil 2, SD Lieferbeginn Prozessschritte 5/6",
  },
  {
    malo_id: "30871225644",
    pid: 55007,
    deadline_at: "2026-11-04T04:00:00Z",
    source: "BK6-24-174 GPKE Teil 2, SD Lieferende von LF an NB Prozessschritte 2/3",
  },
].map((o, i) => ({
  process_id: `5a6f0c1e-0000-4000-8000-00000000000${i}`,
  pid: o.pid,
  family: "gpke",
  state: "running",
  malo_id: o.malo_id,
  partner_mp_id: null,
  started_at: "2026-10-28T08:00:00Z",
  deadline_at: o.deadline_at,
  deadline_source: o.source,
}));

// processd's open Anmeldungen, the earliest Frist first, as Heute pages them.
const offen = [
  { malo_id: MAX, deadline_at: "2026-11-04T10:00:00Z" },
  { malo_id: KEY, deadline_at: "2026-11-05T10:00:00Z" },
  { malo_id: BAECKEREI, deadline_at: "2026-11-09T10:00:00Z" },
].map((o, i) => ({
  process_id: `0d1c7a52-0000-4000-8000-00000000000${i}`,
  pid: 55001,
  family: "gpke",
  state: "running",
  malo_id: o.malo_id,
  partner_mp_id: null,
  started_at: "2026-11-03T08:00:00Z",
  deadline_at: o.deadline_at,
  deadline_source: "BK6-24-174 GPKE Teil 2, SD Lieferbeginn Prozessschritte 5/6",
}));

// A Freigabe the NB's Prozessüberwachung held for a person: an Anmeldung of
// an affiliated supplier, answered by the code its own tree defines.
const freigaben = [
  {
    id: "7b2e4c1a-9f3d-4e8b-a1c2-5d6e7f8a9b0c",
    process_id: "43991093-7780-467a-a6e6-38701f9587ef",
    pid: 55001,
    malo_id: KEY,
    marktrolle: "NB",
    grund: { code: "affiliate_held", params: { supplier: "9900077000006" } },
    art: "eskaliert",
    antwort: null,
    codes_freigeben: {
      ebd: "E_0623",
      codes: [{ code: "A51", bedeutung: "Zustimmung, Lieferbeginn wie angefragt" }],
    },
    codes_ablehnen: {
      ebd: "E_0622",
      codes: [
        { code: "A07", bedeutung: "Vorlauffrist wurde nicht eingehalten" },
        { code: "A02", bedeutung: "Marktlokation nimmt nicht an der Marktkommunikation teil" },
      ],
    },
    fakten_freigeben: [],
    fakten_ablehnen: [],
    bemerkung_freigeben: true,
    bemerkung_ablehnen: true,
    kann_freigeben: true,
    kann_ablehnen: true,
    status: "Pending",
    expires_at: "2026-11-05T09:00:00Z",
    created_at: "2026-11-04T07:40:00Z",
    decided_by: null,
    decided_at: null,
  },
];

// processd's read model of the two processes under KEY, as `get_process`
// states them for the Prozess page.
const projektionen: Record<string, Record<string, unknown>> = {
  [confirmedSwitch.id]: {
    malo_id: confirmedSwitch.malo,
    partner_mp_id: "9900000000002",
    pid: 55001,
    family: "gpke",
    workflow_name: "gpke-supplier-change",
    state: "completed",
    started_at: "2026-11-04T08:12:00Z",
    last_event_at: "2026-11-04T08:12:02Z",
    deadline_at: null,
    deadline_source: null,
    antwort_code: "A51",
    antwort_codeliste: "E_0623",
    bedeutung: acceptedMeaning,
    initiator_is_affiliate: false,
  },
  "43991093-7780-467a-a6e6-38701f9587ef": {
    pid: 55001,
    family: "gpke",
    workflow_name: "gpke-supplier-change",
    state: "running",
    started_at: "2026-11-03T10:12:00Z",
    last_event_at: "2026-11-03T10:12:01Z",
    deadline_at: "2026-11-05T10:00:00Z",
    deadline_source: "BK6-24-174 GPKE Teil 2, SD Lieferbeginn Prozessschritte 5/6",
  },
  "2f6c1e4a-0b5d-4c1e-9a77-3d2b8f1c6e10": {
    pid: 17134,
    family: "gpke",
    workflow_name: "gpke-anfrage-bestellung",
    state: "initiated",
    started_at: "2026-11-02T14:30:00Z",
    last_event_at: "2026-11-02T14:30:00Z",
    deadline_at: "2026-11-07T10:00:00Z",
    deadline_source: null,
  },
};

function processdAnswer(message: {
  method: string;
  params?: { name?: string; arguments?: { malos?: string[]; process_id?: string } };
}) {
  if (message.method !== "tools/call") return {};
  if (message.params?.name === "get_process") {
    const id = message.params.arguments?.process_id ?? "";
    const p = projektionen[id];
    if (!p) return { isError: true, content: [{ type: "text", text: "process_not_found: none" }] };
    return {
      content: [],
      structuredContent: {
        process_id: id,
        malo_id: KEY,
        partner_mp_id: "9900357000004",
        mdm_role: null,
        answer_context: "unresolved",
        market_reference: null,
        answered_at: null,
        deadline_risk: "ok",
        erc_code: null,
        antwort_code: null,
        antwort_codeliste: null,
        bedeutung: null,
        initiator_is_affiliate: true,
        ...p,
      },
    };
  }
  if (message.params?.name === "list_overdue_processes") {
    return {
      content: [],
      structuredContent: { overdue, count: overdue.length, saturated: false, limit: 500 },
    };
  }
  if (message.params?.name === "list_pending_approvals") {
    const id = message.params.arguments?.process_id;
    const pending = id ? freigaben.filter((entry) => entry.process_id === id) : freigaben;
    return {
      content: [],
      structuredContent: { freigaben: pending, gesamt: pending.length },
    };
  }
  if (message.params?.name === "count_open_processes") {
    // processd counts against its own clock; the fixture's is NOW, and the
    // Berlin day ends at 23:00 UTC in November.
    const heute = offen.filter(
      (p) => p.deadline_at >= NOW && p.deadline_at < `${NOW.slice(0, 10)}T23:00:00Z`,
    );
    return {
      content: [],
      structuredContent: {
        offen: offen.length,
        heute_faellig: heute.length,
        heute_frueheste: heute[0]?.deadline_at ?? null,
      },
    };
  }
  const malos = message.params?.arguments?.malos ?? [];
  const prozesse = malos.length ? offen.filter((p) => malos.includes(p.malo_id)) : offen;
  return { content: [], structuredContent: { prozesse, weiter: null } };
}

async function recordedProcessd(context: BrowserContext) {
  await context.route("**/svc/processd/mcp", async (route) => {
    const message = JSON.parse(route.request().postData() ?? "{}");
    if (message.id === undefined) return route.fulfill({ status: 202 });
    if (
      ["get_counterparty_record", "list_counterparties", "rehearse_decision"].includes(
        message.params?.name,
      )
    )
      return route.fallback();
    const result = processdAnswer(message);
    await route.fulfill({
      contentType: "application/json",
      headers: { "mcp-session-id": "screenshots" },
      body: JSON.stringify({ jsonrpc: "2.0", id: message.id, result }),
    });
  });
}

// agentd's catalog, generated from the manifests themselves
// (`katalog.fixture.json`): six skills, one not activated.
const katalog = JSON.parse(
  readFileSync(resolve(import.meta.dirname, "katalog.fixture.json"), "utf8"),
) as { faehigkeiten: { name: string; bilanz?: unknown }[] };
// The manifests carry no record; agentd counts one beside each run. The desk
// assistant's last 30 days, so a proposal card ends with its line.
for (const f of katalog.faehigkeiten) {
  if (f.name === "desk-assistant") {
    f.bilanz = {
      tage: 30,
      laeufe: 212,
      offen: 1,
      abgeschlossen: { succeeded: 205, failed: 6 },
      hilfreich: { ja: 41, nein: 6 },
      vorschlag: { sent: 14, edited: 2, dismissed: 1 },
    };
  }
}

// The Lieferant's two inbox sources beyond processd: an invoice in dispute,
// due by its Zahlungsziel, and a held one — in the shapes invoicd and billingd
// declare (services/{invoicd,billingd}/mcp.snapshot.json).
async function recordedRechnungen(context: BrowserContext) {
  const answers: Record<string, unknown> = {
    list_disputes: {
      disputes: [
        {
          id: "7d1c0e1a-2b3c-4d5e-8f90-1a2b3c4d5e6f",
          process_id: "c0ffee00-0000-4000-8000-000000000031",
          pid: 31002,
          sender_mp_id: "9900357000004",
          rechnungsnummer: "NNE-2026-10-4471",
          received_at: "2026-11-02T08:00:00Z",
          bo4e_version: "202607.1.0",
          frist: "2026-11-09T23:00:00Z",
          abgesendet: true,
          befunde: [
            {
              art: "TariffDeviation",
              bezeichnung: "Preis weicht vom Preisblatt ab",
              text: "Position 1 (Arbeitspreis): Einzelpreis 0,31200 EUR/kWh, das Preisblatt von 9900357000004 zum 01.10.2026 nennt 0,29800 EUR/kWh (Toleranz 1,0 %).",
            },
          ],
        },
      ],
      count: 1,
      saturated: false,
    },
    list_review_queue: {
      records: [
        {
          id: "5a5a5a5a-0000-4000-8000-000000000001",
          malo_id: "41203768152",
          lf_mp_id: "9900012345678",
          rechnungsnummer: "R-2026-10-0412",
          category: "STROM",
          period_from: "2026-10-01",
          period_to: "2026-10-31",
          total_brutto_eur: "1874.20",
          risk_band: "HELD",
          risk_score: 82,
          risk_findings: [
            {
              code: "VERBRAUCH_SPRUNG",
              weight: 60,
              message: "Verbrauch das Dreifache des Vorjahresmonats",
              blocking: true,
            },
          ],
          created_at: "2026-11-03T06:00:00Z",
        },
      ],
      count: 1,
      saturated: false,
    },
    // The Rechnungssteller's name, as the Marktstammdaten register it.
    partner_namen: {
      partner: [{ mp_id: "9900357000004", name: "Stadtwerke Musterstadt Netz GmbH" }],
    },
  };
  for (const service of ["invoicd", "billingd", "marktd"]) {
    await context.route(`**/svc/${service}/mcp`, async (route) => {
      const message = JSON.parse(route.request().postData() ?? "{}");
      if (message.id === undefined) return route.fulfill({ status: 202 });
      const structured =
        message.method === "tools/call" ? answers[message.params?.name as string] : undefined;
      // A tool these scenes do not record is the stage's (buehne.ts / antworten.ts).
      if (message.method === "tools/call" && !structured) return route.fallback();
      await route.fulfill({
        contentType: "application/json",
        headers: { "mcp-session-id": "screenshots" },
        body: JSON.stringify({
          jsonrpc: "2.0",
          id: message.id,
          result: structured ? { content: [], structuredContent: structured } : {},
        }),
      });
    });
  }
}

async function recordedAgentd(context: BrowserContext) {
  // What two skills left for a person: the deadline triage's own sentence,
  // and a model-written row that opens with its disclosure.
  await context.route("**/svc/agentd/api/v1/hinweise", (route) =>
    route.fulfill({
      contentType: "application/json",
      body: JSON.stringify([
        {
          task: "t-1",
          run: "r-1",
          art: "deadline.breach",
          skill: "deadline-alert-agent",
          titel: "Fristen-Wächter",
          text: "1 Marktprozess nach der Frist. Die Frist ist abgelaufen; diese Zeile meldet, was versäumt wurde, und hält nichts an.",
          prioritaet: "urgent",
          faellig: "2026-11-06T16:00:00Z",
          // The breached process itself, as the case correlates it: the first overdue row.
          anker: [
            { art: "malo", wert: "41203768152" },
            { art: "process", wert: "5a6f0c1e-0000-4000-8000-000000000000" },
          ],
        },
        {
          task: "t-2",
          run: "r-2",
          art: "vertrag.anmeldung",
          skill: "vertragd-agent",
          titel: "Verträge und Kunden",
          text: "AI-generated. Die Anmeldung der Lieferstelle 51238696012 wartet noch auf die Antwort des Netzbetreibers.",
          prioritaet: "normal",
          faellig: null,
          anker: [{ art: "malo", wert: "51238696012" }],
        },
      ]),
    }),
  );
  await context.route("**/svc/agentd/api/v1/agents/catalog", (route) =>
    route.fulfill({ contentType: "application/json", body: JSON.stringify(katalog) }),
  );
  await context.route("**/svc/agentd/api/v1/runs", (route) => {
    const body = route.request().postDataJSON() as {
      agent?: string;
      input?: { freigabe?: string };
    };
    const vorbelegen = body.agent === "einrichtung-assistent";
    const run_id = vorbelegen ? "vorbelegen" : body.input?.freigabe ? "run-freigabe-1" : RUN;
    return route.fulfill({
      status: 202,
      contentType: "application/json",
      body: JSON.stringify([
        { agent_name: body.agent ?? "desk-assistant", run_id, fresh: true, retryable: false },
      ]),
    });
  });
  // The Einrichtung's pre-fill: agentd's answer for one sentence (desk/fixtures/).
  await context.route("**/svc/agentd/api/v1/runs/vorbelegen/antwort", (route) =>
    route.fulfill({ contentType: "application/json", body: VORBELEGT }),
  );
  // The run agentd computed for the Freigabe before anyone asked: its proposal.
  const proposal = {
    run: "run-freigabe-1",
    status: "succeeded",
    disclosure: "AI-generated.",
    saetze: [
      {
        text: `Die Marktlokation ${KEY} ist bekannt, die Anmeldung kam am 04.11.2026 an.`,
        quelle: "makod/get_process_history",
        belegt: true,
      },
      {
        text: "Ein Ablehnungsgrund aus E_0622 liegt in den gelesenen Daten nicht vor.",
        quelle: "processd/get_queue_entry",
        belegt: true,
      },
    ],
    vorschlag: {
      aktion: "freigeben",
      antwortcode: "A51",
      begruendung:
        "Kein Prüfschritt der Vorprüfung schlägt an; die Anmeldung kann freigegeben werden.",
      quelle: "processd/get_queue_entry",
      belegt: true,
    },
    // The gate passed it, so it can be taken in unchanged.
    pruefvermerk: {
      urteil: "bestanden",
      stufen: [
        {
          stufe: "entscheidung",
          urteil: "bestanden",
          code: null,
          regel: "E_0623",
          segment: null,
          text: null,
        },
      ],
      grund: null,
      body_sha256: null,
      geprueft_um: "2026-11-04T08:10:00Z",
    },
    schritte: [
      { quelle: "processd/get_queue_entry", fertig: true },
      { quelle: "makod/get_process_history", fertig: true },
    ],
    hilfreich: null,
  };
  await context.route("**/svc/agentd/api/v1/runs/run-freigabe-1/antwort", (route) =>
    route.fulfill({ contentType: "application/json", body: JSON.stringify(proposal) }),
  );
  // The dispute's proposal: the finding it rests on, the refusal kept.
  const disputVorschlag = {
    ...proposal,
    run: "run-disput-1",
    saetze: [],
    vorschlag: {
      aktion: "aufrechterhalten",
      antwortcode: null,
      befund: "TariffDeviation",
      begruendung: "Der Arbeitspreis von 31,20 ct/kWh liegt über den 29,80 ct/kWh des Preisblatts.",
      quelle: "invoicd/get_check_result",
      belegt: true,
    },
    schritte: [
      { quelle: "invoicd/get_receipt", fertig: true },
      { quelle: "invoicd/get_check_result", fertig: true },
    ],
  };
  await context.route("**/svc/agentd/api/v1/vorschlaege*", (route) =>
    route.fulfill({
      contentType: "application/json",
      body: JSON.stringify({
        freigabe: Object.fromEntries(freigaben.map((f) => [f.id, proposal])),
        disput: { "7d1c0e1a-2b3c-4d5e-8f90-1a2b3c4d5e6f": disputVorschlag },
      }),
    }),
  );
}

async function shot(page: Page, name: string, theme: string) {
  await page.waitForTimeout(150); // let transitions settle
  await page.screenshot({ path: resolve(out, `${name}-${theme}.png`) });
}

mkdirSync(out, { recursive: true });
// The dev server, for the gallery it alone serves; the recorded runs stand in
// front of its proxy, so agentd's stream is the fixture's.
const server = await createServer({
  root: desk,
  server: { port: 0 },
  logLevel: "error",
  plugins: [
    {
      name: "aufzeichnungen",
      configureServer(s) {
        s.middlewares.use(aufzeichnungen());
      },
    },
  ],
});
await server.listen();
const devBase = server.resolvedUrls?.local[0] ?? "http://localhost:5173/";
const browser = await chromium.launch();

// The gallery first, from the dev server: the production build below sets
// NODE_ENV to production, and a dev server after it drops the gallery route.
{
  const context = await browser.newContext({
    viewport: { width: 1280, height: 900 },
    deviceScaleFactor: 2,
    locale: "de-DE",
    timezoneId: "Europe/Berlin",
  });
  // The shell around the gallery reads too (the Freigaben count): the same
  // recorded answers, so no request reaches a real port.
  await aufnehmen(context, RUN);
  await recordedMakod(context);
  await recordedVertragd(context);
  await recordedProcessd(context);
  await recordedAgentd(context);
  await recordedRechnungen(context);
  const page = await context.newPage();
  await page.goto(`${devBase}dev/gallery`);
  await page.getByText("Dunkel").waitFor();
  await page.waitForTimeout(150);
  await page.screenshot({ path: resolve(out, "gallery.png") });
  await context.close();
}
await server.close();

// The production build, for every page an operator reaches.
const stage = await buehne();
const base = stage.base;

try {
  for (const theme of ["light", "dark"] as const) {
    const context = await browser.newContext({
      colorScheme: theme,
      viewport: { width: 1280, height: 800 },
      deviceScaleFactor: 2,
      locale: "de-DE",
      timezoneId: "Europe/Berlin",
    });
    await aufnehmen(context, RUN);
    await recordedMakod(context);
    await recordedVertragd(context);
    await recordedProcessd(context);
    await recordedAgentd(context);
    await recordedRechnungen(context);
    const page = await context.newPage();
    await page.clock.install({ time: new Date(NOW) });
    await page.addInitScript(() => localStorage.setItem("mako-desk.rolle", "netz"));

    await page.goto(`${base}prozess?key=${confirmedSwitch.malo}`);
    await page.getByText("PID 55002", { exact: true }).first().waitFor();
    await page.getByText("automatisch", { exact: true }).first().waitFor();
    if (await page.getByRole("region", { name: "Wartet auf deine Entscheidung" }).count()) {
      throw new Error("An automatically confirmed registration must have no pending decision");
    }
    await shot(page, "prozesse", theme);

    await page.goto(`${base}prozess?key=${KEY}`);
    await page.getByRole("navigation", { name: `2 Prozesse unter ${KEY}` }).waitFor();

    // A question about the MaLo while the assistant reads: the numbered
    // trail, the hairline, Stop in the place of Fragen.
    const fragen = page.getByRole("region", { name: "Fragen" });
    await fragen.getByRole("button", { name: "Was ist hier offen?" }).click();
    await fragen.locator("[data-schritt]").nth(3).waitFor();
    await fragen.getByRole("button", { name: /Stoppen/ }).waitFor();
    await fragen.evaluate((el) => el.scrollIntoView({ block: "end" }));
    await shot(page, "fragen-live", theme);

    // Left mid-run, the question rides along as a pill in the top bar.
    await page.getByRole("navigation", { name: "Ansichten" }).getByRole("link").first().click();
    const pille = page.getByRole("list", { name: "Laufende Fragen" }).getByRole("button");
    await pille.waitFor();
    await page.mouse.move(640, 790);
    await shot(page, "pille", theme);

    // Back on the question once it answered: the folded receipt, and one
    // citation focused so the Verlauf it cites is outlined.
    await pille.click();
    await fragen.getByRole("button", { name: /Quellen gelesen/ }).waitFor({ timeout: 15_000 });
    await fragen.getByRole("button", { name: "Beleg 3" }).focus();
    await page.keyboard.press("Shift+Tab");
    await page.locator("[data-beleg][data-markiert]").first().waitFor();
    await fragen.evaluate((el) => el.scrollIntoView({ block: "start" }));
    await shot(page, "fragen", theme);

    // ⌘K on a page with a Fragen panel offers to ask the assistant.
    await page.keyboard.press("ControlOrMeta+k");
    await page.keyboard.type("Warum wartet die Anmeldung?");
    await page.getByText("Den Assistenten fragen").waitFor();
    await shot(page, "palette-fragen", theme);
    await page.keyboard.press("Escape");
    await page.keyboard.press("Escape");
    await page.getByRole("dialog", { name: "Befehle" }).waitFor({ state: "hidden" });

    await page.goto(`${base}prozess`);
    await page.getByText("Welcher Prozess?").waitFor();
    await page.keyboard.press("ControlOrMeta+k");
    await page.keyboard.type(KEY);
    await page.getByText(`Prozess ${KEY} öffnen`).waitFor();
    await shot(page, "palette", theme);
    // The first Escape clears the search field, the second closes the palette.
    await page.keyboard.press("Escape");
    await page.keyboard.press("Escape");
    await page.getByRole("dialog", { name: "Befehle" }).waitFor({ state: "hidden" });

    await page.getByRole("button", { name: /Rolle: / }).click();
    await page.getByRole("menu", { name: "Rolle wechseln" }).waitFor();
    await shot(page, "rolle", theme);
    await page.keyboard.press("Escape");

    await page.getByRole("button", { name: /Konto, Erscheinungsbild und Sprache/ }).click();
    await page.getByRole("menu", { name: "Konto" }).waitFor();
    await shot(page, "konto", theme);
    await page.keyboard.press("Escape");

    await page.keyboard.press("ControlOrMeta+/");
    await page.getByRole("dialog", { name: "Tastaturkürzel" }).waitFor();
    await shot(page, "tastatur", theme);
    await page.keyboard.press("Escape");

    await page.goto(`${base}prozess?key=${UNKNOWN}`);
    await page.getByText(`Kein Prozess für „${UNKNOWN}“`).waitFor();
    await shot(page, "refusal", theme);

    // A Freigabe whose proposal was waiting, taken into the form with U — unsent.
    await page.goto(`${base}freigaben`);
    await page.getByRole("button", { name: "In die Entscheidung übernehmen" }).waitFor();
    await page.keyboard.press("u");
    await page.getByText(/Vom Assistenten vorgeschlagen/).waitFor();
    await page.getByText(/Sendet die Antwort als Marktnachricht/).waitFor();
    await shot(page, "freigaben", theme);

    // ⌘K decides the same Freigabe from Heute: its action panel, Freigeben
    // carrying the proposal, the code it names filled in and marked.
    await page.goto(`${base}heute`);
    await page.getByRole("button", { name: /gehört zum eigenen Unternehmen/ }).waitFor();
    await page.keyboard.press("ControlOrMeta+k");
    await page.keyboard.type(KEY);
    await page.getByRole("menuitem", { name: /Freigabe/ }).click();
    await page.getByRole("option", { name: /^Freigeben/ }).click();
    await page.getByText(/Vom Assistenten vorgeschlagen/).waitFor();
    await shot(page, "palette-aktion", theme);

    // ↵ holds it: the palette closes onto the entry, whose ring counts down
    // beside the toast that takes it back.
    await page.keyboard.press("Enter");
    await page
      .getByRole("timer", { name: /Gleich gesendet/ })
      .first()
      .waitFor();
    await page.getByRole("button", { name: /Rückgängig/ }).waitFor();
    // A second into the five: the ring has begun to drain.
    await page.waitForTimeout(1000);
    await shot(page, "gehalten", theme);
    await page.keyboard.press("ControlOrMeta+z");
    await page.getByRole("timer").first().waitFor({ state: "detached" });

    // The Netzbetreiber's Sperraufträge: one came too late, its refusal proposed.
    await page.goto(`${base}sperrauftraege?id=s-2`);
    await page.getByRole("radio", { name: /A06/ }).waitFor({ state: "attached" });
    await shot(page, "sperrauftraege", theme);

    // The Messstellenbetreiber reports a Zählerwechsel.
    await page.addInitScript(() => localStorage.setItem("mako-desk.rolle", "messstelle"));
    await page.goto(`${base}feldauftraege?id=f-3`);
    await page.getByText("Erledigt", { exact: true }).click();
    await page.getByLabel("Zählerstand").first().fill("12.345,6");
    await shot(page, "feldauftraege", theme);

    // The Lieferant starts from Heute and from the customer.
    await page.addInitScript(() => localStorage.setItem("mako-desk.rolle", "lieferant"));
    await page.goto(`${base}heute`);
    await page.getByRole("list", { name: "Arbeitsvorrat" }).getByText("Rechnungsdispute").waitFor();
    await page
      .getByText(/heute ab/)
      .first()
      .waitFor();
    await page.getByText("Max Mustermann").first().waitFor();
    await shot(page, "heute", theme);

    // The Lokation page, on the services' REST API: Versorgung, Messkonzept,
    // Messwerte and Konto.
    await page.goto(`${base}lokation/${KEY}`);
    await page.getByRole("img", { name: "Messkonzept" }).waitFor();
    await page.getByRole("list", { name: "Messwerte je Tag" }).waitFor();
    await page.getByRole("list", { name: /Kontoauszug/ }).waitFor();
    await page.waitForTimeout(400);
    await shot(page, "lokation", theme);

    // An invoice recomputed: the verdict first, then every line with its sources.
    await page.goto(`${base}rechnung/b-1`);
    await page.getByRole("list", { name: "Berechnet aus" }).waitFor();
    await shot(page, "nachrechnen", theme);

    // A Gegenpartei's record, exportable as evidence.
    await page.goto(`${base}gegenpartei/9800357000005/NB`);
    await page.getByRole("list", { name: "Kennzahlen" }).waitFor();
    await shot(page, "gegenpartei", theme);

    // A service's webhook endpoints: the configured one read-only, the
    // portal's deliveries with status code and latency, each replayable.
    await page.goto(`${base}zustellungen`);
    await page.getByRole("button", { name: /Kundenportal/ }).click();
    await page.getByRole("list", { name: "Zustellungen" }).waitFor();
    await shot(page, "zustellungen", theme);
    // Back to Heute, where the Lieferant's scenes go on.
    await page.goto(`${base}heute`);
    await page.getByRole("list", { name: "Arbeitsvorrat" }).getByText("Rechnungsdispute").waitFor();

    // A disputed invoice decided where it stands: its finding, the proposal
    // resting on it, and the two decisions the Rechnungseingang offers.
    await page.getByRole("button", { name: /Stadtwerke Musterstadt Netz/ }).click();
    await page.getByRole("list", { name: "Befunde" }).waitFor();
    await page
      .getByText(/Vorschlag/)
      .first()
      .waitFor();
    await page.getByRole("list", { name: "Befunde" }).scrollIntoViewIfNeeded();
    await shot(page, "heute-disput", theme);

    await page.goto(`${base}ueberblick`);
    await page.getByRole("link", { name: /^Anmeldungen offen 4/ }).waitFor();
    await page.getByRole("link", { name: /^Rechnungsprüfung 1/ }).waitFor();
    await page.getByRole("link", { name: /^Rechnungsdispute 1/ }).waitFor();
    await shot(page, "ueberblick", theme);

    // The list–detail–inspector layout: the first overdue process selected,
    // its Verlauf beside the list and its Angaben on the right.
    await page.goto(`${base}fristen?id=5a6f0c1e-0000-4000-8000-000000000000`);
    await page.getByText(/^41203768152 · PID/).waitFor();
    await page.getByText("UTILMD-2026-10-27-0017").waitFor();
    await shot(page, "fristen", theme);

    // The same screen in English: the market's vocabulary stays German.
    await page.evaluate(() => localStorage.setItem("mako-desk.sprache", "en"));
    await page.reload();
    await page.getByRole("heading", { name: "Fristen overdue", level: 1 }).waitFor();
    await page.getByText("UTILMD-2026-10-27-0017").waitFor();
    await shot(page, "fristen-englisch", theme);
    await page.evaluate(() => localStorage.removeItem("mako-desk.sprache"));

    await page.goto(`${base}assistent`);
    await page.getByText("Der Assistent liest nur.").waitFor();
    await shot(page, "assistent", theme);

    // Einrichtung: makod's checklist across the deployment — a blocked
    // identity, a service unreachable (unknown, not failing), an answer kept
    // verbatim — then a Probelauf's verdict and its segments.
    await page.goto(`${base}einrichtung`);
    await page.getByRole("list", { name: "Punkte" }).waitFor();
    await page.screenshot({ path: resolve(out, `einrichtung-${theme}.png`), fullPage: true });
    await selectGasRehearsal(page);
    await page.getByRole("button", { name: /Probelauf starten/ }).click();
    await page.locator("[data-urteil]").waitFor();
    await page.locator("[data-urteil]").evaluate((el) => el.scrollIntoView({ block: "start" }));
    await shot(page, "probelauf", theme);

    // The proposal: a sentence pre-fills the interview, each answer offered
    // for confirmation, and makod's files beside it, line by line with sources.
    await page.goto(`${base}einrichtung`);
    await page.getByRole("tablist", { name: "Dateien" }).waitFor();
    await page
      .getByRole("textbox", { name: "Aus einem Satz" })
      .fill(
        "Wir sind Lieferant Strom und Gas, Strom unter 9900357000004, Bilanzkreis 11XBK-STD------Y.",
      );
    await page.getByRole("button", { name: "Vorbelegen" }).click();
    await page.getByRole("list", { name: "Vorgeschlagene Antworten" }).waitFor();
    await page
      .getByRole("heading", { name: "Vorschlag", level: 2 })
      .evaluate((el) => el.scrollIntoView({ block: "start" }));
    await shot(page, "einrichtung-vorschlag", theme);

    // At a phone's width: the sidebar folds into a sheet behind the top bar's
    // button, and the views keep a 16 px gutter with no sideways scroll.
    await page.setViewportSize({ width: 390, height: 844 });
    await page.goto(`${base}einrichtung`);
    await page.getByRole("list", { name: "Punkte" }).waitFor();
    await shot(page, "telefon-einrichtung", theme);
    await page.getByRole("button", { name: "Ansichten öffnen" }).click();
    await page.getByRole("dialog", { name: "Ansichten" }).waitFor();
    await shot(page, "telefon-ansichten", theme);
    await page.keyboard.press("Escape");
    await page.setViewportSize({ width: 1280, height: 800 });

    await page.goto(`${base}kunden?q=Muster`);
    await page.getByText("Musterbäckerei Ostsee GmbH").waitFor();
    await shot(page, "kunden", theme);

    await page.goto(`${base}kunde/${erika.id}`);
    await page.getByRole("heading", { name: "Erika Mustermann", level: 1 }).waitFor();
    await shot(page, "kunde", theme);

    await page.keyboard.press("ControlOrMeta+k");
    await page.keyboard.type("Muster");
    await page.getByRole("menuitem", { name: /Max Mustermann/ }).waitFor();
    await shot(page, "palette-kunden", theme);

    await context.close();
  }
} finally {
  await browser.close();
  await stage.schliessen();
}
