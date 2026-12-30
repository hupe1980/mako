// The inbox's one shape. Every source maps its service's typed answer into
// `Eintrag`s; nothing here computes a Frist — `frist` is the instant the
// service returned, or none.

import type { Anker } from "../data/agent";
import type { GeparkteBuchung } from "../data/gen/accountingd";
import type { Discovery, Pruefposten } from "../data/gen/billingd";
import type { Disput, GehalteneRechnung } from "../data/gen/invoicd";
import type { Freigabe } from "../data/gen/processd";
import type { Instant } from "../format/brands";

/** Where opening an item goes. */
export type Ziel =
  | { to: "/freigaben"; search: { id: string } }
  | { to: "/prozess"; search: { key: string; p?: string } }
  | { to: "/fristen"; search: { id: string } }
  | { to: "/sperrauftraege"; search: { id: string } }
  | { to: "/feldauftraege"; search: { id: string } }
  | { to: "/kunde/$id"; params: { id: string } }
  | { to: "/klaerfall/$id"; params: { id: string } }
  | { to: "/zahlungen" }
  | { to: "/anlage/$trId"; params: { trId: string } };

export interface Eintrag {
  /** Unique across sources: one process reached by two sources is one item. */
  id: string;
  quelle: QuelleId;
  /** The subject, the row's second line: a customer's name, else the identifier. */
  titel: string;
  /** Whether `titel` is an identifier, set in mono. */
  kennung: boolean;
  /** A MaLo displayed as the subject, eligible for a customer-name lookup. */
  namingMalo?: string | null;
  /** The second line: identifiers, PID — what tells two items apart. */
  detail: string;
  /** The task — why it waits — the row's first line. */
  grund: string;
  frist: Instant | null;
  /** Since when it waits, where the service states it: the Arbeitsvorrat's „älteste vom". */
  seit?: Instant | null;
  /** The MaLo or process the agent's Hinweise are filed under. */
  bezug: string[];
  /** What the assistant is asked about when this item has focus. */
  anker: Anker | null;
  /** Where ↵ goes; none while the Desk has no view of the record. */
  ziel: Ziel | null;
  /** What to do about an item with no view of its own, said under its row. */
  naechster?: string;
  /** A Freigabe, a Disput, a Prüfposten and a geparkte Buchung are decided in place, from Heute. */
  freigabe?: Freigabe;
  disput?: Disput;
  pruefposten?: Pruefposten;
  geparkt?: GeparkteBuchung;
  /** An INVOIC whose Entscheidungsbaum stopped at Prüfschritte no record answers. */
  gehalten?: GehalteneRechnung;
}

/** What a Sperr-/Entsperrauftrag waits for next, as processd orders them. */
export const SCHRITTE = ["stornierung", "antwort", "ausfuehrung", "bericht"] as const;
export type Schritt = (typeof SCHRITTE)[number];

/** What a Feldauftrag waits for next, in the order the work takes. */
export const FELDSCHRITTE = ["planen", "besuch", "melden", "klaeren"] as const;
export type Feldschritt = (typeof FELDSCHRITTE)[number];

/** Every source Heute reads, in no particular order. */
export const QUELLE_IDS = [
  "freigaben",
  "klaerfaelle",
  "anmeldungen",
  "nicht_uebermittelt",
  "korrekturbedarf",
  "ableseauftraege",
  "dispute",
  "gehalten",
  "sperrauftraege",
  "feldauftraege",
  "pruefposten",
  "geparkt",
  "abrechnungen",
  "mahnungen",
  "zahlungen",
  "guthaben",
  "anlagen",
  "hinweise",
] as const;

export type QuelleId = (typeof QUELLE_IDS)[number];

/**
 * The sources whose items do not offer „Warum?", each with why. „Warum?" asks
 * the desk-assistant why an item waits, and it can only answer from the record
 * that put the item there — so a source whose record it does not read would
 * get an answer about something else, said with the same confidence.
 */
export const OHNE_WARUM: Partial<Record<QuelleId, string>> = {
  korrekturbedarf:
    "Ein Bilanzierungsgebiet ist kein Anker des Assistenten, und die Netzbilanzierung liest er nicht.",
  ableseauftraege:
    "Der Assistent liest keine Ableseaufträge; zur MaLo nennte er Prozesse, nicht den Auftrag.",
  pruefposten:
    "Der Assistent liest die Rechnungsprüfung nicht; zur MaLo nennte er nicht, warum die Rechnung angehalten ist.",
  gehalten:
    "Der Assistent liest die offenen Prüfschritte nicht; warum die Rechnung gehalten ist, steht schon in der Zeile.",
  sperrauftraege:
    "Der Assistent liest die Sperraufträge nicht; was der Lieferant erwartet, steht schon in der Zeile.",
  feldauftraege:
    "Der Assistent liest die Feldaufträge nicht; worauf der Auftrag wartet, steht schon in der Zeile.",
  zahlungen:
    "Der Assistent liest die Zahlungen nicht; den Vorschlag, welches Konto passt, machen die Kundenkonten selbst.",
  anlagen:
    "Der Assistent liest die EEG-Abrechnung nicht; was der Anlage fehlt, steht schon in der Zeile.",
  guthaben:
    "Der Assistent liest die Guthaben nicht; Betrag und Fälligkeit stehen schon in der Zeile.",
  mahnungen:
    "Der Assistent liest das Mahnwesen nicht; Stufe und offener Betrag stehen schon in der Zeile.",
  abrechnungen:
    "Der Assistent liest die offenen Abrechnungen nicht; warum eine Periode offen ist, sagt der Code der Abrechnung in der Zeile.",
};

/** The Anker „Warum?" asks about for an item, or null where it is not offered. */
export function warumAnker(e: Eintrag): Anker | null {
  return OHNE_WARUM[e.quelle] ? null : e.anker;
}

/** One source's answer this refresh. */
export interface Stand {
  weiter?: string | null;
  discovery?: Discovery | null;
  quelle: QuelleId;
  /** `Freigaben`, `Überfällige Prozesse` — what the footer names. */
  label: string;
  eintraege: Eintrag[];
  laedt: boolean;
  /** Why there is no answer, in the Desk's words; null when the service answered. */
  fehler: string | null;
  /** The service's own text to `fehler`, for „Details". */
  roh?: string | null;
  /** How many items the service holds, where it counts them beyond the page. */
  gesamt?: number | undefined;
  /** The service returned a full page: there are more than shown. */
  mehr: boolean;
}
