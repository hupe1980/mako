// The facts a Freigabe lists, as the decision body carries them: processd
// names each fact and the values its segment admits as text, and the body
// takes the Abrechnungsintervall and the Vorjahresverbrauch as the numbers
// they are. The Grundlage nach EnFG travels as processd lists it (`ZG0`,
// `ZG1`, `ZF9+ZU5`, …).

import type { Fakt } from "../data/gen/processd";

/** The facts of a decision body. */
export interface FaktKoerper {
  nachricht?: string;
  bilanzkreis?: string;
  versorgungsart?: string;
  abrechnungsintervall_monate?: number;
  vorjahresverbrauch_kwh?: number;
  enfg?: string;
  stammdaten?: Record<string, unknown>;
  melo_id?: string;
  bestaetigtes_ende?: string;
  bestaetigt_gegenueber?: string;
  abweichender_termin?: string;
  kuendigungsfrist?: string;
}

/** The facts an answer under `code` states: those of every answer, and the code's own. */
export function faktenZumCode(fakten: Fakt[], code: string | null): Fakt[] {
  return fakten.filter((f) => !f.nur_codes?.length || (code && f.nur_codes.includes(code)));
}

/** Read a master-data export without changing its market content. */
export function readMasterData(text: string): Record<string, unknown> | null {
  try {
    const data: unknown = JSON.parse(text);
    return data && typeof data === "object" && !Array.isArray(data) && Object.keys(data).length
      ? (data as Record<string, unknown>)
      : null;
  } catch {
    return null;
  }
}

/** The body fields of the facts filled in for `fakten`; a fact left empty is left out. */
export function faktKoerper(fakten: Fakt[], werte: Record<string, string>): FaktKoerper {
  const k: FaktKoerper = {};
  for (const fakt of fakten) {
    const raw = werte[fakt.feld];
    if (!raw) continue;
    const wert = raw.trim();
    if (!wert) continue;
    if (fakt.feld === "nachricht") k.nachricht = raw;
    else if (fakt.feld === "bilanzkreis") k.bilanzkreis = wert;
    else if (fakt.feld === "versorgungsart") k.versorgungsart = wert;
    else if (fakt.feld === "abrechnungsintervall_monate")
      k.abrechnungsintervall_monate = Number(wert);
    else if (fakt.feld === "vorjahresverbrauch_kwh") {
      // A whole number of kWh (SG9 QTY+Z09: ≥ 0, no decimals); anything else
      // is left out, so the release stays blocked on the missing fact.
      if (/^\d+$/.test(wert)) k.vorjahresverbrauch_kwh = Number(wert);
    } else if (fakt.feld === "melo_id") k.melo_id = wert;
    else if (fakt.feld === "bestaetigtes_ende") k.bestaetigtes_ende = wert;
    else if (fakt.feld === "bestaetigt_gegenueber") k.bestaetigt_gegenueber = wert;
    else if (fakt.feld === "abweichender_termin") k.abweichender_termin = wert;
    else if (fakt.feld === "kuendigungsfrist") k.kuendigungsfrist = wert;
    else if (fakt.feld === "enfg") k.enfg = wert;
    else if (fakt.feld === "stammdaten") {
      const data = readMasterData(wert);
      if (data) k.stammdaten = data;
    }
  }
  return k;
}
