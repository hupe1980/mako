// The NB's doors on a Sperr-/Entsperrauftrag: the answer to the Lieferant's
// order, the answer to its Stornierung, and the report of a visit. Each is
// held for undo and sent under the person's own token.

import type { paths } from "./api/schema";
import { type ProcessdHandlung, senden } from "./senden";
import type { Versand } from "./versand";

const TUER = {
  answer: "/svc/processd/api/v1/sperr-orders/{id}/answer",
  "cancellation-answer": "/svc/processd/api/v1/sperr-orders/{id}/cancellation-answer",
  execute: "/svc/processd/api/v1/sperr-orders/{id}/execute",
  fail: "/svc/processd/api/v1/sperr-orders/{id}/fail",
} as const;

export type SperrTuer = keyof typeof TUER;
export type SperrBody<T extends SperrTuer> =
  paths[(typeof TUER)[T]]["put"]["requestBody"]["content"]["application/json"];

/** A door with its body, as a form hands it over. */
export type SperrEntscheidung = {
  [T in SperrTuer]: { tuer: T; body: SperrBody<T> };
}[SperrTuer];

/** The permission processd asks for at `tuer`. */
export const sperrHandlung = (tuer: SperrTuer): ProcessdHandlung => ({
  dienst: "processd",
  aktion: tuer === "execute" || tuer === "fail" ? "sperr_berichten" : "sperr_antworten",
});

export const sperrSenden = (id: string, { tuer, body }: SperrEntscheidung, v: Versand) =>
  senden("PUT", TUER[tuer].replace("{id}", encodeURIComponent(id)), body, sperrHandlung(tuer), v);
