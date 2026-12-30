import { QueryClient, QueryClientProvider } from "@tanstack/react-query";
import { createMemoryHistory, RouterProvider } from "@tanstack/react-router";
import { act, cleanup, fireEvent, render, screen, waitFor, within } from "@testing-library/react";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import ergebnisse from "../../fixtures/feld-ergebnisse.json" with { type: "json" };
import { RolleProvider } from "../app/rollen";
import { createDeskRouter } from "../app/router";
import type { ProcessdFeldauftrag } from "../data/api/schema";
import { vergessen } from "../data/verweigert";
import { heuteBerlin } from "../format/date";
import { katalogErsetzen, setSprache } from "../i18n";
import {
  ABGEWIESEN,
  FAELLIG,
  FELDAUFTRAEGE,
  feldSeite,
  NACH_STORNO,
  UNGEPLANT,
  VOM_MARKT,
} from "../test-support/feldauftraege";

// The visits a Rolle owes: processd orders them and says what each waits for;
// the Desk sends a plan, a result or a withdrawal after the hold. The result
// bodies are the ones processd's own test holds against the published schema.

const PFAD = "/svc/processd/api/v1/feldauftraege";

function stub(
  auftraege: ProcessdFeldauftrag[] = FELDAUFTRAEGE,
  antwort: () => Response = () => Response.json({}),
) {
  const gesendet: { was: string; body: unknown }[] = [];
  const gelesen: string[] = [];
  vi.stubGlobal(
    "fetch",
    vi.fn(async (url: string, init?: RequestInit) => {
      const u = new URL(url, "http://desk");
      if (u.pathname.startsWith(PFAD)) {
        if (init?.method) {
          const rest = u.pathname.slice(PFAD.length + 1);
          gesendet.push({ was: `${init.method} ${rest}`, body: JSON.parse(String(init.body)) });
          return antwort();
        }
        gelesen.push(`${u.pathname}${u.search}`);
        const id = u.pathname.slice(PFAD.length + 1);
        if (!id) return Response.json(feldSeite(u.searchParams));
        const o = auftraege.find((a) => a.id === id);
        return o ? Response.json(o) : Response.json({ detail: "Not Found" }, { status: 404 });
      }
      if (url.startsWith("/svc/agentd/")) return Response.json([]);
      if (!init?.body) return Response.json({});
      const m = JSON.parse(String(init.body));
      return new Response(JSON.stringify({ jsonrpc: "2.0", id: m.id, result: {} }), {
        headers: { "content-type": "application/json", "mcp-session-id": "s" },
      });
    }),
  );
  return { gesendet, gelesen };
}

async function open(path: string, rolle = "messstelle") {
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
const wahl = (name: string) => screen.findByRole("radio", { name });
const tippe = (label: string, value: string, nr = 0) => {
  const feld = screen.getAllByLabelText(label)[nr];
  if (!feld) throw new Error(`no field ${label} ${nr}`);
  fireEvent.change(feld, { target: { value } });
};

beforeEach(() => {
  vi.useFakeTimers({ toFake: ["Date"], now: new Date("2026-11-02T12:00:00Z") });
});

afterEach(() => {
  cleanup();
  vi.useRealTimers();
  vi.unstubAllGlobals();
  vergessen();
  localStorage.clear();
  katalogErsetzen(null);
  setSprache("de");
});

describe("the orders", () => {
  it("keeps processd's order, reads one Marktrolle's page, and filters at processd", async () => {
    const { gelesen } = stub();
    const router = await open("/feldauftraege");
    const grid = await screen.findByRole("grid", { name: "Feldaufträge" });
    const rows = within(grid).getAllByRole("row");
    expect(rows.map((r) => r.getAttribute("data-key"))).toEqual(FELDAUFTRAEGE.map((o) => o.id));
    expect(gelesen).toEqual([`${PFAD}?rolle=MSB&limit=100`]);

    fireEvent.click(await wahl("Melden"));
    await waitFor(() => expect(router.state.location.search).toEqual({ schritt: "melden" }));
    await waitFor(() => expect(within(grid).getAllByRole("row").length).toBe(1));
    expect(gelesen.at(-1)).toBe(`${PFAD}?rolle=MSB&schritt=melden&limit=100`);
  });

  it("asks nothing in a Rolle without field work, and shows no other Rolle's order", async () => {
    const { gelesen } = stub();
    await open("/feldauftraege?id=f-1", "lieferant");
    expect(await screen.findByText(/haben der Netzbetreiber und der Messstellen/)).toBeTruthy();
    expect(gelesen).toEqual([]);
    cleanup();
    await open("/feldauftraege?id=f-1", "netz");
    expect(await screen.findByText("Dieser Auftrag ist nicht bekannt.")).toBeTruthy();
  });

  it("says when and where, and the last working day before the weekend", async () => {
    stub();
    await open("/feldauftraege?id=f-1");
    expect(await screen.findByRole("heading", { name: "Termin planen", level: 2 })).toBeTruthy();
    expect(screen.getByText("Vereinbart ist ein Tag vom 02.11.2026 bis 08.11.2026")).toBeTruthy();
    expect(screen.getByText("Der letzte Arbeitstag darin ist der 06.11.2026.")).toBeTruthy();
    expect(screen.getByText(/bei Mustermann klingeln/)).toBeTruthy();
  });

  it("shows a refused report and a result after the withdrawal", async () => {
    stub();
    await open("/feldauftraege?id=f-4");
    expect(
      await screen.findByText("Die Meldung an den Auftraggeber wurde abgewiesen"),
    ).toBeTruthy();
    expect(screen.getByText("Wandler eingebaut")).toBeTruthy();
    expect(screen.queryByRole("radio", { name: "Ergebnis melden" })).toBeNull();
    cleanup();
    await open("/feldauftraege?id=f-5");
    expect(await screen.findByText("Nach der Stornierung war jemand vor Ort")).toBeTruthy();
    expect(screen.getByText("1-0:1.8.0 · 12.345,6 kWh")).toBeTruthy();
  });
});

describe("the plan", () => {
  it("sends the Berlin appointment with its offset, and nothing half filled", async () => {
    const { gesendet } = stub();
    await open("/feldauftraege?id=f-1");
    await screen.findByLabelText("Tag");
    tippe("Tag", "2026-11-05");
    expect(knopf("Speichern").disabled).toBe(true);
    tippe("Von", "10:00");
    tippe("Bis", "09:00");
    expect(screen.getByText("Das Ende liegt nicht nach dem Beginn.")).toBeTruthy();
    expect(knopf("Speichern").disabled).toBe(true);
    tippe("Bis", "12:00");
    tippe("Auftragsnummer des Dienstleisters (freiwillig)", "MT-9");
    fireEvent.click(knopf("Speichern"));
    expect(gesendet).toEqual([]);
    await flush();
    await waitFor(() =>
      expect(gesendet).toEqual([
        {
          was: "PUT f-1/planung",
          body: {
            external_ref: "MT-9",
            termin: { von: "2026-11-05T10:00:00+01:00", bis: "2026-11-05T12:00:00+01:00" },
          },
        },
      ]),
    );
    expect(await screen.findByText("Die Planung ist gespeichert.")).toBeTruthy();
  });

  it("shows the sentence of a refusal", async () => {
    stub(FELDAUFTRAEGE, () =>
      Response.json({ code: "ausserhalb_fenster", detail: "outside" }, { status: 422 }),
    );
    await open("/feldauftraege?id=f-2");
    fireEvent.click(await wahl("Termin planen"));
    fireEvent.click(knopf("Speichern"));
    await flush();
    expect(await screen.findByText(/außerhalb des vereinbarten Zeitraums/)).toBeTruthy();
  });
});

describe("the result", () => {
  /** An order of `art` whose visit was today, opened on its result. */
  async function erledigt(art: ProcessdFeldauftrag["art"], o = FAELLIG) {
    const s = stub([{ ...o, id: "f-9", art }]);
    await open("/feldauftraege?id=f-9");
    fireEvent.click(await wahl("Erledigt"));
    return s;
  }
  async function melden(s: ReturnType<typeof stub>, bericht: string, body: unknown) {
    tippe("Nummer des Besuchsberichts", bericht);
    expect(knopf("Melden").disabled).toBe(false);
    fireEvent.click(knopf("Melden"));
    await flush();
    await waitFor(() => expect(s.gesendet).toEqual([{ was: "POST f-9/ergebnis", body }]));
    expect(await screen.findByText("Das Ergebnis ist gemeldet.")).toBeTruthy();
  }

  it("of a Zählerwechsel holds both meters and their readings", async () => {
    const s = await erledigt("zaehlerwechsel");
    // The meter that hangs there is known from the order.
    tippe("Zählerstand", "12.345,6");
    tippe("Gerätenummer", "1EMH0014782937", 1);
    expect(knopf("Melden").disabled).toBe(true);
    tippe("Zählerstand", "0", 1);
    await melden(s, "MT-2", ergebnisse.zaehlerwechsel);
  });

  it("of a Zählereinbau takes a second register", async () => {
    const s = await erledigt("zaehlereinbau");
    tippe("Gerätenummer", "1EMH0014782937");
    tippe("Zählerstand", "0");
    fireEvent.click(knopf("Weiteres Zählwerk"));
    tippe("Zählwerk (OBIS)", "2.8.0", 1);
    tippe("Zählerstand", "0,5", 1);
    expect(screen.getByText("Schreib die Kennziffer so: 1-0:1.8.0")).toBeTruthy();
    expect(knopf("Melden").disabled).toBe(true);
    tippe("Zählwerk (OBIS)", "1-0:2.8.0", 1);
    await melden(s, "MT-1", ergebnisse.zaehlereinbau);
  });

  it("of an iMSys says whether the gateway answered, a no included", async () => {
    const s = await erledigt("imsys_einbau");
    tippe("Gerätenummer", "1EMH0014782937");
    tippe("Zählerstand", "0");
    tippe("Nummer des Smart-Meter-Gateways", "EPPC0212345678");
    fireEvent.click(screen.getByRole("checkbox", { name: "Ein alter Zähler wurde ausgebaut" }));
    expect(knopf("Melden").disabled).toBe(true);
    fireEvent.click(screen.getByRole("radio", { name: "Nein" }));
    await melden(s, "MT-3", ergebnisse.imsys_einbau);
  });

  it("of an Inbetriebsetzung is a day", async () => {
    const s = await erledigt("inbetriebsetzung");
    tippe("In Betrieb seit", "2026-11-01");
    await melden(s, "MT-4", ergebnisse.inbetriebsetzung);
  });

  it("of a change of the metering equipment says what was changed", async () => {
    const s = await erledigt("technikaenderung");
    tippe("Was wurde geändert?", "Wandler eingebaut");
    tippe("Neue Gerätenummern, je Zeile eine (freiwillig)", "WDL-1\n\n WDL-2 ");
    await melden(s, "MT-5", ergebnisse.technikaenderung);
  });

  it("of a market order is no visit before the agreed period, and a late one counts", async () => {
    await erledigt("technikaenderung", { ...VOM_MARKT, termin: null });
    const besuch = screen.getByLabelText<HTMLInputElement>("Tag des Besuchs");
    expect(besuch.min).toBe("2026-11-04");
    expect(besuch.max).toBe(heuteBerlin());
  });

  it("of a visit in vain names the ground, and another ground in words", async () => {
    const s = await erledigt("technikaenderung", { ...VOM_MARKT, termin: null });
    fireEvent.click(await wahl("Nicht erledigt"));
    expect(screen.getByText(/Der Auftraggeber erfährt/)).toBeTruthy();
    fireEvent.click(screen.getByRole("radio", { name: "Anderer Grund" }));
    expect(knopf("Melden").disabled).toBe(true);
    tippe("Was war der Grund?", "Der Keller steht unter Wasser");
    await melden(s, "MT-6", ergebnisse.gescheitert);
  });
});

describe("the withdrawal", () => {
  it("needs a reason, and a market order has none", async () => {
    const { gesendet } = stub();
    await open("/feldauftraege?id=f-2");
    await wahl("Ergebnis melden");
    expect(screen.queryByRole("radio", { name: "Stornieren" })).toBeNull();
    cleanup();
    await open("/feldauftraege?id=f-1");
    fireEvent.click(await wahl("Stornieren"));
    expect(knopf("Auftrag stornieren").disabled).toBe(true);
    tippe("Warum?", "Der Kunde zieht aus.");
    fireEvent.click(knopf("Auftrag stornieren"));
    await flush();
    await waitFor(() =>
      expect(gesendet).toEqual([
        { was: "PUT f-1/stornierung", body: { grund: "Der Kunde zieht aus." } },
      ]),
    );
  });

  it("is offered no more once processd refused it", async () => {
    stub(FELDAUFTRAEGE, () => Response.json({ detail: "forbidden" }, { status: 403 }));
    await open("/feldauftraege?id=f-1");
    fireEvent.click(await wahl("Stornieren"));
    tippe("Warum?", "x");
    fireEvent.click(knopf("Auftrag stornieren"));
    await flush();
    expect(await screen.findByText("Dein Konto darf Feldaufträge nicht stornieren.")).toBeTruthy();
  });
});

describe("the recorded orders", () => {
  it("hold one of every step", () => {
    expect([ABGEWIESEN, FAELLIG, VOM_MARKT, UNGEPLANT, NACH_STORNO].map((o) => o.schritt)).toEqual([
      "klaeren",
      "melden",
      "besuch",
      "planen",
      null,
    ]);
  });
});
