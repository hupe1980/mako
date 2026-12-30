// Feldaufträge as processd serves them: an unplanned Zählerwechsel, a change of
// the metering equipment the Netzbetreiber ordered, a visit whose result is
// due, a market order whose report was refused, and one done after its
// withdrawal. Typed by processd's document.

import ergebnisse from "../../fixtures/feld-ergebnisse.json" with { type: "json" };
import type { ProcessdAuftraege, ProcessdFeldauftrag } from "../data/api/schema.ts";
import type { BusinessDate, Instant } from "../format/brands.ts";

const tag = (d: string) => d as BusinessDate;
const um = (i: string) => i as Instant;
const MELO = "DE00056266802AO6G56M11SN51G21M24S";

const GRUND = {
  rolle: "MSB",
  sparte: "STROM",
  produkte: [],
  meldung: "keine",
} satisfies Partial<ProcessdFeldauftrag>;

export const UNGEPLANT: ProcessdFeldauftrag = {
  ...GRUND,
  id: "f-1",
  art: "zaehlerwechsel",
  status: "angelegt",
  schritt: "planen",
  schritt_faellig_at: um("2026-11-06T23:00:00Z"),
  einsatzort: {
    malo_id: "51238696012",
    melo_id: MELO,
    geraetenummer: "1ESY1160123456",
    strasse: "Lindenweg 4",
    plz: "33129",
    ort: "Delbrück",
    bundesland: "NW",
    zugang: "Zählerschrank im Keller, bitte bei Mustermann klingeln",
  },
  fenster: {
    fruehestens_am: tag("2026-11-02"),
    spaetestens_am: tag("2026-11-08"),
    letzter_arbeitstag: tag("2026-11-06"),
    quelle: "Eichfrist",
  },
  beschreibung: "Der Zähler verliert zum Jahresende seine Eichung.",
  created_at: um("2026-10-28T08:00:00Z"),
};

export const VOM_MARKT: ProcessdFeldauftrag = {
  ...GRUND,
  id: "f-2",
  art: "technikaenderung",
  status: "terminiert",
  schritt: "besuch",
  schritt_faellig_at: um("2026-11-05T10:00:00Z"),
  einsatzort: { melo_id: MELO },
  fenster: {
    fruehestens_am: tag("2026-11-04"),
    spaetestens_am: tag("2026-11-13"),
    letzter_arbeitstag: tag("2026-11-13"),
    quelle: "ORDERS 17011",
  },
  produkte: [{ code: "9991000002305", bezeichnung: "Einbau iMS" }],
  external_ref: "MT-2",
  termin: { von: um("2026-11-05T08:00:00Z"), bis: um("2026-11-05T10:00:00Z") },
  process_id: "7a1c0f0e-6b5a-4b8e-9a53-2f6d0c1b9e11",
  partner_mp_id: "9900357000004",
  auftragsreferenz: "TECH-4711",
  meldung: "offen",
  created_at: um("2026-10-29T08:00:00Z"),
};

export const FAELLIG: ProcessdFeldauftrag = {
  ...UNGEPLANT,
  id: "f-3",
  status: "terminiert",
  schritt: "melden",
  schritt_faellig_at: um("2026-11-02T10:00:00Z"),
  external_ref: "MT-2",
  termin: { von: um("2026-11-02T08:00:00Z"), bis: um("2026-11-02T10:00:00Z") },
};

export const ABGEWIESEN: ProcessdFeldauftrag = {
  ...VOM_MARKT,
  id: "f-4",
  status: "erledigt",
  schritt: "klaeren",
  schritt_faellig_at: null,
  meldung: "abgewiesen",
  meldung_fehler: "makod HTTP 422: no open process holds this Messlokation",
  ergebnis: ergebnisse.technikaenderung,
  besuch_am: tag("2026-11-02"),
  abgeschlossen_at: um("2026-11-02T12:00:00Z"),
};

export const NACH_STORNO: ProcessdFeldauftrag = {
  ...UNGEPLANT,
  id: "f-5",
  status: "storniert",
  schritt: null,
  schritt_faellig_at: null,
  storno_grund: "Der Kunde zieht aus.",
  ergebnis_nach_storno: ergebnisse.zaehlerwechsel,
  abgeschlossen_at: um("2026-11-02T12:00:00Z"),
};

/** In processd's order: a refused report first, closed orders last. */
export const FELDAUFTRAEGE = [ABGEWIESEN, FAELLIG, VOM_MARKT, UNGEPLANT, NACH_STORNO];

/** What `GET /api/v1/feldauftraege` answers for `suche`. */
export function feldSeite(suche: URLSearchParams): ProcessdAuftraege {
  const schritt = suche.get("schritt");
  return {
    auftraege: FELDAUFTRAEGE.filter(
      (o) =>
        (!suche.get("rolle") || o.rolle === suche.get("rolle")) &&
        (!schritt || o.schritt === schritt) &&
        (suche.get("zu_tun") !== "true" || (o.schritt && o.schritt !== "besuch")),
    ),
    saturated: false,
  };
}
