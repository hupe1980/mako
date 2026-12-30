import { readFileSync } from "node:fs";
import { resolve } from "node:path";
import { QueryClient, QueryClientProvider } from "@tanstack/react-query";
import { createMemoryHistory, RouterProvider } from "@tanstack/react-router";
import { act, cleanup, fireEvent, render, screen, waitFor, within } from "@testing-library/react";
import { afterEach, describe, expect, it, vi } from "vitest";
import { RolleProvider } from "../app/rollen";
import { createDeskRouter } from "../app/router";
import type { Probe } from "../data/probe";
import { vergessen, verweigern } from "../data/verweigert";
import { ladeSprache, setSprache } from "../i18n";
import { ambiguousSelection } from "../test-support/entscheidung";

// A Freigabe shows what approving would send: processd's rehearsal of the
// decision, rendered by makod's door with the AHB names; the approval names
// that body's hash. The assistant's proposal is taken in unchanged only where
// the gate passed it.

const PROBE: Probe = JSON.parse(
  readFileSync(resolve(import.meta.dirname, "../../fixtures/probe-44004-abgelehnt.json"), "utf8"),
);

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
}

afterEach(() => {
  cleanup();
  setSprache("de");
  document.body.innerHTML = "";
  vi.unstubAllGlobals();
  vergessen();
  localStorage.clear();
});

const freigabe = {
  id: "q-1",
  process_id: "p-1",
  pid: 44001,
  malo_id: "51238696012",
  marktrolle: "NB",
  grund: { code: "affiliate_held", params: { supplier: "9900077000006" } },
  art: "gehalten",
  antwort: { code: "E15", ebd: "E_0623", bedeutung: "Zustimmung" },
  codes_freigeben: null,
  codes_ablehnen: null,
  fakten_freigeben: [],
  fakten_ablehnen: [],
  bemerkung_freigeben: true,
  bemerkung_ablehnen: true,
  kann_freigeben: true,
  kann_ablehnen: false,
  status: "Pending",
  expires_at: "2031-01-02T09:00:00Z",
  created_at: "2031-01-01T09:02:00Z",
  decided_by: null,
  decided_at: null,
};

const proposal = (urteil: string) => ({
  run: "r-1",
  status: "succeeded",
  disclosure: "AI-generated.",
  saetze: [],
  vorschlag: {
    aktion: "freigeben",
    antwortcode: null,
    begruendung: "Kein Prüfschritt schlägt an.",
    belegt: true,
  },
  pruefvermerk: {
    urteil,
    stufen: [
      {
        stufe: "entscheidung",
        urteil,
        code: urteil === "bestanden" ? null : "code_outside_tree",
        regel: "E_0623",
        segment: null,
        text: null,
      },
    ],
    grund: null,
    body_sha256: "abc123",
    geprueft_um: "2031-01-01T09:03:00Z",
  },
  schritte: [],
  hilfreich: null,
});

function stub(
  posts: { url: string; body: unknown; type: string | null }[],
  wartend: unknown = null,
  opts: {
    probeAbgelehnt?: boolean;
    marketRefusal?: boolean;
    selection?: Probe["selection"];
    entscheidung?: Response;
    grund?: ReturnType<typeof grundAus>;
    trancheReview?: unknown;
    rehearsalRefusal?: { code: string; text: string };
  } = {},
) {
  vi.stubGlobal(
    "fetch",
    vi.fn(async (url: string, init?: RequestInit) => {
      if (url.includes("/api/v1/queue/")) {
        posts.push({
          url,
          body: JSON.parse(String(init?.body)),
          type: new Headers(init?.headers).get("content-type"),
        });
        return opts.entscheidung ?? new Response(null, { status: 200 });
      }
      if (url.startsWith("/svc/makod/api/v1/probe/"))
        return opts.probeAbgelehnt
          ? Response.json(
              { error: "Unprocessable Entity", code: "not_rehearsable", detail: "cannot rehearse" },
              { status: 422 },
            )
          : Response.json(
              opts.selection
                ? {
                    ...PROBE,
                    urteil: "abgelehnt",
                    grund: null,
                    nachrichten: [],
                    selection: opts.selection,
                  }
                : opts.marketRefusal
                  ? PROBE
                  : ({
                      ...PROBE,
                      urteil: "besteht",
                      stufe: null,
                      grund: null,
                      nachrichten: PROBE.nachrichten.map((n) => ({
                        ...n,
                        wire: n.wire.replace("STS+7++E03'", "STS+7++E01'"),
                        segmente: n.segmente.map((s) =>
                          s.tag !== "STS"
                            ? s
                            : {
                                ...s,
                                text: "STS+7++E01'",
                                elemente: ["7", "", "E01"],
                                befunde: [],
                              },
                        ),
                      })),
                    } satisfies Probe),
            );
      if (url.startsWith("/svc/agentd/api/v1/vorschlaege"))
        return Response.json({ freigabe: wartend ? { "q-1": wartend } : {} });
      if (url === "/svc/agentd/api/v1/agents/catalog") return Response.json({ faehigkeiten: [] });
      if (url.startsWith("/svc/agentd/")) return Response.json([]);
      if (!init?.body) return Response.json({});
      const m = JSON.parse(String(init.body));
      let result: unknown = {};
      if (m.method === "tools/call") {
        if (m.params.name === "list_pending_approvals")
          result = {
            structuredContent: {
              freigaben: [
                opts.grund
                  ? {
                      ...freigabe,
                      pid: 55077,
                      art: "eskaliert",
                      antwort: null,
                      grund: opts.grund,
                      tranche_review: opts.trancheReview,
                      kann_freigeben: !opts.trancheReview,
                      kann_ablehnen: true,
                    }
                  : freigabe,
              ],
              gesamt: 1,
            },
          };
        else if (m.params.name === "rehearse_decision")
          result = {
            structuredContent: {
              id: "q-1",
              freigeben: true,
              urteil: opts.rehearsalRefusal ? "abgelehnt" : "besteht",
              command: "geli.lieferbeginn.antworten",
              marktrolle: "NB",
              payload: { malo_id: "51238696012", antwortcode: "E15" },
              body_sha256: "abc123",
              grund: opts.rehearsalRefusal ?? null,
            },
          };
        else
          result = { structuredContent: { process_id: "p-1", workflow_name: "w", eintraege: [] } };
      }
      return new Response(JSON.stringify({ jsonrpc: "2.0", id: m.id, result }), {
        headers: { "content-type": "application/json", "mcp-session-id": "s" },
      });
    }),
  );
}

/** A `grund` as processd writes it, from its code and finding. */
function grundAus(raw: string) {
  const [code, finding] = raw.split(": ");
  return { code, params: {}, finding };
}

describe("a Freigabe's rendering", () => {
  it.each([
    [
      "application_receipt_order_unresolved: Check the original receipt times.",
      "Prüf die Eingangszeiten beider Anmeldungen. Die Reihenfolge ist offen.",
    ],
    [
      "tranche_allocation_missing: Assign the new Tranche ID to this application before confirming.",
      "Ordne dieser Anmeldung die neue Tranchen-ID zu, bevor du sie bestätigst.",
    ],
    [
      "tranche_assignment_unresolved: Resolve the existing Tranche.",
      "Prüf, welcher Marktlokation die Tranche zum Zuordnungsbeginn gehört und wie groß ihr Anteil ist.",
    ],
    [
      "supplier_end_unresolved: The reported end cannot be confirmed.",
      "Prüf das Lieferende des bisherigen Lieferanten und seine Antwort, bevor du die Anmeldung bestätigst.",
    ],
    [
      "tranche_percentage_unresolved: Resolve the Tranchengröße of the Anmeldung.",
      "Klär die Tranchengröße, bevor du die bisherigen Lieferanten anfragst.",
    ],
    [
      "tranche_notice_roster: Review all incumbent suppliers and their shares together.",
      "Prüf die Anteile aller bisherigen Lieferanten. Für diese gemeinsame Information ist die Übermittlung der Anteile im Format ungeklärt.",
    ],
    [
      "tranche_competing_registration: Another Anmeldung is pending on this MaLo.",
      "Prüf die weitere offene Anmeldung auf dieser Marktlokation, bevor du über die neue Tranche entscheidest.",
    ],
  ])("localizes the supplier finding and discloses its evidence: %s", async (raw, sentence) => {
    stub([], null, { grund: grundAus(raw) });
    await open("/freigaben");
    expect(await screen.findByRole("heading", { name: sentence })).toBeTruthy();
    const details = screen.getByText(raw).closest("details");
    if (!details) throw new Error("The service reason needs a disclosure");
    expect(details.open).toBe(false);
    fireEvent.click(within(details).getByText("Details"));
    expect(details.open).toBe(true);
  });

  it("shows each dated share held by one incumbent on the originating Anmeldung", async () => {
    stub([], null, {
      grund: grundAus("tranche_notice_roster: Joint Information needs the confirmed shares."),
      trancheReview: {
        application_reference: "VG-987",
        effective_date: "2031-02-01",
        assignments: [
          { supplier_id: "9900000000001", tranche_id: "10001234558", percentage: "37.25" },
          { supplier_id: "9900000000001", tranche_id: "51238696012", percentage: "12.5" },
        ],
      },
    });
    await open("/freigaben");
    const review = await screen.findByRole("region", { name: "Zuordnungen zum Lieferbeginn" });
    expect(within(review).getByText("VG-987")).toBeTruthy();
    expect((screen.getByRole("radio", { name: "Freigeben" }) as HTMLInputElement).disabled).toBe(
      true,
    );
    expect((screen.getByRole("radio", { name: "Ablehnen" }) as HTMLInputElement).disabled).toBe(
      false,
    );
    expect(within(review).getByText("01.02.2031")).toBeTruthy();
    expect(within(review).getAllByText("9900000000001")).toHaveLength(2);
    expect(within(review).getByText("37,25 %")).toBeTruthy();
    expect(within(review).getByText("12,5 %")).toBeTruthy();
    act(() => {
      verweigern({ dienst: "processd", aktion: "entscheiden" }, "decide-queue denied");
    });
    expect(screen.queryByRole("radio", { name: "Freigeben" })).toBeNull();
    expect(screen.getByText("decide-queue denied").closest("details")?.open).toBe(false);
    const readOnly = screen.getByRole("region", { name: "Zuordnungen zum Lieferbeginn" });
    expect(within(readOnly).getByText("VG-987")).toBeTruthy();
    expect(within(readOnly).getAllByText("9900000000001")).toHaveLength(2);
  });

  it("keeps an ambiguous supplier assignment and its evidence visible across a language change", async () => {
    const raw = "supplier_assignment_ambiguous: More than one incumbent on the assignment date.";
    stub([], null, { grund: grundAus(raw) });
    await open("/freigaben");
    expect(await screen.findByRole("heading", { name: /Klär, welcher Lieferant/ })).toBeTruthy();
    await ladeSprache("en");
    act(() => setSprache("en"));
    expect(
      await screen.findByRole("heading", { name: /Identify the incumbent supplier/ }),
    ).toBeTruthy();
    expect(screen.getByText(raw).closest("details")).toBeTruthy();
  });

  it("shows the localized preview refusal and keeps the decision unsent", async () => {
    const posts: { url: string; body: unknown; type: string | null }[] = [];
    const raw = "The joint 55036 requires each incumbent’s own share.";
    stub(posts, null, { rehearsalRefusal: { code: "tranche_information_unresolved", text: raw } });
    await open("/freigaben");
    fireEvent.click(await screen.findByRole("radio", { name: "Freigeben" }));
    const preview = await screen.findByRole("region", { name: "Was gesendet wird" });
    expect(within(preview).getByText(/Übermittlung der Tranchenanteile/)).toBeTruthy();
    expect(within(preview).getByText(raw).closest("details")?.open).toBe(false);
    const submit = screen.getByRole("button", { name: "Freigeben" }) as HTMLButtonElement;
    expect(submit.disabled).toBe(true);
    fireEvent.click(submit);
    expect(posts).toHaveLength(0);
  });

  it("shows the message approving would send, and approves that body by its hash", async () => {
    const posts: { url: string; body: unknown; type: string | null }[] = [];
    stub(posts);
    await open("/freigaben");
    fireEvent.click(await screen.findByRole("radio", { name: "Freigeben" }));
    // processd rehearsed the decision; makod rendered it with its AHB names.
    const vorschau = await screen.findByRole("region", { name: "Was gesendet wird" });
    expect(within(vorschau).getByText(/nimmt diese Entscheidung so an/)).toBeTruthy();
    expect(
      await within(vorschau).findByRole("article", { name: /UTILMD/ }, { timeout: 4000 }),
    ).toBeTruthy();
    fireEvent.click(screen.getByRole("button", { name: "Freigeben" }));
    act(() => {
      window.dispatchEvent(new Event("pagehide"));
    });
    await waitFor(() => expect(posts).toHaveLength(1));
    expect(posts[0]?.type).toBe("application/json");
    expect(posts[0]?.body).toMatchObject({ body_sha256: "abc123" });
  });

  it("offers no take-in for a proposal the gate did not pass, and says why", async () => {
    stub([], proposal("nicht_geprueft"));
    await open("/freigaben");
    await screen.findByText(/Kein Prüfschritt schlägt an/);
    expect(screen.queryByRole("button", { name: "In die Entscheidung übernehmen" })).toBeNull();
    expect(screen.getByText(/Nicht geprüft/)).toBeTruthy();
  });

  it("takes in a proposal the gate passed for the body shown", async () => {
    stub([], proposal("bestanden"));
    await open("/freigaben");
    fireEvent.click(await screen.findByRole("button", { name: "In die Entscheidung übernehmen" }));
    const radio = (await screen.findByRole("radio", { name: "Freigeben" })) as HTMLInputElement;
    await waitFor(() => expect(radio.checked).toBe(true));
  });

  it("shows the two addressed orders without approving either", async () => {
    stub([], null, {
      selection: {
        code: "order_reference_mismatch",
        open_references: [],
        open_orders: [17121, 17130].map((orders_pid) => ({
          orders_pid,
          document: "0004711",
          sender_mp_id: "9900357000004",
          receiver_mp_id: "9900555000005",
        })),
      },
    });
    await open("/freigaben");
    fireEvent.click(await screen.findByRole("radio", { name: "Freigeben" }));
    const list = await screen.findByRole("list", { name: "Offene Marktreferenzen" });
    for (const pid of ["17121", "17130"]) expect(within(list).getByText(pid)).toBeTruthy();
    for (const value of ["0004711", "9900357000004", "9900555000005"])
      expect(within(list).getAllByText(value)).toHaveLength(2);
    expect(screen.getByRole<HTMLButtonElement>("button", { name: "Freigeben" }).disabled).toBe(
      true,
    );
    expect(screen.queryByText("order_reference_mismatch")).toBeNull();
  });

  it("shows both original requests and blocks a location-only approval", async () => {
    stub([], null, {
      selection: ambiguousSelection,
    });
    await open("/freigaben");
    fireEvent.click(await screen.findByRole("radio", { name: "Freigeben" }));
    const list = await screen.findByRole("list", { name: "Offene Marktreferenzen" });
    expect(within(list).getAllByRole("listitem")).toHaveLength(2);
    for (const id of ["INQUIRY-1", "INQUIRY-2"]) expect(within(list).getByText(id)).toBeTruthy();
    expect((screen.getByRole("button", { name: "Freigeben" }) as HTMLButtonElement).disabled).toBe(
      true,
    );
    expect(screen.queryByText("market_reference_ambiguous")).toBeNull();
  });

  it("keeps a proposal under review when the market profile rejects its message", async () => {
    stub([], proposal("bestanden"), { marketRefusal: true });
    await open("/freigaben");
    await screen.findByText(/nicht vorab darstellen/);
    expect(screen.queryByRole("button", { name: "In die Entscheidung übernehmen" })).toBeNull();
  });

  it("an_unrenderable_entry_offers_no_approve_unchanged", async () => {
    stub([], proposal("bestanden"), { probeAbgelehnt: true });
    await open("/freigaben");
    await screen.findByText(/Kein Prüfschritt schlägt an/);
    // The gate passed it, but makod cannot render what approving sends: the
    // proposal is not taken in unchanged.
    expect(await screen.findByText(/nicht vorab darstellen/)).toBeTruthy();
    expect(screen.queryByRole("button", { name: "In die Entscheidung übernehmen" })).toBeNull();
  });

  it("renders processd's refusal of an unchecked decision in the catalogue's words", async () => {
    stub([], null, {
      entscheidung: Response.json(
        {
          error: "Unprocessable Entity",
          code: "pruefung_abgelehnt",
          detail: "the decision failed its check",
          regeln: ["E_0623"],
          stufe: "entscheidung",
          grund: "code_outside_tree",
        },
        { status: 422 },
      ),
    });
    await open("/freigaben");
    fireEvent.click(await screen.findByRole("radio", { name: "Freigeben" }));
    await screen.findByRole("region", { name: "Was gesendet wird" });
    const submit = screen.getByRole("button", { name: "Freigeben" }) as HTMLButtonElement;
    await waitFor(() => expect(submit.disabled).toBe(false));
    fireEvent.click(submit);
    act(() => {
      window.dispatchEvent(new Event("pagehide"));
    });
    expect(await screen.findByText(/Die Prüfung hat diese Entscheidung abgelehnt/)).toBeTruthy();
    expect(screen.getByText(/E_0623/)).toBeTruthy();
  });
});
