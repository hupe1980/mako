import { QueryClient, QueryClientProvider } from "@tanstack/react-query";
import { createMemoryHistory, RouterProvider } from "@tanstack/react-router";
import { act, cleanup, fireEvent, render, screen, waitFor, within } from "@testing-library/react";
import { afterEach, describe, expect, it, vi } from "vitest";
import { RolleProvider } from "../app/rollen";
import { createDeskRouter } from "../app/router";
import type { ProcessdSperrOrderDetail } from "../data/api/schema";
import { vergessen } from "../data/verweigert";
import { katalogErsetzen, setSprache } from "../i18n";
import { AUFTRAEGE, BESTAETIGT, STORNIERT, UNBEANTWORTET } from "../test-support/sperrauftraege";

// The NB's Sperr queue: processd orders it and says what each order waits
// for and which codes fit; the Desk sends the one the person chose, after the
// hold, and never counts a visit twice.

interface Put {
  url: string;
  body: unknown;
}

/** processd with `auftraege`; `antwort` answers every PUT. */
function stub(
  auftraege: ProcessdSperrOrderDetail[] = AUFTRAEGE,
  antwort: () => Response = () => new Response(null, { status: 204 }),
) {
  const puts: Put[] = [];
  const gelesen: string[] = [];
  vi.stubGlobal(
    "fetch",
    vi.fn(async (url: string, init?: RequestInit) => {
      const u = new URL(url, "http://desk");
      if (u.pathname.startsWith("/svc/processd/api/v1/sperr-orders")) {
        if (init?.method === "PUT") {
          puts.push({ url: u.pathname, body: JSON.parse(String(init.body)) });
          return antwort();
        }
        gelesen.push(`${u.pathname}${u.search}`);
        const id = u.pathname.split("/")[6];
        if (id) {
          const o = auftraege.find((a) => a.id === id);
          return o ? Response.json(o) : Response.json({ detail: "Not Found" }, { status: 404 });
        }
        const schritt = u.searchParams.get("schritt");
        return Response.json({
          orders: auftraege.filter((a) => !schritt || a.schritt === schritt),
          saturated: false,
        });
      }
      if (url.startsWith("/svc/agentd/")) return Response.json([]);
      if (!init?.body) return Response.json({});
      const m = JSON.parse(String(init.body));
      return new Response(JSON.stringify({ jsonrpc: "2.0", id: m.id, result: {} }), {
        headers: { "content-type": "application/json", "mcp-session-id": "s" },
      });
    }),
  );
  return { puts, gelesen };
}

async function open(path: string, rolle = "netz") {
  localStorage.setItem("mako-desk.rolle", rolle);
  const router = createDeskRouter(createMemoryHistory({ initialEntries: [path] }));
  await router.load();
  render(
    <QueryClientProvider
      client={new QueryClient({ defaultOptions: { queries: { retry: false } } })}
    >
      <RolleProvider>
        <RouterProvider router={router} />
      </RolleProvider>
    </QueryClientProvider>,
  );
  return router;
}

const flush = () =>
  act(async () => {
    window.dispatchEvent(new Event("pagehide"));
  });

const knopf = (name: string) => screen.getByRole<HTMLButtonElement>("button", { name });

afterEach(() => {
  cleanup();
  vi.unstubAllGlobals();
  vergessen();
  localStorage.clear();
  katalogErsetzen(null);
  setSprache("de");
});

describe("the queue", () => {
  it("keeps processd's order, costs one read, and filters at processd", async () => {
    const { gelesen } = stub();
    const router = await open("/sperrauftraege");
    const grid = await screen.findByRole("grid", { name: "Sperr- und Entsperraufträge" });
    expect(
      within(grid)
        .getAllByRole("row")
        .map((r) => r.getAttribute("data-key")),
    ).toEqual(["s-1", "s-2", "s-3"]);
    expect(gelesen).toEqual(["/svc/processd/api/v1/sperr-orders?limit=100"]);

    fireEvent.click(screen.getByRole("radio", { name: "Antwort" }));
    await waitFor(() => expect(router.state.location.search).toEqual({ schritt: "antwort" }));
    await waitFor(() => expect(within(grid).getAllByRole("row").length).toBe(1));
    expect(gelesen.at(-1)).toBe("/svc/processd/api/v1/sperr-orders?schritt=antwort&limit=100");
  });

  it("opens an order the page does not hold, and says when there is none", async () => {
    stub([{ ...BESTAETIGT, id: "s-9" }]);
    await open("/sperrauftraege?schritt=antwort&id=s-9");
    expect(await screen.findByRole("heading", { name: "Sperrung ausführen" })).toBeTruthy();
    cleanup();
    await open("/sperrauftraege?id=weg");
    expect(await screen.findByText("Dieser Auftrag ist nicht bekannt.")).toBeTruthy();
  });

  it("asks nothing in a role that has no such orders", async () => {
    const { gelesen } = stub();
    await open("/sperrauftraege?id=s-2", "lieferant");
    expect(await screen.findByText(/beantwortet der Netzbetreiber/)).toBeTruthy();
    expect(gelesen).toEqual([]);
  });
});

describe("the answer to an order", () => {
  it("preselects the proposed refusal and sends it after the hold", async () => {
    const { puts } = stub();
    await open("/sperrauftraege?id=s-2");
    expect(await screen.findByText(/hätte spätestens am 27.10.2026 eingehen müssen/)).toBeTruthy();
    expect(screen.getByText("Lindenweg 4")).toBeTruthy();
    const code = screen.getByRole<HTMLInputElement>("radio", { name: /^A06/ });
    expect(code.checked).toBe(true);
    // The confirming codes stand on the other side.
    expect(screen.queryByRole("radio", { name: /^A08/ })).toBeNull();

    fireEvent.click(knopf("Ablehnen"));
    expect(puts).toEqual([]);
    await flush();
    await waitFor(() =>
      expect(puts).toEqual([
        { url: "/svc/processd/api/v1/sperr-orders/s-2/answer", body: { antwortcode: "A06" } },
      ]),
    );
    expect(await screen.findByText("Die Antwort ist gesendet.")).toBeTruthy();
  });

  it("asks for the reason and the costs only where the code does", async () => {
    const { puts } = stub();
    await open("/sperrauftraege?id=s-2");
    fireEvent.click(await screen.findByRole("radio", { name: /^A05/ }));
    expect(knopf("Ablehnen").disabled).toBe(true);
    fireEvent.change(screen.getByLabelText("Begründung für den Lieferanten"), {
      target: { value: "Der Zugang ist verschüttet." },
    });
    expect(knopf("Ablehnen").disabled).toBe(false);

    fireEvent.click(screen.getByRole("radio", { name: "Bestätigen" }));
    fireEvent.click(await screen.findByRole("radio", { name: /^A09/ }));
    expect(screen.queryByLabelText("Begründung für den Lieferanten")).toBeNull();
    fireEvent.change(screen.getByLabelText("Wie die Kosten entstehen"), {
      target: { value: "Zwei Monteure" },
    });
    fireEvent.change(screen.getByLabelText("Mindestens (€)"), { target: { value: "120,50" } });
    // One amount is no span.
    expect(knopf("Bestätigen").disabled).toBe(true);
    fireEvent.change(screen.getByLabelText("Höchstens (€)"), { target: { value: "1.180" } });
    fireEvent.click(knopf("Bestätigen"));
    await flush();
    await waitFor(() =>
      expect(puts.map((p) => p.body)).toEqual([
        {
          antwortcode: "A09",
          kosten: {
            beschreibung: "Zwei Monteure",
            spanne: { mindestbetrag: "120.50", hoechstbetrag: "1180" },
          },
        },
      ]),
    );
  });

  it("keeps what was filled in when the decision is taken back", async () => {
    const { puts } = stub();
    await open("/sperrauftraege?id=s-2");
    fireEvent.click(await screen.findByRole("radio", { name: /^A01/ }));
    fireEvent.click(knopf("Ablehnen"));
    fireEvent.click(await screen.findByRole("button", { name: /Rückgängig/ }));
    expect((await screen.findByRole<HTMLInputElement>("radio", { name: /^A01/ })).checked).toBe(
      true,
    );
    await flush();
    expect(puts).toEqual([]);
  });

  it("withholds the form from an account processd refuses", async () => {
    stub([{ ...UNBEANTWORTET, darf_antworten: false }]);
    await open("/sperrauftraege?id=s-2");
    expect(await screen.findByText("Dein Konto darf Aufträge nicht beantworten.")).toBeTruthy();
    expect(screen.queryByRole("button", { name: "Ablehnen" })).toBeNull();
  });
});

describe("a Stornierung", () => {
  it("comes before everything else and takes only the codes that fit", async () => {
    const { puts } = stub();
    await open("/sperrauftraege?id=s-1");
    const form = await screen.findByRole("region", { name: "Stornierung beantworten" });
    expect(within(form).getAllByRole("radio").length).toBe(STORNIERT.stornierungsantworten.length);
    expect(screen.queryByRole("region", { name: "Auftrag beantworten" })).toBeNull();
    fireEvent.click(within(form).getByRole("radio", { name: /^A03/ }));
    fireEvent.click(within(form).getByRole("button", { name: "Bestätigen" }));
    await flush();
    await waitFor(() =>
      expect(puts).toEqual([
        {
          url: "/svc/processd/api/v1/sperr-orders/s-1/cancellation-answer",
          body: { antwortcode: "A03" },
        },
      ]),
    );
  });
});

describe("the report of a visit", () => {
  it("states the time in Berlin whatever zone the browser runs in", async () => {
    const { puts } = stub();
    await open("/sperrauftraege?id=s-3");
    fireEvent.click(await screen.findByRole("radio", { name: "Ausgeführt" }));
    const wann = screen.getByLabelText<HTMLInputElement>("Ausgeführt am, deutsche Zeit");
    // Nothing is carried out before the Lieferant ordered it.
    expect(wann.min).toBe("2026-10-26T11:00");
    fireEvent.change(wann, { target: { value: "2026-11-05T09:30" } });
    fireEvent.click(knopf("Melden"));
    await flush();
    await waitFor(() =>
      expect(puts).toEqual([
        {
          url: "/svc/processd/api/v1/sperr-orders/s-3/execute",
          body: { executed_at: "2026-11-05T09:30:00+01:00", pruefschritt_code: "A07" },
        },
      ]),
    );
  });

  it("says whether the order stays open, and names the visits it knows of", async () => {
    const { puts } = stub([{ ...BESTAETIGT, sperrversuche: 1 }]);
    await open("/sperrauftraege?id=s-3");
    fireEvent.click(await screen.findByRole("radio", { name: "Nicht ausgeführt" }));
    fireEvent.click(screen.getByRole("radio", { name: /^A08/ }));
    expect(screen.getByText("Der Auftrag bleibt offen für einen weiteren Besuch.")).toBeTruthy();
    expect(knopf("Melden").disabled).toBe(true);
    fireEvent.change(screen.getByLabelText("Was der Lieferant dazu liest"), {
      target: { value: "Niemand angetroffen" },
    });
    fireEvent.click(screen.getByRole("radio", { name: "Niemand" }));
    fireEvent.click(screen.getByRole("checkbox"));
    expect(screen.getByText(/Der Auftrag ist damit beendet/)).toBeTruthy();
    fireEvent.click(knopf("Melden"));
    await flush();
    await waitFor(() =>
      expect(puts).toEqual([
        {
          url: "/svc/processd/api/v1/sperr-orders/s-3/fail",
          body: {
            reason: "Niemand angetroffen",
            pruefschritt_code: "A08",
            bisherige_versuche: 1,
            msb_refused: false,
            endgueltig: true,
            responsible: "nobody",
          },
        },
      ]),
    );
  });

  it("reads the order again after a lost reply and offers the same report", async () => {
    const { gelesen } = stub(AUFTRAEGE, () => new Response("", { status: 502 }));
    await open("/sperrauftraege?id=s-3");
    fireEvent.click(await screen.findByRole("radio", { name: "Messstellenbetreiber lehnt ab" }));
    fireEvent.change(screen.getByLabelText("Was der Lieferant dazu liest"), {
      target: { value: "Kein Zugang" },
    });
    const vorher = gelesen.length;
    fireEvent.click(knopf("Melden"));
    await flush();
    expect(await screen.findByText("Unklar, ob das angekommen ist")).toBeTruthy();
    expect(gelesen.length).toBeGreaterThan(vorher);
    expect(knopf("Melden").disabled).toBe(false);
    expect(screen.getByLabelText<HTMLTextAreaElement>("Was der Lieferant dazu liest").value).toBe(
      "Kein Zugang",
    );
  });

  it("shows processd's refusal in the catalogue's words", async () => {
    stub(AUFTRAEGE, () =>
      Response.json(
        { code: "visit_already_reported", detail: "the order already counts 1" },
        { status: 409 },
      ),
    );
    await open("/sperrauftraege?id=s-3");
    fireEvent.click(await screen.findByRole("radio", { name: "Ausgeführt" }));
    fireEvent.click(knopf("Melden"));
    await flush();
    expect(await screen.findByText(/Dieser Besuch ist schon gemeldet/)).toBeTruthy();
  });
});

describe("its words", () => {
  it("come from the catalogue in every state of the forms", async () => {
    const marke = <T,>(k: T): T => {
      if (typeof k === "string") return `⟪${k}⟫` as T;
      if (typeof k === "function")
        return ((...a: unknown[]) => `⟪${(k as (...a: unknown[]) => string)(...a)}⟫`) as T;
      return Object.fromEntries(Object.entries(k as object).map(([n, v]) => [n, marke(v)])) as T;
    };
    katalogErsetzen(null, marke);
    stub();
    await open("/sperrauftraege?id=s-1");
    await screen.findByRole("region", { name: "⟪Stornierung beantworten⟫" });
    const bericht = screen.getByRole("region", { name: "⟪Besuch melden⟫" });
    fireEvent.click(within(bericht).getByRole("radio", { name: "⟪Nicht ausgeführt⟫" }));
    const woerter = [...bericht.querySelectorAll("h3, p, button, label:not(:has(input))")]
      .filter((el) => !el.querySelector("[lang=de]"))
      .map((el) => el.textContent ?? "");
    expect(woerter.length).toBeGreaterThan(4);
    expect(woerter.filter((x) => x && !/^⟪.*⟫$/s.test(x))).toEqual([]);
  });
});
