// Recorded staff journeys through the production router and the real service clients.
import assert from "node:assert/strict";
import AxeBuilder from "@axe-core/playwright";
import { type BrowserContext, chromium, type Locator, type Page } from "playwright";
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
      {
        pathname: new URL(req.url()).pathname,
        suche: "",
        method: req.method(),
        body: req.postData(),
      },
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

async function openWithKeyboard(page: Page, target: Locator) {
  await target.waitFor();
  const stops: string[] = [];
  for (let i = 0; i < 40; i++) {
    if (await target.evaluate((element) => element === document.activeElement)) {
      await page.keyboard.press("Enter");
      return;
    }
    stops.push(
      await page.evaluate(() => {
        const el = document.activeElement;
        return el?.getAttribute("aria-label") ?? el?.textContent?.trim().slice(0, 60) ?? "";
      }),
    );
    await page.keyboard.press("Tab");
  }
  throw new Error(`Keyboard could not reach the destination: ${stops.join("\n")}`);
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
  await page.getByRole("heading", { name: /gehört zum eigenen Unternehmen/ }).waitFor();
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
  await phone.getByRole("heading", { name: /gehört zum eigenen Unternehmen/ }).waitFor();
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
      return {
        klaerfaelle: [{ ...caseFile.klaerfall, message_ref: reference }],
        gesamt: 1,
        gruppen: [],
      };
    if (name === "kunden_zu_malos") {
      assert(Array.isArray(args.malos) && !args.malos.includes(reference));
      return {
        kunden: [{ malo_id: key, customer_id: "customer", name: "Muster GmbH", kunden_nr: "K-10" }],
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
    return {
      id: `00000000-0000-4000-8000-${String(i + 1).padStart(12, "0")}`,
      malo_id: stem + ((10 - (sum % 10)) % 10),
    };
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
        gesamt: 50,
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
  const cursor = "2026-11-26T10:00:00.123456+01:00~00000000-0000-4000-8000-000000000050";
  const tailRecord = records[50];
  const arrival = records[51];
  assert(tailRecord && arrival);
  const customer = "Energiegenossenschaft am Musterstädter Bürgerpark";
  const boundaries: unknown[] = [];
  let earlier = false;
  await tools(queue.context(), (name, args, recorded) => {
    if (
      name === "kunden_zu_malos" &&
      Array.isArray(args.malos) &&
      args.malos.length === 1 &&
      args.malos[0] === tailRecord.malo_id
    ) {
      return {
        kunden: [
          {
            malo_id: tailRecord.malo_id,
            customer_id: tailRecord.id,
            kunden_nr: "K-51",
            name: customer,
          },
        ],
      };
    }
    if (
      name === "get_process" &&
      args.business_key === tailRecord.malo_id &&
      recorded &&
      typeof recorded === "object" &&
      "processes" in recorded &&
      Array.isArray(recorded.processes)
    ) {
      return {
        ...recorded,
        business_key: tailRecord.malo_id,
        processes: [
          {
            ...recorded.processes[0],
            process_id: tailRecord.id,
            stream_id: `process/buehne/${tailRecord.id}`,
          },
        ],
      };
    }
    if (name !== "list_open_processes" || !args.pids) return undefined;
    assert.equal(args.limit, 50);
    boundaries.push(args.nach);
    const page = !args.nach
      ? records.slice(0, 50)
      : args.nach === cursor
        ? records.slice(50, 51)
        : [];
    if (earlier && !args.nach) page.unshift(arrival);
    return {
      prozesse: page.slice(0, 50).map((r) => ({
        process_id: r.id,
        malo_id: r.malo_id,
        pid: 55001,
        started_at: FREIGABE.created_at,
        deadline_at: FREIGABE.expires_at,
      })),
      weiter: args.nach ? null : cursor,
    };
  });
  await queue.reload();
  await queue
    .getByRole("list", { name: "Arbeitsvorrat" })
    .getByRole("link", { name: /^Anmeldungen/ })
    .click();
  const next = pages.getByRole("link", { name: "Weiter" });
  await next.waitFor();
  assert.equal(await queue.locator('li[data-quelle="anmeldungen"]').count(), 50);
  const end = queue.getByRole("navigation", { name: "Weiter am Listenende" });
  await end.getByRole("link", { name: "Weiter" }).click();
  await queue.getByRole("button", { name: new RegExp(tailRecord.malo_id) }).waitFor();
  assert.equal(await end.count(), 0);
  await queue.goBack();
  await next.waitFor();
  earlier = true;
  await openWithKeyboard(queue, next);
  const last = queue.getByRole("button", { name: new RegExp(tailRecord.malo_id) });
  await last.waitFor();
  assert(
    await queue
      .getByRole("heading", { level: 1, name: "Anmeldungen" })
      .evaluate((heading) => heading === document.activeElement),
  );
  await queue.getByText("Einträge auf dieser Seite: 1").waitFor();
  assert.equal(new URL(queue.url()).searchParams.get("nach"), cursor);
  const continuationUrl = queue.url();
  assert.equal(await queue.locator('li[data-quelle="anmeldungen"]').count(), 1);
  assert.equal(await next.count(), 0);
  await queue.setViewportSize({ width: 320, height: 800 });
  const subject = last.getByText(customer, { exact: true });
  await subject.waitFor();
  assert(
    await subject.evaluate(
      (el) => el.scrollWidth <= el.clientWidth && el.scrollHeight <= el.clientHeight,
    ),
  );
  assert(await queue.evaluate(() => document.documentElement.scrollWidth === innerWidth));
  const audit = await new AxeBuilder({ page: queue })
    .include("main")
    .withTags(["wcag2a", "wcag2aa", "wcag21a", "wcag21aa", "wcag22aa"])
    .analyze();
  assert.deepEqual(
    audit.violations.map(({ id }) => id),
    [],
  );
  await openWithKeyboard(queue, last);
  await queue.waitForURL(
    (url) => url.pathname === "/prozess" && url.searchParams.get("p") === tailRecord.id,
  );
  await queue.getByRole("heading", { name: /Lieferantenwechsel/, level: 1 }).waitFor();
  await queue.goBack();
  await last.waitFor();
  assert.equal(queue.url(), continuationUrl);
  await queue.reload();
  await last.waitFor();
  assert.equal(queue.url(), continuationUrl);
  assert.equal(boundaries.at(-1), cursor);
  await openWithKeyboard(queue, pages.getByRole("link", { name: "Zum Anfang" }));
  await queue.getByRole("button", { name: new RegExp(arrival.malo_id) }).waitFor();
  assert.equal(new URL(queue.url()).searchParams.has("nach"), false);

  await queue.goto(`${stage.base}heute?quelle=anmeldungen&nach=empty`);
  await queue.getByText("Keine offenen Anmeldungen auf dieser Seite.").waitFor();
  await pages.getByRole("link", { name: "Zum Anfang" }).waitFor();
  await queue.context().route("**/mcp", (route) => {
    const rpc = route.request().postDataJSON();
    if (rpc.params?.name !== "list_open_processes" || rpc.params.arguments.nach !== "invalid")
      return route.fallback();
    return route.fulfill({
      json: {
        jsonrpc: "2.0",
        id: rpc.id,
        error: { code: -32602, message: "nach is not a weiter" },
      },
    });
  });
  await queue.goto(`${stage.base}heute?quelle=anmeldungen&nach=invalid`);
  await queue.getByText("Die Anmeldungen konnten nicht geladen werden.").waitFor();
  assert.equal(await queue.getByText("Keine offenen Anmeldungen auf dieser Seite.").count(), 0);
  await pages.getByRole("link", { name: "Zum Anfang" }).click();
  await queue.getByRole("button", { name: new RegExp(arrival.malo_id) }).waitFor();
  const otherRole = await tab("NB", true);
  let registrationReads = 0;
  await tools(otherRole.context(), (name, args) => {
    if (name === "list_open_processes" && args.pids) registrationReads++;
    return undefined;
  });
  await otherRole.goto(`${stage.base}heute?quelle=anmeldungen&nach=empty`);
  await otherRole.getByText("Diese Arbeitsliste gehört zur Rolle Lieferant.").waitFor();
  assert.equal(registrationReads, 0);
  await otherRole.context().close();
  await queue.context().close();
  process.stdout.write(
    "Four personas, exact case handoff, browser Back, mobile drill-down and customer lookup passed.\n",
  );
} finally {
  await browser.close();
  await stage.schliessen();
}
