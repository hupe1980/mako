// The Feldauftrag as a person works it: the results each kind of
// work accepts, and its three doors at processd. The result types mirror the
// schemas of `GET /api/v1/feldauftraege/arten`; `fixtures/feld-ergebnisse.json`
// holds one result of every shape, sent by the view's test and checked against
// the published schema by processd's.

import type { BusinessDate, Decimal } from "../format/brands";
import type { ProcessdArt, ProcessdPlanung } from "./api/schema";
import { type ProcessdHandlung, senden } from "./senden";
import type { Versand } from "./versand";

export interface Zaehler {
  geraetenummer: string;
  zaehlerstaende: { obis: string; stand: Decimal }[];
}

/** What a finished visit reports, by kind of work. */
export interface Angaben {
  zaehlereinbau: { eingebaut: Zaehler };
  zaehlerwechsel: { ausgebaut: Zaehler; eingebaut: Zaehler };
  imsys_einbau: {
    eingebaut: Zaehler;
    smgw_id: string;
    gateway_erreichbar: boolean;
    ausgebaut?: Zaehler;
  };
  inbetriebsetzung: { in_betrieb_seit: BusinessDate };
  technikaenderung: { ausgefuehrt: string; geraetenummern?: string[] };
}

export const GRUENDE = [
  "kein_zugang",
  "keine_kommunikationsverbindung",
  "mapping_nicht_umsetzbar",
  "sonstiges",
] as const;
export type Grund = (typeof GRUENDE)[number];

export type Ergebnis = { besuch_am: BusinessDate; bericht: string; bemerkung?: string } & (
  | { ausgang: "erledigt"; angaben: Angaben[ProcessdArt] }
  | { ausgang: "gescheitert"; grund: Grund }
);

export type FeldEntscheidung =
  | { tuer: "planung"; body: ProcessdPlanung }
  | { tuer: "ergebnis"; body: Ergebnis }
  | { tuer: "stornierung"; body: { grund: string } };

/** The permission processd asks for at `tuer`. */
export const feldHandlung = (tuer: FeldEntscheidung["tuer"]): ProcessdHandlung => ({
  dienst: "processd",
  aktion: tuer === "stornierung" ? "feld_stornieren" : "feld_melden",
});

export const feldSenden = (id: string, { tuer, body }: FeldEntscheidung, v: Versand) =>
  senden(
    tuer === "ergebnis" ? "POST" : "PUT",
    `/svc/processd/api/v1/feldauftraege/${encodeURIComponent(id)}/${tuer}`,
    body,
    feldHandlung(tuer),
    v,
  );
