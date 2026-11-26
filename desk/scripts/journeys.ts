// Recorded staff journeys through the production router and the real service clients.
import assert from "node:assert/strict";
import { type BrowserContext, chromium, type Page } from "playwright";
import billingWatch from "../fixtures/billing-watch.json" with { type: "json" };
import caseFile from "../fixtures/klaerfall-lf.json" with { type: "json" };
import { beantworten, FREIGABE } from "./antworten.ts";
import { aufnehmen, buehne, KONTEXT } from "./buehne.ts";

const stage = await buehne();
const browser = await chromium.launch();
const key = FREIGABE.malo_id;

async function tab(role: string, narrow = false, run = "beantwortet") {
  const context = await browser.newContext({
    ...KONTEXT,
    ...(narrow && { viewport: { width: 360, height: 800 }, hasTouch: true }),
  });
  await aufnehmen(context, run);
  await context.route("**/config.json", (r) =>
    r.fulfill({
      json: {
        shadowReview: true,
        demo: { standard: "staff", personas: [{ id: "staff", name: "Demo", rollen: [role] }] },
      },
    }),
  );
  const page = await context.newPage();
  page.setDefaultTimeout(6000);
  return page;
}

// Each override replaces one typed tool answer. Every other request uses the recording.
async function tools(
  context: BrowserContext,
  answer: (tool: string, args: Record<string, unknown>, recorded: unknown) => unknown,
) {
  await context.route("**/mcp", async (route) => {
    const req = route.request();
    const rpc = req.postDataJSON();
    if (!rpc.params?.name) return route.fallback();
    const recorded = beantworten(
      { pathname: new URL(req.url()).pathname, method: req.method(), body: req.postData() },
      "beantwortet",
    );
    const envelope = JSON.parse(recorded.body ?? "{}");
    const result = await answer(
      rpc.params.name,
      rpc.params.arguments,
      envelope.result?.structuredContent,
    );
    if (result === undefined) return route.fallback();
    await route.fulfill({
      json: { ...envelope, result: { content: [], structuredContent: result } },
    });
  });
}

async function palette(page: Page) {
  await page.getByRole("button", { name: /Suchen oder Befehl/ }).click();
  return page.getByRole("dialog", { name: "Befehle" });
}

try {
  // The demo persona arrives from the same config document as a deployed Desk.
  for (const role of ["NB", "LF", "MSB", "ESA"]) {
    const page = await tab(role);
    await page.goto(stage.base);
    const nav = page.getByRole("navigation", { name: "Ansichten" });
    await nav.getByRole("link", { name: "Heute" }).waitFor();
    const links = await nav.getByRole("link").allTextContents();
    assert.equal(links.includes("Kunden"), role === "LF");
    assert.equal(links.includes("Schattenbetrieb"), role === "NB");
    const labels = links.map((label) => label.replace(/\d+$/, "").trim());
    for (const label of labels) {
      const destination = nav.getByRole("link", { name: new RegExp(`^${label}`) });
      const href = await destination.getAttribute("href");
      const dialog = await palette(page);
      await dialog.waitFor();
      const back = dialog.getByRole("button", { name: /Alle Befehle/ });
      if (await back.isVisible()) await back.click();
      await dialog.getByRole("menuitem", { name: label, exact: true }).click();
      await page.getByRole("heading", { name: label, level: 1, exact: true }).waitFor();
      assert.equal(new URL(page.url()).pathname, href);
      assert.equal(await destination.getAttribute("aria-current"), "page");
    }
    for (const label of [...labels].reverse()) {
      await nav.getByRole("link", { name: new RegExp(`^${label}`) }).click();
      await page.getByRole("heading", { name: label, level: 1, exact: true }).waitFor();
    }
    process.stdout.write(
      `${role}: ${labels.length} destinations opened from both navigation and command search.\n`,
    );
    await page.context().close();
  }

  const page = await tab("NB");
  await tools(page.context(), (name, _args, recorded) => {
    if (name !== "get_process" || !recorded || typeof recorded !== "object") return undefined;
    if (!("processes" in recorded) || !Array.isArray(recorded.processes)) return undefined;
    return {
      ...recorded,
      processes: [
        {
          stream_id: "process/buehne/other",
          workflow_name: "wim-device-change",
          process_id: "other",
          deadlines: [
            {
              deadline_id: "earlier",
              label: "Frist",
              art: "prozess",
              due_at: "2026-11-04T10:00:00Z",
            },
          ],
        },
        ...recorded.processes,
      ],
    };
  });
  await page.goto(`${stage.base}freigaben?id=q-1`);
  await page.getByRole("button", { name: `MaLo ${key}` }).click();
  await page.waitForURL((url) => url.searchParams.get("p") === "p-1");
  await page.getByRole("heading", { name: /Lieferantenwechsel/, level: 1 }).waitFor();
  assert.equal(
    await page.getByRole("link", { name: /Lieferantenwechsel/ }).getAttribute("aria-current"),
    "page",
  );
  await page.goBack();
  await page.getByRole("heading", { name: FREIGABE.grund }).waitFor();
  await page.goto(`${stage.base}freigaben?id=unavailable`);
  await page.getByText("Diese Freigabe ist nicht in den angezeigten offenen Freigaben.").waitFor();
  assert.equal(await page.getByRole("button", { name: "Freigeben", exact: true }).count(), 0);
  await page.goto(`${stage.base}prozess?key=${key}&p=unavailable`);
  await page.getByRole("heading", { name: /verlinkte Prozess/ }).waitFor();
  await page.getByRole("link", { name: /Lieferantenwechsel/ }).click();
  await page.getByRole("heading", { name: /Lieferantenwechsel/, level: 1 }).waitFor();
  await page.goto(`${stage.base}schattenbetrieb?id=unavailable`);
  await page.getByText("Der verlinkte Vorgang fehlt in diesem Vergleichsstand.").waitFor();
  await page.getByRole("button", { name: "Zum aktuellen Vergleich" }).click();
  await page.getByRole("grid").waitFor();
  let customerReads = 0;
  await tools(page.context(), (name) => {
    if (name === "get_kunde") customerReads++;
    return undefined;
  });
  await page.goto(`${stage.base}kunde/customer`);
  await page.getByText("Kundenakten gehören zur Rolle Lieferant.").waitFor();
  assert.equal(customerReads, 0);
  await page.context().close();

  const handoff = await tab("LF", false, "klaerfall-lf");
  await handoff.goto(`${stage.base}heute?quelle=klaerfaelle`);
  await handoff.getByRole("button", { name: new RegExp(caseFile.klaerfall.message_ref) }).click();
  await handoff.waitForURL((u) => u.pathname === `/klaerfall/${caseFile.klaerfall.id}`);
  await handoff.getByRole("heading", { level: 1 }).waitFor();
  await handoff
    .context()
    .grantPermissions(["clipboard-read", "clipboard-write"], { origin: stage.base });
  await handoff.getByRole("button", { name: "Falllink kopieren" }).click();
  await handoff.getByText("Falllink kopiert.").waitFor();
  const caseUrl = await handoff.evaluate(() => navigator.clipboard.readText());
  assert.equal(caseUrl, new URL(`klaerfall/${caseFile.klaerfall.id}`, stage.base).href);
  const colleague = await tab("LF", false, "klaerfall-lf");
  await colleague.goto(`${caseUrl}?from=queue#note`);
  await colleague
    .getByRole("heading", { name: new RegExp(caseFile.klaerfall.ursache_code), level: 1 })
    .waitFor();
  await colleague.evaluate(() => {
    Object.defineProperty(navigator, "clipboard", { value: undefined, configurable: true });
  });
  await colleague.getByRole("button", { name: "Falllink kopieren" }).click();
  assert.equal(
    await colleague.getByRole("textbox", { name: /Kopier den Falllink/ }).inputValue(),
    caseUrl,
  );
  await colleague.context().close();
  await handoff.goBack();
  await handoff.getByRole("button", { name: new RegExp(caseFile.klaerfall.message_ref) }).waitFor();
  assert.equal(new URL(handoff.url()).searchParams.get("quelle"), "klaerfaelle");
  await handoff.context().close();

  const phone = await tab("NB", true);
  await tools(phone.context(), (name) =>
    name === "list_overdue_processes"
      ? {
          overdue: [
            {
              process_id: "p-1",
              family: "gpke",
              pid: 55001,
              state: "running",
              malo_id: key,
              started_at: "2026-11-01T10:00:00Z",
              deadline_at: "2026-11-05T10:00:00Z",
            },
          ],
          count: 1,
          saturated: false,
          limit: 500,
        }
      : undefined,
  );
  await phone.goto(`${stage.base}fristen?id=p-1`);
  await phone.getByRole("button", { name: "Zurück zur Liste" }).tap();
  await phone.getByRole("row", { name: new RegExp(key) }).focus();
  await phone.keyboard.press("Enter");
  await phone.getByRole("button", { name: "Zurück zur Liste" }).waitFor();
  await phone.getByRole("button", { name: "Ansichten öffnen" }).tap();
  await phone.getByRole("dialog").getByRole("link", { name: "Heute" }).tap();
  await phone.getByRole("heading", { name: "Heute", level: 1 }).waitFor();
  await phone.getByRole("button", { name: "Ansichten öffnen" }).tap();
  await phone.getByRole("dialog").getByRole("link", { name: "Heute" }).tap();
  await phone.getByRole("dialog").waitFor({ state: "hidden" });
  await phone.goto(`${stage.base}freigaben?id=q-1`);
  await phone.getByRole("heading", { name: FREIGABE.grund }).waitFor();
  const mobileCommands = await palette(phone);
  await mobileCommands.getByRole("button", { name: /Alle Befehle/ }).tap();
  await mobileCommands.getByRole("menuitem", { name: "Zustellungen", exact: true }).tap();
  await phone.getByRole("heading", { name: "Zustellungen", level: 1 }).waitFor();
  await phone.context().close();

  const sales = await tab("LF");
  let finishSearch: (() => void) | undefined;
  const waiting = new Promise<void>((resolve) => {
    finishSearch = resolve;
  });
  await tools(sales.context(), async (name, args) => {
    if (name !== "search_kunden") return undefined;
    const q = args.query;
    if (q === "Beta") await waiting;
    return {
      query: q,
      mehr: false,
      treffer: [{ id: "customer", name: `${q} GmbH`, kunden_nr: "K-10", lieferstellen: 1 }],
    };
  });
  await sales.goto(`${stage.base}kunden?q=Alpha`);
  await sales.getByRole("link", { name: /Alpha GmbH/ }).waitFor();
  await sales.getByRole("searchbox", { name: "Kunde" }).fill("Beta");
  await sales.getByText("Suche läuft …").waitFor();
  assert.equal(await sales.getByRole("link", { name: /Alpha GmbH/ }).count(), 0);
  finishSearch?.();
  await sales.getByRole("link", { name: /Beta GmbH/ }).waitFor();
  await sales.context().close();
  const payout = await tab("LF");
  await payout.context().route("**/api/v1/credit-payouts?**", (route) =>
    route.fulfill({
      json: {
        count: 1,
        overdue_count: 1,
        saturated: false,
        payouts: [
          {
            payout_id: "credit",
            malo_id: key,
            amount_eur: "42.10",
            due_on: "2026-11-01",
            rechnungsnummer: "RE-1",
          },
        ],
      },
    }),
  );
  const reference = "41203768152";
  await tools(payout.context(), (name, args) => {
    if (name === "list_klaerfaelle")
      return { klaerfaelle: [{ ...caseFile.klaerfall, message_ref: reference }], saturated: false };
    if (name === "kunden_zu_malos") {
      assert(Array.isArray(args.malos) && !args.malos.includes(reference));
      return {
        kunden: [{ malo_id: key, kunden_id: "customer", name: "Muster GmbH", kunden_nr: "K-10" }],
      };
    }
    return undefined;
  });
  await payout.goto(`${stage.base}heute`);
  await payout.getByRole("button", { name: new RegExp(reference) }).waitFor();
  await payout.getByRole("button", { name: /Guthaben.*Muster GmbH/ }).click();
  await payout.waitForURL((url) => url.pathname === "/zahlungen");
  await payout.context().close();

  const queue = await tab("LF");
  const batches: number[] = [];
  const records = Array.from({ length: 150 }, (_, i) => {
    const stem = String(5123860000 + i);
    const sum = [...stem].reduce((n, d, j) => n + Number(d) * (j % 2 === 0 ? 1 : 2), 0);
    return { id: String(i), malo_id: stem + ((10 - (sum % 10)) % 10) };
  });
  await tools(queue.context(), (name, args) => {
    if (name === "kunden_zu_malos") {
      assert(Array.isArray(args.malos));
      batches.push(args.malos.length);
      return { kunden: [] };
    }
    if (name === "list_open_processes" && args.pids)
      return {
        prozesse: records.slice(0, 50).map((r) => ({
          ...r,
          process_id: r.id,
          pid: 55001,
          started_at: FREIGABE.created_at,
          deadline_at: FREIGABE.expires_at,
        })),
        weiter: null,
      };
    if (name === "list_pending_approvals")
      return {
        freigaben: records.slice(50, 100).map((r) => ({ ...FREIGABE, ...r, marktrolle: "LF" })),
        count: 50,
        saturated: false,
      };
    if (name === "list_unbilled_periods")
      return {
        ...billingWatch,
        periods: records
          .slice(100)
          .map((r) => ({ ...billingWatch.periods[0], malo_id: r.malo_id })),
        count: 50,
      };
    return undefined;
  });
  await queue.goto(`${stage.base}heute`);
  const pages = queue.getByRole("navigation", { name: "Arbeitsliste durchblättern" });
  await pages.getByText(/1–100 von/).waitFor();
  await pages.getByRole("link", { name: "Weiter" }).click();
  await pages.getByText(/101–/).waitFor();
  assert.equal(new URL(queue.url()).searchParams.get("seite"), "2");
  await queue.reload();
  await pages.getByText(/101–/).waitFor();
  await pages.getByRole("link", { name: "Zurück" }).click();
  await pages.getByText(/1–100 von/).waitFor();
  assert(batches.includes(100) && Math.max(...batches) <= 100, JSON.stringify(batches));
  process.stdout.write(`Visible-page customer lookup batch sizes: ${batches.join(", ")}\n`);
  await queue.context().close();
  process.stdout.write(
    "Four personas, exact case handoff, browser Back, mobile drill-down and customer lookup passed.\n",
  );
} finally {
  await browser.close();
  await stage.schliessen();
}
