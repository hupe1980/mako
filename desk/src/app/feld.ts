// How a Feldauftrag is named on a row, on Heute and in its own view.

import type { ProcessdFeldauftrag, ProcessdRolle } from "../data/api/schema";
import { ROLLEN, type Rolle } from "./rollen";

/** The Marktrolle whose Feldaufträge `rolle` reads. */
export const feldRolle = (rolle: Rolle) => ROLLEN[rolle].marktrolle as ProcessdRolle;

/** Where the work is: the address, else the most exact identifier. */
export function feldOrt(o: ProcessdFeldauftrag["einsatzort"]): { text: string; kennung: boolean } {
  const adresse = [o.strasse, [o.plz, o.ort].filter(Boolean).join(" ")].filter(Boolean).join(", ");
  return adresse
    ? { text: adresse, kennung: false }
    : { text: o.melo_id ?? o.malo_id ?? "", kennung: true };
}
