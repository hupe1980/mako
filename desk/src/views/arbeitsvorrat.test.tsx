import { QueryClient, QueryClientProvider } from "@tanstack/react-query";
import { createMemoryHistory, RouterProvider } from "@tanstack/react-router";
import { act, cleanup, fireEvent, render, screen, waitFor, within } from "@testing-library/react";
import { afterEach, describe, expect, it, vi } from "vitest";
import billingWatch from "../../fixtures/billing-watch.json";
import { RolleProvider } from "../app/rollen";
import { createDeskRouter } from "../app/router";

// Heute's Arbeitsvorrat: one row per source the Rolle reads, its count and its
// oldest item, a zero kept visible — and a source that did not answer said
// so, never shown as 0.

async function open(
  path: string,
  client = new QueryClient({ defaultOptions: { queries: { retry: false } } }),
) {
  const router = createDeskRouter(createMemoryHistory({ initialEntries: [path] }));
  await router.load();
  render(
    <QueryClientProvider client={client}>
      <RolleProvider>
        <RouterProvider router={router} />
      </RolleProvider>
    </QueryClientProvider>,
  );
  return router;
}

afterEach(() => {
  cleanup();
  document.body.innerHTML = "";
  vi.unstubAllGlobals();
});

const freigabe = (id: string, created_at: string) => ({
  id,
  process_id: `p-${id}`,
  pid: 55001,
  malo_id: "51238696012",
  marktrolle: "NB",
  grund: { code: "quote_requested", params: { location: id } },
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
  created_at,
  decided_by: null,
  decided_at: null,
});

/** The services' answers; `page` cuts the Freigaben at two of 312. */
function stub(page = false) {
  vi.stubGlobal(
    "fetch",
    vi.fn(async (url: string, init?: RequestInit) => {
      if (url.startsWith("/svc/agentd/")) return Response.json([]);
      if (!init?.body) return Response.json({});
      const m = JSON.parse(String(init.body));
      // invoicd does not answer at all.
      if (url.startsWith("/svc/invoicd/")) return new Response("down", { status: 502 });
      let result: unknown = {};
      if (m.method === "tools/call") {
        const tool = `${url.split("/")[2]}/${m.params.name}`;
        if (tool === "processd/list_pending_approvals")
          result = {
            structuredContent: {
              // processd answers by Marktrolle: these wait on the NB alone.
              freigaben:
                m.params.arguments?.marktrolle === "NB"
                  ? [freigabe("b", "2026-10-01T08:00:00Z"), freigabe("a", "2026-09-22T08:00:00Z")]
                  : [],
              ...(page ? { gesamt: 312, weiter: "2031-01-02T09:00:00Z|a" } : { gesamt: 2 }),
            },
          };
        else if (tool === "processd/list_klaerfaelle")
          result = {
            structuredContent: {
              gesamt: 1,
              gruppen: [],
              klaerfaelle: [
                {
                  id: "k-1",
                  message_ref: "UTILMD-2031-0007",
                  market_reference: {
                    document: "UTILMD-2031-0007",
                    transaction: "IDE-0007",
                    sender: { role: "LF", id: "9900077000006" },
                    receiver: { role: "NB", id: "9900357000004" },
                    direction: "outbound",
                    pruefidentifikator: "55001",
                  },
                  process_id: "p-7",
                  pid: 55001,
                  origins: ["aperak"],
                  ursache_code: "Z29",
                  ursache_liste: "APERAK",
                  bedeutung: "Prüfidentifikator unbekannt",
                  aktion: "retry_with_correction",
                  hinweis: "resend with a corrected PID",
                  befehl: null,
                  due_at: "2031-01-03T10:00:00Z",
                  due_source: "APERAK AHB 1.1 Kap. 2.4.1",
                  overdue: false,
                  occurrences: 2,
                  opened_at: "2031-01-01T08:00:00Z",
                },
              ],
            },
          };
        else if (tool === "netzbilanzd/list_korrekturbedarf")
          result = { structuredContent: { korrekturbedarf: [] } };
      }
      return new Response(JSON.stringify({ jsonrpc: "2.0", id: m.id, result }), {
        headers: { "content-type": "application/json", "mcp-session-id": "s" },
      });
    }),
  );
}

const row = (list: HTMLElement, name: RegExp) =>
  within(list)
    .getAllByRole("listitem")
    .find((li) => name.test(li.textContent ?? "")) as HTMLElement;

describe("the Arbeitsvorrat on Heute", () => {
  it("shows each source's count and oldest item, a zero kept, a silent source unavailable", async () => {
    stub();
    await open("/heute");
    const list = await screen.findByRole("list", { name: "Arbeitsvorrat" });
    await waitFor(() => expect(row(list, /^Freigaben/)?.textContent).toContain("2"));
    expect(row(list, /^Freigaben/).textContent).toContain("älteste vom 22.09.2026");
    // Nothing to correct is a row too, with its 0; Klärfälle stand in for
    // lapsed Fristen and dead letters, which have no row of their own.
    await waitFor(() => expect(row(list, /^Korrekturbedarf/)?.textContent).toMatch(/0$/));
    await waitFor(() => expect(row(list, /^Klärfälle/)?.textContent).toMatch(/1$/));
    expect(row(list, /^Überfällige Prozesse/)).toBeUndefined();
    // A Klärfall reads as its cause in the list's words and what to do about it.
    const fall = (await screen.findByText(/Prüfidentifikator unbekannt/)).closest("li");
    expect(fall?.textContent).toContain("Korrigieren und neu senden");
    expect(fall?.textContent).toContain("UTILMD-2031-0007");
    expect(fall?.textContent).toContain("IDE-0007");
    // invoicd did not answer: unavailable, never 0.
    await waitFor(() =>
      expect(row(list, /^Gehaltene Rechnungen/)?.textContent).toMatch(/nicht erreichbar/),
    );
    expect(row(list, /^Gehaltene Rechnungen/).textContent).not.toMatch(/0$/);
  });

  it("counts every Freigabe, not the page, and names no oldest it cannot know", async () => {
    stub(true);
    await open("/heute");
    const list = await screen.findByRole("list", { name: "Arbeitsvorrat" });
    await waitFor(() => expect(row(list, /^Freigaben/)?.textContent).toMatch(/312$/));
    expect(row(list, /^Freigaben/).textContent).not.toContain("älteste vom");
  });

  it("opens a source's own list from its row", async () => {
    stub();
    const router = await open("/heute");
    const list = await screen.findByRole("list", { name: "Arbeitsvorrat" });
    await waitFor(() => expect(row(list, /^Freigaben/)?.textContent).toContain("2"));
    fireEvent.click(within(row(list, /^Freigaben/)).getByRole("link"));
    await waitFor(() => expect(router.state.location.pathname).toBe("/freigaben"));
  });

  it.each([
    [null, "Noch kein Lauf erfasst", false],
    [
      { ...billingWatch.discovery, status: "running", candidate_count: null },
      "Die Ermittlung läuft",
      false,
    ],
    [
      {
        ...billingWatch.discovery,
        status: "failed",
        candidate_count: null,
        error_code: "candidate_source_unavailable",
      },
      "konnte den Bestand nicht liefern",
      false,
    ],
    [
      {
        ...billingWatch.discovery,
        status: "failed",
        candidate_count: null,
        error_code: "sweep_interrupted",
        next_attempt_at: null,
      },
      "wurde unterbrochen",
      false,
    ],
    [
      {
        ...billingWatch.discovery,
        status: "failed",
        candidate_count: null,
        error_code: "evidence_write_failed",
      },
      "nicht vollständig speichern",
      false,
    ],
    [
      { ...billingWatch.discovery, candidate_count: 0 },
      "Keine abzurechnenden Vertragskomponenten",
      true,
    ],
    [billingWatch.discovery, "Ermittelte Vertragskomponenten: 2", true],
  ] as const)(
    "states the service's discovery outcome, with a zero only after completion",
    async (discovery, title, counted) => {
      localStorage.setItem("mako-desk.rolle", "lieferant");
      const periods = discovery?.candidate_count === 2 ? billingWatch.periods : [];
      vi.stubGlobal(
        "fetch",
        vi.fn(async (url: string, init?: RequestInit) => {
          if (url.startsWith("/svc/agentd/")) return Response.json([]);
          if (!init?.body) return Response.json({});
          const m = JSON.parse(String(init.body));
          const structuredContent =
            m.method === "tools/call" && m.params.name === "list_unbilled_periods"
              ? { discovery, periods, count: periods.length, saturated: false }
              : {};
          return Response.json(
            { jsonrpc: "2.0", id: m.id, result: { structuredContent } },
            { headers: { "mcp-session-id": "s" } },
          );
        }),
      );
      await open("/heute?quelle=abrechnungen");
      const list = await screen.findByRole("list", { name: "Arbeitsvorrat" });
      const billing = row(list, /^Offene Abrechnungen/);
      await waitFor(() => expect(within(billing).getByRole("status").textContent).toContain(title));
      expect(!!within(billing).queryByText(String(periods.length))).toBe(counted);
      if (periods.length) {
        for (const p of periods)
          expect(await screen.findByText(new RegExp(`Lieferant ${p.lf_mp_id}`))).toBeTruthy();
      } else if (!counted) {
        expect(screen.queryByText(/^Alles erledigt/)).toBeNull();
      }
      if (discovery) {
        fireEvent.click(within(billing).getByText("Laufdetails"));
        expect(
          within(billing).getByText(
            discovery.next_attempt_at
              ? /Nächster geplanter Versuch: 04.11.2026, 05:00/
              : "Kein automatischer Versuch geplant.",
          ),
        ).toBeTruthy();
      }
      localStorage.removeItem("mako-desk.rolle");
    },
  );

  it("lists the Lieferant's unbilled periods by the date the service names, with its days left", async () => {
    localStorage.setItem("mako-desk.rolle", "lieferant");
    vi.stubGlobal(
      "fetch",
      vi.fn(async (url: string, init?: RequestInit) => {
        if (url.startsWith("/svc/agentd/")) return Response.json([]);
        if (!init?.body) return Response.json({});
        const m = JSON.parse(String(init.body));
        let result: unknown = {};
        if (m.method === "tools/call" && m.params.name === "list_unbilled_periods")
          result = {
            structuredContent: {
              periods: [
                {
                  malo_id: "51238696012",
                  lf_mp_id: "9900357000004",
                  period_from: "2030-01-01",
                  period_to: "2030-12-31",
                  final_invoice: true,
                  reason_code: "NO_METER_DATA",
                  message: "no meter reading for the period",
                  due_on: "2031-01-21",
                  days_left: -2,
                  attempts: 3,
                  settled_by: null,
                },
              ],
              count: 1,
              saturated: false,
            },
          };
        return new Response(JSON.stringify({ jsonrpc: "2.0", id: m.id, result }), {
          headers: { "content-type": "application/json", "mcp-session-id": "s" },
        });
      }),
    );
    await open("/heute");
    const list = await screen.findByRole("list", { name: "Arbeitsvorrat" });
    await waitFor(() => expect(row(list, /^Offene Abrechnungen/)?.textContent).toMatch(/1$/));
    // The row's reason is the catalogue's sentence for the service's code; the
    // age is the service's days_left, said as such.
    const item = (await screen.findByText(/Für den Zeitraum fehlen Messwerte/)).closest("li");
    expect(item?.textContent).toContain("Schlussrechnung");
    expect(item?.textContent).toContain("fällig am 21.01.2031");
    expect(item?.textContent).toContain("seit 2 Tagen überfällig");
    localStorage.removeItem("mako-desk.rolle");
  });
});

it("keeps the focused approval through a queue refresh and clears its actions on removal", async () => {
  const client = new QueryClient({ defaultOptions: { queries: { retry: false } } });
  stub();
  await open("/heute", client);
  const selected = await screen.findByRole("button", { name: /Angebot für b\./ });
  act(() => selected.focus());
  const key = ["netz", "processd", "list_pending_approvals", null, null];
  const change = (ids: string[]) =>
    act(() => {
      client.setQueryData(key, {
        freigaben: ids.map((id) => freigabe(id, "2031-01-01T09:00:00Z")),
        gesamt: ids.length,
      });
    });
  change(["b"]);
  await waitFor(() => expect(screen.queryByRole("button", { name: /Angebot für a\./ })).toBeNull());
  expect(selected.tabIndex).toBe(0);
  expect(selected.closest("[data-aktiv]")?.getAttribute("data-aktiv")).toBe("true");
  change(["c"]);
  await screen.findByRole("button", { name: /Angebot für c\./ });
  expect(screen.queryByRole("heading", { name: /Fragen zu/ })).toBeNull();
  expect(screen.getByRole("button", { name: /Angebot für c\./ }).tabIndex).toBe(0);
});

describe("a Rolle switch (SR-046)", () => {
  it("leaves no row of the Rolle left on screen", async () => {
    stub();
    await open("/heute");
    // A Netz Freigabe is on screen.
    expect((await screen.findAllByText("Erstell ein Angebot für a.")).length).toBeGreaterThan(0);
    act(() => {
      window.dispatchEvent(new KeyboardEvent("keydown", { key: "2", ctrlKey: true }));
    });
    await waitFor(() => expect(document.documentElement.dataset.rolle).toBe("lieferant"));
    // None of the Netz Rolle's data stays in the DOM after the switch.
    await waitFor(() =>
      expect(screen.queryAllByText("Erstell ein Angebot für a.")).toHaveLength(0),
    );
    expect(document.body.textContent).not.toContain("Angebot für b");
  });
});
