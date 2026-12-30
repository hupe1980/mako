// Why a Freigabe waits, in the Sprache in force. The sentences load with the
// queue they explain: every read of one goes through `mitGruenden`.

import type { Freigabe } from "../data/gen/processd";
import { call } from "../data/mcp";
import type { BusinessDate } from "../format/brands";
import { formatBusinessDate } from "../format/date";
import { katalog, worteVon } from "../i18n";
import { ROLLEN, type Rolle } from "./rollen";

type Gruende = typeof import("../i18n/freigabegruende")["freigabegruende"];
let gruende: Gruende | null = null;

/** The queue's answer together with the sentences its rows need. */
export async function mitGruenden<T>(antwort: Promise<T>): Promise<T> {
  const laden = gruende
    ? null
    : import("../i18n/freigabegruende").then(
        (m) => {
          gruende = m.freigabegruende;
        },
        // Without the chunk a row still reads, by the catalogue's own sentence.
        () => undefined,
      );
  const [daten] = await Promise.all([antwort, laden]);
  return daten;
}

/** The sentence of a `grund`; a code the Desk does not know asks for a decision. */
export function freigabeGrund(g: Freigabe["grund"]): string {
  const saetze: Record<string, (p: Record<string, string | undefined>) => string> = gruende
    ? worteVon(gruende)
    : {};
  const satz = Object.hasOwn(saetze, g.code) ? saetze[g.code] : undefined;
  if (!satz) return katalog().freigabenAnsicht.grundUnbekannt;
  const p: Record<string, string | undefined> = { ...g.params };
  if (p.date) p.date = formatBusinessDate(p.date as BusinessDate);
  return satz(p);
}

/** Which part of the queue: a MaLo's entries, or the page after `nach`. */
export interface FreigabenFilter {
  nach?: string | undefined;
  malo?: string | undefined;
}

/** The open Freigaben of a Rolle, one read for the sidebar, Heute and the list. */
export const freigabenAbfrage = (rolle: Rolle, { nach, malo }: FreigabenFilter = {}) => ({
  queryKey: [rolle, "processd", "list_pending_approvals", nach ?? null, malo ?? null],
  queryFn: () =>
    mitGruenden(
      call("processd", "list_pending_approvals", {
        marktrolle: ROLLEN[rolle].marktrolle,
        ...(nach && { nach }),
        ...(malo && { malo_id: malo }),
      }),
    ),
});
