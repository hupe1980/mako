// A write a person decided, under their own token: processd's routes that no
// generated client carries into the first paint.

import { RestAbgelehnt } from "./api/lesen";
import { ServiceUnavailable } from "./mcp";
import { problem, sentence } from "./problem";
import { kopf, type Versand } from "./versand";
import { type Handlung, verweigern } from "./verweigert";

/** An action processd decides. */
export type ProcessdHandlung = Extract<Handlung, { dienst: "processd" }>;

/** Send `body` to `pfad`; a refusal, a 403 and an unknown outcome each throw their own error. */
export async function senden(
  method: "PUT" | "POST",
  pfad: string,
  body: unknown,
  handlung: ProcessdHandlung,
  v: Versand,
): Promise<void> {
  const { dienst } = handlung;
  let res: Response;
  try {
    res = await fetch(pfad, {
      method,
      headers: kopf(v, true),
      body: JSON.stringify(body),
      keepalive: v.keepalive,
    });
  } catch (e) {
    throw new ServiceUnavailable(dienst, e);
  }
  if (res.ok) return;
  const p = await problem(res);
  const raw = p.code ? `${p.code}: ${sentence(p)}` : sentence(p);
  if (res.status === 403) throw verweigern(handlung, raw);
  if (res.status >= 500) throw new ServiceUnavailable(dienst, new Error(raw));
  throw new RestAbgelehnt(res.status, p.code, raw);
}
