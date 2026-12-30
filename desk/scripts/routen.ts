// Every route of the Desk with an address the recorded answers fill, and the
// level-1 heading that says its view has rendered. `aria.ts` compares each
// one's accessibility tree, `zugang.ts` scans each one with axe; a route the
// router has and this list lacks fails there.

import { readFileSync } from "node:fs";
import { resolve } from "node:path";
import type { Page } from "playwright";
import akte from "../fixtures/klaerfall-lf.json" with { type: "json" };

export interface Route {
  name: string;
  pfad: string;
  titel: RegExp;
  /** The Rolle that has the view; Netz unless named. */
  rolle?: "lieferant" | "messstelle";
  /** The recorded run whose services answer; `beantwortet` unless named. */
  lauf?: string;
  /** What the person does first where the address alone shows an empty view. */
  dann?: (page: Page) => Promise<void>;
}

export const ROUTEN: Route[] = [
  { name: "heute", pfad: "heute", titel: /^Heute$/ },
  { name: "freigaben", pfad: "freigaben", titel: /^Freigaben$/ },
  { name: "fristen", pfad: "fristen", titel: /^Fristen/ },
  { name: "sperrauftraege", pfad: "sperrauftraege?id=s-2", titel: /^Sperraufträge$/ },
  {
    name: "feldauftraege",
    pfad: "feldauftraege?id=f-3",
    titel: /^Feldaufträge$/,
    rolle: "messstelle",
    dann: async (page) => {
      await page.getByRole("radio", { name: "Erledigt", exact: true }).check({ force: true });
      await page.getByLabel("Zählerstand").first().waitFor();
    },
  },
  { name: "ueberblick", pfad: "ueberblick", titel: /^Überblick$/ },
  { name: "dead-letters", pfad: "dead-letters", titel: /^Dead Letters$/ },
  { name: "prozesse", pfad: "prozess", titel: /^Prozesse$/ },
  { name: "prozess", pfad: "prozess?key=51238696012", titel: /^Lieferantenwechsel/ },
  { name: "kunden", pfad: "kunden", titel: /^Kunden$/, rolle: "lieferant" },
  { name: "kunde", pfad: "kunde/k-1", titel: /^Erika Mustermann$/, rolle: "lieferant" },
  { name: "assistent", pfad: "assistent", titel: /^Assistent$/ },
  { name: "schattenbetrieb", pfad: "schattenbetrieb", titel: /^Schattenbetrieb$/ },
  { name: "einrichtung", pfad: "einrichtung", titel: /^Einrichtung$/ },
  { name: "lokation", pfad: "lokation/51238696012", titel: /^Marktlokation 51238696012/ },
  { name: "nachrechnen", pfad: "rechnung/b-1", titel: /^Nachrechnen$/ },
  { name: "gegenpartei", pfad: "gegenpartei/9800357000005/NB", titel: /Gasnetz|9800357000005/ },
  { name: "gegenparteien", pfad: "gegenparteien", titel: /^Gegenparteien$/ },
  { name: "zustellungen", pfad: "zustellungen", titel: /^Zustellungen$/ },
  { name: "wasserstoff", pfad: "wasserstoff?id=h2-1", titel: /./ },
  {
    name: "formatwechsel",
    pfad: "formatwechsel",
    titel: /./,
    dann: async (page) => {
      await page.getByLabel("Fassung gültig ab").fill("2027-04-01");
      await page.getByRole("button", { name: "Vergleichen" }).click();
      await page.locator("main section h2").first().waitFor();
    },
  },
  { name: "zahlungen", pfad: "zahlungen", titel: /./, rolle: "lieferant" },
  { name: "anlage", pfad: "anlage/TR-1", titel: /^Photovoltaik/ },
  {
    name: "klaerfaelle",
    pfad: "klaerfaelle",
    titel: /^Klärfälle$/,
    rolle: "lieferant",
    lauf: "klaerfall-lf",
  },
  {
    name: "klaerfall",
    pfad: `klaerfall/${akte.klaerfall.id}`,
    titel: /Z29/,
    rolle: "lieferant",
    lauf: "klaerfall-lf",
  },
];

/** The router's paths no entry above opens; the gallery is a development page. */
export function ohneAufnahme(): string[] {
  const router = readFileSync(resolve(import.meta.dirname, "../src/app/router.tsx"), "utf8");
  return [...router.matchAll(/^ {2}path: "(\/[^"]*)"/gm)]
    .map((m) => m[1] ?? "")
    .filter((p) => p !== "/" && p !== "/dev/gallery")
    .filter((p) => {
      const muster = new RegExp(`^${p.slice(1).replace(/\$\w+/g, "[^/?]+")}(\\?|$)`);
      return !ROUTEN.some((r) => muster.test(r.pfad));
    });
}

/** Wait until the view stands: its title, and no read still under way. */
export async function steht(page: Page, r: Pick<Route, "titel" | "dann">): Promise<void> {
  await page.locator("main h1").filter({ hasText: r.titel }).first().waitFor();
  await r.dann?.(page);
  await page.waitForLoadState("networkidle");
  await page.waitForFunction(() => !document.querySelector("main [aria-busy='true']"));
}
