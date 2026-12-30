import { Link } from "@tanstack/react-router";
import { formatCount } from "../format/count";
import { useT, useWorte } from "../i18n";
import { seiten } from "../i18n/ansichten/seiten";

/** Paging under a list read by key: how many there are, the start and the next page. */
export function Seiten({
  to,
  gesamt,
  anfang,
  weiter,
}: {
  to: "/freigaben" | "/klaerfaelle";
  /** The service's total for the filter. */
  gesamt: number;
  /** The first page's search; null while it is on screen. */
  anfang: Record<string, string> | null;
  /** The next page's search; null on the last. */
  weiter: Record<string, string> | null;
}) {
  const w = useWorte(seiten);
  const t = useT();
  return (
    <nav aria-label={w.blaettern} className="flex flex-wrap items-center gap-3 px-1 text-body">
      <span className="text-caption text-text-2">{w.gesamt(formatCount(gesamt))}</span>
      {anfang && (
        <Link to={to} search={anfang} className="rounded-control text-accent underline">
          {t.heute.firstPage}
        </Link>
      )}
      {weiter && (
        <Link to={to} search={weiter} className="rounded-control text-accent underline">
          {t.heute.nextPage}
        </Link>
      )}
    </nav>
  );
}
