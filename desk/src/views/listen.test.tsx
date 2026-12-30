import { QueryClient, QueryClientProvider } from "@tanstack/react-query";
import { createMemoryHistory, RouterProvider } from "@tanstack/react-router";
import { cleanup, fireEvent, render, screen, waitFor, within } from "@testing-library/react";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { RolleProvider } from "../app/rollen";
import { createDeskRouter } from "../app/router";

// The lists an operator works through: every entry can be reached, a page is
// never taken for the whole queue, and one failed read keeps the others.

type Args = Record<string, unknown>;
type Aufruf = { tool: string; args: Args };

/** Answers MCP reads by `service/tool` and REST reads by path; the rest is silent. */
function stub(
  mcp: Record<string, (args: Args) => unknown>,
  rest: Record<string, () => Response> = {},
): Aufruf[] {
  const aufrufe: Aufruf[] = [];
  vi.stubGlobal(
    "fetch",
    vi.fn(async (url: string | Request, init?: RequestInit) => {
      const ziel = typeof url === "string" ? url : url.url;
      const pfad = new URL(ziel, "http://desk").pathname;
      const antwort = Object.entries(rest).find(([p]) => pfad.startsWith(p));
      if (antwort) return antwort[1]();
      if (pfad.startsWith("/svc/agentd/")) return Response.json([]);
      if (!pfad.endsWith("/mcp")) return new Response(null, { status: 503 });
      const m = JSON.parse(String(init?.body));
      if (m.id === undefined) return new Response(null, { status: 202 });
      let result: unknown = {};
      if (m.method === "tools/call") {
        const tool = `${pfad.split("/")[2]}/${m.params.name}`;
        aufrufe.push({ tool, args: m.params.arguments });
        const f = mcp[tool];
        if (!f) return new Response("down", { status: 503 });
        result = { structuredContent: f(m.params.arguments) };
      }
      return new Response(JSON.stringify({ jsonrpc: "2.0", id: m.id, result }), {
        headers: { "content-type": "application/json", "mcp-session-id": "s" },
      });
    }),
  );
  return aufrufe;
}

async function open(path: string) {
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

const freigabe = (id: string, location: string) => ({
  id,
  process_id: `p-${id}`,
  pid: 35003,
  malo_id: null,
  marktrolle: "NB",
  grund: { code: "quote_requested", params: { location } },
  art: "eskaliert",
  antwort: null,
  codes_freigeben: null,
  codes_ablehnen: null,
  fakten_freigeben: [],
  fakten_ablehnen: [],
  bemerkung_freigeben: true,
  bemerkung_ablehnen: true,
  kann_freigeben: true,
  kann_ablehnen: true,
  status: "Pending",
  expires_at: "2031-01-02T09:00:00Z",
  created_at: "2031-01-01T08:00:00Z",
  decided_by: null,
  decided_at: null,
});

const fall = (id: string, over: Args = {}) => ({
  id,
  message_ref: `UTILMD-${id}`,
  process_id: null,
  pid: 55001,
  origins: ["dead_letter"],
  partner_mp_id: "9900357000004",
  ursache_code: "Z29",
  ursache_liste: "APERAK",
  bedeutung: null,
  aktion: "retry_with_correction",
  hinweis: "resend",
  befehl: null,
  due_at: "2031-01-03T10:00:00Z",
  due_source: null,
  overdue: false,
  occurrences: 1,
  opened_at: "2031-01-01T08:00:00Z",
  ...over,
});

const verlauf = () => ({ process_id: "p", workflow_name: "w", eintraege: [] });

beforeEach(() => {
  localStorage.setItem("mako-desk.rolle", "netz");
});

afterEach(() => {
  cleanup();
  vi.unstubAllGlobals();
  localStorage.removeItem("mako-desk.rolle");
});

describe("the Freigaben list", () => {
  it("pages by the service's key, counts the whole queue and keeps the page on selection", async () => {
    const aufrufe = stub({
      "processd/list_pending_approvals": (a) =>
        a.nach
          ? { freigaben: [freigabe("c", "MeLo C"), freigabe("d", "MeLo D")], gesamt: 312 }
          : { freigaben: [freigabe("a", "MeLo A")], gesamt: 312, weiter: "key-a" },
      "processd/get_process_history": verlauf,
    });
    const router = await open("/freigaben");
    expect(await screen.findByText("312 insgesamt")).toBeTruthy();
    expect(screen.queryByRole("link", { name: /Erste Seite|Zum Anfang/ })).toBeNull();
    const blaettern = screen.getByRole("navigation", { name: "Liste durchblättern" });
    fireEvent.click(within(blaettern).getByRole("link"));
    fireEvent.click(await screen.findByRole("row", { name: /MeLo D/ }));
    await waitFor(() => expect(router.state.location.search).toEqual({ nach: "key-a", id: "d" }));
    expect(
      aufrufe.filter((c) => c.tool.endsWith("list_pending_approvals")).map((c) => c.args.nach),
    ).toContain("key-a");
  });

  it("asks processd for a MaLo instead of searching the page", async () => {
    const aufrufe = stub({
      "processd/list_pending_approvals": (a) =>
        a.malo_id
          ? { freigaben: [], gesamt: 0 }
          : { freigaben: [freigabe("a", "MeLo A")], gesamt: 312, weiter: "key-a" },
      "processd/get_process_history": verlauf,
    });
    await open("/freigaben");
    fireEvent.change(await screen.findByLabelText("MaLo-ID"), {
      target: { value: " 51238696012 " },
    });
    fireEvent.click(screen.getByRole("button", { name: "Suchen" }));
    expect(await screen.findByText("Zu 51238696012 wartet keine Freigabe.")).toBeTruthy();
    expect(aufrufe.some((c) => c.args.malo_id === "51238696012")).toBe(true);
    fireEvent.click(screen.getByRole("button", { name: "Alle zeigen" }));
    expect(await screen.findByRole("row", { name: /MeLo A/ })).toBeTruthy();
  });

  it("opens a linked Freigabe that lies beyond the page", async () => {
    stub({
      "processd/list_pending_approvals": () => ({
        freigaben: [freigabe("a", "MeLo A")],
        gesamt: 312,
        weiter: "key-a",
      }),
      "processd/get_queue_entry": () => freigabe("z", "MeLo Z"),
      "processd/get_process_history": verlauf,
    });
    await open("/freigaben?id=z");
    expect(await screen.findByRole("heading", { name: /MeLo Z/ })).toBeTruthy();
    expect(screen.getByRole("radio", { name: "Freigeben" })).toBeTruthy();
  });

  it("asks for a decision where the Desk does not know the reason, never showing the code", async () => {
    stub({
      "processd/list_pending_approvals": () => ({
        freigaben: [{ ...freigabe("a", "x"), grund: { code: "brand_new", params: {} } }],
        gesamt: 1,
      }),
      "processd/get_process_history": verlauf,
    });
    await open("/freigaben");
    expect(
      await screen.findByRole("heading", { name: "Hier braucht es deine Entscheidung." }),
    ).toBeTruthy();
    expect(screen.getByText("brand_new").closest("details")?.open).toBe(false);
  });
});

describe("the Klärfälle list", () => {
  const antwort = (a: Args) => ({
    klaerfaelle: a.nach ? [fall("k-51")] : [fall("k-1"), fall("k-2", { due_at: null })],
    gesamt: 73,
    gruppen: [
      {
        partner_mp_id: "9900357000004",
        ursache_code: "Z29",
        ursache_liste: "APERAK",
        bedeutung: null,
        anzahl: 71,
      },
      {
        partner_mp_id: null,
        ursache_code: "unknown_pid",
        ursache_liste: "dead_letter",
        bedeutung: null,
        anzahl: 1,
      },
    ],
    weiter: a.nach ? null : "key-2",
  });
  const namen = () => ({ partner: [{ mp_id: "9900357000004", name: "Netz Nord" }] });

  it("names the frequent causes with their totals and narrows the list to one", async () => {
    const aufrufe = stub({
      "processd/list_klaerfaelle": antwort,
      "marktd/partner_namen": namen,
    });
    const router = await open("/klaerfaelle");
    const gruppen = await screen.findByRole("list", { name: "Häufigste Ursachen" });
    // A cause that occurred once is a case, not a group.
    expect(within(gruppen).getAllByRole("listitem")).toHaveLength(1);
    await waitFor(() => expect(gruppen.textContent).toContain("Netz Nord"));
    expect(gruppen.textContent).toMatch(/71$/);
    fireEvent.click(within(gruppen).getByRole("link"));
    await waitFor(() =>
      expect(router.state.location.search).toEqual({ partner: "9900357000004", ursache: "Z29" }),
    );
    await waitFor(() =>
      expect(
        aufrufe.some(
          (c) => c.args.partner_mp_id === "9900357000004" && c.args.ursache_code === "Z29",
        ),
      ).toBe(true),
    );
    expect(await screen.findByText("Nur: Netz Nord · Z29")).toBeTruthy();
  });

  it("reaches every case page by page, within the filter", async () => {
    const aufrufe = stub({
      "processd/list_klaerfaelle": antwort,
      "marktd/partner_namen": namen,
    });
    await open("/klaerfaelle?ursache=Z29");
    const blaettern = await screen.findByRole("navigation", { name: "Liste durchblättern" });
    expect(blaettern.textContent).toContain("73 insgesamt");
    fireEvent.click(within(blaettern).getByRole("link"));
    expect(await screen.findByText(/UTILMD-k-51/)).toBeTruthy();
    expect(aufrufe.some((c) => c.args.nach === "key-2" && c.args.ursache_code === "Z29")).toBe(
      true,
    );
  });
});

describe("the sources of Heute", () => {
  it("says the next step of a Korrekturbedarf under its row", async () => {
    stub({
      "netzbilanzd/list_korrekturbedarf": () => ({
        korrekturbedarf: [
          {
            pruefmitteilung_id: "pm-1",
            bilanzierungsgebiet_id: "11YN-TEST-------",
            period_from: "2031-01-01",
            period_to: "2031-01-31",
            version: "2031-02-10T08:00:00Z",
          },
        ],
      }),
    });
    await open("/heute?quelle=korrekturbedarf");
    const zeile = await screen.findByRole("button", { name: /11YN-TEST/ });
    expect(zeile.getAttribute("aria-expanded")).toBe("false");
    fireEvent.click(zeile);
    expect(zeile.getAttribute("aria-expanded")).toBe("true");
    expect(screen.getByText(/braucht eine höhere Version/)).toBeTruthy();
  });

  it("keeps the plant lists that answered when one failed, and names the failed one", async () => {
    const plant = { tr_id: "TR-1", malo_id: "51238696012", foerderendedatum: "2031-12-31" };
    stub(
      {},
      {
        "/svc/einsd/api/v1/anlagen/ohne-mastr": () => Response.json({ plants: [plant], gesamt: 1 }),
        "/svc/einsd/api/v1/anlagen/foerderung-auslaufend": () =>
          new Response("upstream timed out", { status: 502 }),
        "/svc/einsd/api/v1/anlagen/unabgerechnet": () => Response.json({ plants: [], gesamt: 0 }),
      },
    );
    await open("/heute?quelle=anlagen");
    expect(await screen.findByRole("button", { name: /TR-1/ })).toBeTruthy();
    expect(await screen.findByText(/Förderende.*nicht/)).toBeTruthy();
  });

  it("shows an unreadable answer as unavailable, the raw text only under Details", async () => {
    const html = () => new Response("<html>gateway</html>", { status: 200 });
    stub({}, { "/svc/einsd/api/v1/anlagen/": html });
    await open("/heute?quelle=anlagen");
    const list = await screen.findByRole("list", { name: "Arbeitsvorrat" });
    await waitFor(() => expect(list.textContent).toMatch(/nicht erreichbar|nicht gelesen/));
    for (const n of screen.queryAllByText(/not valid JSON|Unexpected token/))
      expect(n.closest("details")?.open).toBe(false);
  });
});
