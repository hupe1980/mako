// Three Sperr-/Entsperraufträge as processd serves them, one per step a
// person takes: a Stornierung, an unanswered order that came too late, and a
// confirmed one waiting for its visit. Typed by processd's document.

import type { ProcessdSperrOrderDetail, ProcessdSperrOrderPage } from "../data/api/schema.ts";
import type { BusinessDate, Instant } from "../format/brands.ts";

const tag = (d: string) => d as BusinessDate;
const um = (i: string) => i as Instant;

const GRUND = {
  tenant: "stadtwerke-musterstadt",
  lf_mp_id: "9900357000004",
  sparte: "STROM",
  status: "pending",
  sperrversuche: 0,
  iftsta_attempts: 0,
  antwort_codeliste: "E_0470",
  antworten: [],
  stornierungsantworten: [],
  ergebnisse: [],
  weiterer_versuch_moeglich: false,
  darf_antworten: true,
  darf_berichten: true,
} as const;

const code = (antwortcode: string, zustimmung: boolean, bedeutung: string) => ({
  antwortcode,
  bedeutung,
  zustimmung,
  bemerkung_erforderlich: false,
  kosten_erforderlich: false,
  vorgeschlagen: false,
});

const VOR_ORT: ProcessdSperrOrderDetail["ergebnisse"] = [
  {
    ergebnis: "executed",
    pruefschritt_code: "A07",
    bedeutung: "Marktlokation wurde gesperrt (Prüfschritt 7)",
  },
  {
    ergebnis: "failed",
    pruefschritt_code: "A08",
    bedeutung:
      "Der Anschlussnutzer wurde nicht angetroffen. Es gab keine Anzeichen dafür, dass dieser anwesend war (Prüfschritt 2)",
  },
  {
    ergebnis: "failed",
    pruefschritt_code: "A02",
    bedeutung:
      "Marktlokation wurde nicht gesperrt, da eine aktive Zutrittsverweigerung vorlag (Prüfschritt 3)",
  },
  {
    ergebnis: "msb_refused",
    pruefschritt_code: "A01",
    bedeutung:
      "Keine Sperrung nach Ansicht des MSB, der Antwortgrund des MSB wird mitgeteilt (Prüfschritt 10)",
  },
];

export const STORNIERT: ProcessdSperrOrderDetail = {
  ...GRUND,
  antworten: [],
  id: "s-1",
  malo_id: "41203768152",
  order_type: "sperrung",
  process_id: "p-31",
  pruefidentifikator: 17115,
  fruehestens_am: tag("2026-11-09"),
  ausfuehrung_faellig_am: tag("2026-11-17"),
  vorlauffrist_eingehalten: true,
  antwortcode: "A08",
  angenommen: true,
  beantwortet_at: um("2026-10-27T09:12:00Z"),
  storno_eingegangen_at: um("2026-11-04T07:40:00Z"),
  storno_faellig_at: um("2026-11-05T22:59:59Z"),
  schritt: "stornierung",
  schritt_faellig_at: um("2026-11-05T22:59:59Z"),
  stornierungsantworten: [
    code("A03", true, "Sperrauftrag ist bis zum Vortag der Sperrung storniert (Prüfschritt 4)"),
    code("A04", true, "Sperrauftrag ist am Tag der Sperrung storniert (Prüfschritt 5)"),
    code("A05", false, "Stornierung des Sperrauftrags nicht mehr möglich (Prüfschritt 5)"),
  ],
  ergebnisse: VOR_ORT,
  weiterer_versuch_moeglich: true,
  created_at: um("2026-10-26T10:00:00Z"),
  updated_at: um("2026-11-04T07:40:00Z"),
};

export const UNBEANTWORTET: ProcessdSperrOrderDetail = {
  ...GRUND,
  stornierungsantworten: [],
  ergebnisse: [],
  id: "s-2",
  malo_id: "51238696012",
  order_type: "sperrung",
  process_id: "p-32",
  pruefidentifikator: 17115,
  ausfuehrung_am: tag("2026-11-12"),
  ausfuehrung_um: um("2026-11-12T09:00:00Z"),
  treffpunkt_strasse: "Lindenweg 4",
  treffpunkt_plz: "12345",
  treffpunkt_ort: "Musterstadt",
  treffpunkt_hinweis: "Zählerschrank im Hof",
  hinweis: "Der Gerichtsvollzieher ist vor Ort.",
  vorlauffrist_eingehalten: false,
  vorlauffrist_spaetester_ut: tag("2026-10-27"),
  msb_fenster: {
    angefragt: tag("2026-11-12"),
    fruehester_sperrtermin: tag("2026-11-13"),
    eingehalten: false,
    lesart: {
      key: "msb_vorlauf_lesart",
      value: "additiv",
      quelle: "BK6-24-174 Anlage 1b (GPKE Teil 2) Kap. 3.5.1.2 Nr. 2–4, S. 106–107",
    },
  },
  antwort_faellig_at: um("2026-11-06T22:59:59Z"),
  schritt: "antwort",
  schritt_faellig_at: um("2026-11-06T22:59:59Z"),
  antworten: [
    code("A01", false, "Marktlokation ist bereits gesperrt (Prüfschritt 10)"),
    {
      ...code("A05", false, "Verhinderungsgrund liegt vor (Prüfschritt 80)"),
      bemerkung_erforderlich: true,
    },
    {
      ...code(
        "A06",
        false,
        "Fristverletzung bei einem termingebundenen Sperrauftrag (Prüfschritt 100)",
      ),
      vorgeschlagen: true,
    },
    code(
      "A08",
      true,
      "Sperrung wird über das elektronische Preisblatt abgebildet (Prüfschritt 130)",
    ),
    {
      ...code(
        "A09",
        true,
        "Die individuellen Sperrkosten werden in der Nachricht ausgetauscht (Prüfschritt 130)",
      ),
      kosten_erforderlich: true,
    },
  ],
  created_at: um("2026-11-05T08:00:00Z"),
  updated_at: um("2026-11-05T08:00:00Z"),
};

export const BESTAETIGT: ProcessdSperrOrderDetail = {
  ...GRUND,
  antworten: [],
  stornierungsantworten: [],
  id: "s-3",
  malo_id: "41203768152",
  order_type: "sperrung",
  process_id: "p-33",
  beauftragt_at: um("2026-10-26T10:00:00Z"),
  pruefidentifikator: 17115,
  fruehestens_am: tag("2026-11-05"),
  ausfuehrung_faellig_am: tag("2026-11-13"),
  vorlauffrist_eingehalten: true,
  antwortcode: "A08",
  angenommen: true,
  beantwortet_at: um("2026-10-27T09:12:00Z"),
  schritt: "ausfuehrung",
  schritt_faellig_at: um("2026-11-13T22:59:59Z"),
  ergebnisse: VOR_ORT,
  weiterer_versuch_moeglich: true,
  created_at: um("2026-10-26T10:00:00Z"),
  updated_at: um("2026-10-27T09:12:00Z"),
};

export const AUFTRAEGE = [STORNIERT, UNBEANTWORTET, BESTAETIGT];

/** The list as processd answers it, the orders in its Frist order. */
export const seite = (schritt: string | null): ProcessdSperrOrderPage => ({
  orders: AUFTRAEGE.filter((o) => !schritt || o.schritt === schritt),
  saturated: false,
});
