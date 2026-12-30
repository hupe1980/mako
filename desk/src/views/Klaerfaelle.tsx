// The Klärfälle list: every case processd holds open for the Rolle, the
// earliest due first, with the most frequent causes above it — a partner whose
// messages fail alike shows as one line, and a click narrows the list to it.

import { useQuery } from "@tanstack/react-query";
import { Link, useSearch } from "@tanstack/react-router";
import { klaerfallAktion, ursacheSatz } from "../app/codes";
import { nichtErreichbar } from "../app/dienste";
import { useRolle } from "../app/rollen";
import type { Fallgruppe } from "../data/gen/processd";
import { call, ServiceUnavailable } from "../data/mcp";
import { FristUhr } from "../design/FristUhr";
import { Icon } from "../design/Icon";
import { Page } from "../design/Page";
import { EmptyState, Notice, Panel } from "../design/Panel";
import { Seiten } from "../design/Seiten";
import { Skeleton } from "../design/Skeleton";
import { formatCount } from "../format/count";
import { useT, useWorte } from "../i18n";
import { klaerfaelle } from "../i18n/ansichten/klaerfaelle";

/** The names marktd knows for `mpIds`, in one read. */
function useNamen(mpIds: string[]): Map<string, string> {
  const { rolle } = useRolle();
  const ids = [...new Set(mpIds)].sort();
  const q = useQuery({
    queryKey: [rolle, "marktd", "partner_namen", ids],
    queryFn: () => call("marktd", "partner_namen", { mp_ids: ids }),
    enabled: ids.length > 0,
    staleTime: 300_000,
  });
  return new Map((q.data?.partner ?? []).map((p) => [p.mp_id, p.name]));
}

export function KlaerfaelleView() {
  const t = useT();
  const w = useWorte(klaerfaelle);
  const { rolle } = useRolle();
  const { partner, ursache, nach } = useSearch({ from: "/klaerfaelle" });
  const filter = { ...(partner && { partner }), ...(ursache && { ursache }) };
  const q = useQuery({
    queryKey: [rolle, "processd", "list_klaerfaelle", "liste", filter, nach ?? null],
    queryFn: () =>
      call("processd", "list_klaerfaelle", {
        ...(partner && { partner_mp_id: partner }),
        ...(ursache && { ursache_code: ursache }),
        ...(nach && { nach }),
      }),
    refetchInterval: 30_000,
  });
  const rows = q.data?.klaerfaelle ?? [];
  const gruppen = (q.data?.gruppen ?? []).filter((g) => g.anzahl > 1);
  const namen = useNamen([
    ...rows.flatMap((k) => (k.partner_mp_id ? [k.partner_mp_id] : [])),
    ...gruppen.flatMap((g) => (g.partner_mp_id ? [g.partner_mp_id] : [])),
    ...(partner ? [partner] : []),
  ]);
  const wer = (mpId: string | null) => (mpId ? (namen.get(mpId) ?? mpId) : w.ohnePartner);
  const gefiltert = Boolean(partner || ursache);
  const istGewaehlt = (g: Fallgruppe) =>
    (g.partner_mp_id ?? undefined) === partner && g.ursache_code === ursache;

  return (
    <Page width="reading" title={t.quellen.klaerfaelle} subtitle={w.untertitel}>
      {q.isError && (
        <Notice
          tone="failure"
          title={q.error instanceof ServiceUnavailable ? nichtErreichbar("processd") : w.fehler}
          raw={q.error.message}
        />
      )}
      {q.isPending && <Skeleton className="h-40" />}
      {gefiltert && (
        <p className="m-0 flex flex-wrap items-center gap-3 px-1 text-body text-text-2">
          <span>{w.nur([partner && wer(partner), ursache].filter(Boolean).join(" · "))}</span>
          <Link to="/klaerfaelle" className="rounded-mark text-accent underline underline-offset-2">
            {w.alle}
          </Link>
        </p>
      )}
      {gruppen.length > 0 && (
        <section aria-labelledby="gruppen" className="flex flex-col gap-2">
          <h2 id="gruppen" className="m-0 px-1 text-headline">
            {w.gruppen}
          </h2>
          <p className="m-0 px-1 text-caption text-text-2">{w.gruppenText}</p>
          <Panel className="overflow-hidden">
            <ul aria-labelledby="gruppen" className="m-0 list-none p-0">
              {gruppen.map((g) => (
                <li
                  key={JSON.stringify([g.partner_mp_id, g.ursache_liste, g.ursache_code])}
                  className="border-b border-separator last:border-b-0"
                >
                  <Link
                    to="/klaerfaelle"
                    search={{
                      ...(g.partner_mp_id && { partner: g.partner_mp_id }),
                      ursache: g.ursache_code,
                    }}
                    aria-current={istGewaehlt(g) ? "true" : undefined}
                    className="flex items-center gap-4 px-5 py-2.5 text-text no-underline hover:bg-fill aria-[current=true]:bg-accent-fill"
                  >
                    <span className="min-w-0 flex-1">
                      <span className="block text-headline wrap-anywhere">{ursacheSatz(g)}</span>
                      <span className="block text-caption text-text-2">{wer(g.partner_mp_id)}</span>
                    </span>
                    <span className="text-title2 font-semibold tabular-nums">
                      {formatCount(g.anzahl)}
                    </span>
                    <Icon name="chevron" size={14} className="text-text-2" />
                  </Link>
                </li>
              ))}
            </ul>
          </Panel>
        </section>
      )}
      {q.data && rows.length === 0 && (
        <Panel>
          <EmptyState glyph="check" title={gefiltert ? w.leerFilter : w.leer} />
        </Panel>
      )}
      {rows.length > 0 && (
        <section aria-labelledby="faelle" className="flex flex-col gap-2">
          <h2 id="faelle" className="m-0 px-1 text-headline">
            {w.liste}
          </h2>
          <Panel className="overflow-hidden">
            <ol aria-labelledby="faelle" className="m-0 list-none p-0">
              {rows.map((k) => (
                <li key={k.id} className="border-b border-separator last:border-b-0">
                  <Link
                    to="/klaerfall/$id"
                    params={{ id: k.id }}
                    className="flex flex-col gap-1 px-5 py-2.5 text-text no-underline hover:bg-fill sm:flex-row sm:items-start sm:gap-4"
                  >
                    <span className="min-w-0 flex-1">
                      <span className="block text-headline wrap-anywhere">{ursacheSatz(k)}</span>
                      <span className="mt-0.5 block text-body text-text-2 wrap-anywhere">
                        {[
                          k.partner_mp_id && wer(k.partner_mp_id),
                          k.message_ref,
                          k.pid && `PID ${k.pid}`,
                          klaerfallAktion(k.aktion),
                          k.occurrences > 1 && t.quellen.mal(formatCount(k.occurrences)),
                        ]
                          .filter(Boolean)
                          .join(" · ")}
                      </span>
                    </span>
                    {k.due_at ? (
                      <FristUhr due={k.due_at} />
                    ) : (
                      <span className="text-body text-text-2">{w.keineFrist}</span>
                    )}
                  </Link>
                </li>
              ))}
            </ol>
          </Panel>
        </section>
      )}
      {q.data && (nach || q.data.weiter) && (
        <Seiten
          to="/klaerfaelle"
          gesamt={q.data.gesamt}
          anfang={nach ? filter : null}
          weiter={q.data.weiter ? { ...filter, nach: q.data.weiter } : null}
        />
      )}
    </Page>
  );
}
