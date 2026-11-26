// A count as a service returned it. `atLeast` is the service saying its answer
// stopped at a cap — the number is a floor, shown as one.

import { perSprache } from "./locale";

const GROUPED = perSprache((locale) => new Intl.NumberFormat(locale, { maximumFractionDigits: 0 }));

export function formatCount(n: number, atLeast = false): string {
  return `${GROUPED().format(n)}${atLeast ? "+" : ""}`;
}

/** The first inbox page has no parameter; later pages use canonical positive integers. */
export function inboxPage(value: unknown): number | undefined {
  if (typeof value !== "number" && typeof value !== "string") return undefined;
  const page = Number(value);
  return Number.isSafeInteger(page) && page > 1 && String(page) === String(value)
    ? page
    : undefined;
}
