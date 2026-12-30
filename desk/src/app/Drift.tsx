import { notifyManager, useQueries, useQueryClient } from "@tanstack/react-query";
import { useCallback, useMemo, useSyncExternalStore } from "react";
import { STAND } from "../data/api/stand";
import { accountingdOberflaeche } from "../data/gen/accountingd";
import { billingdOberflaeche } from "../data/gen/billingd";
import { edmdOberflaeche } from "../data/gen/edmd";
import { einsdOberflaeche } from "../data/gen/einsd";
import { invoicdOberflaeche } from "../data/gen/invoicd";
import { makodOberflaeche } from "../data/gen/makod";
import { marktdOberflaeche } from "../data/gen/marktd";
import { netzbilanzdOberflaeche } from "../data/gen/netzbilanzd";
import { processdOberflaeche } from "../data/gen/processd";
import { vertragdOberflaeche } from "../data/gen/vertragd";
import type { Service } from "../data/mcp";
import { fnv, kanonisch } from "../data/oberflaeche";
import { Icon } from "../design/Icon";
import { useT } from "../i18n";
import { DIENST } from "./dienste";
import { DRIFT, driftKey } from "./imDrift";

/** The fingerprint each service's snapshot had when the Desk was generated. */
const GENERIERT: Record<Service, Record<string, string>> = {
  accountingd: accountingdOberflaeche,
  billingd: billingdOberflaeche,
  edmd: edmdOberflaeche,
  einsd: einsdOberflaeche,
  invoicd: invoicdOberflaeche,
  makod: makodOberflaeche,
  marktd: marktdOberflaeche,
  netzbilanzd: netzbilanzdOberflaeche,
  processd: processdOberflaeche,
  vertragd: vertragdOberflaeche,
};

type Dienst = keyof typeof DIENST;

/** The services a view has read from: what the drift check asks, and no other. */
function useGelesen(): Dienst[] {
  const cache = useQueryClient().getQueryCache();
  const namen = useSyncExternalStore(
    useCallback((neu) => cache.subscribe(notifyManager.batchCalls(neu)), [cache]),
    () =>
      Object.keys(STAND)
        .filter((dienst) =>
          cache
            .getAll()
            .some(
              (q) =>
                q.queryKey[0] !== DRIFT &&
                q.queryKey.includes(dienst) &&
                (q.state.fetchStatus === "fetching" || q.state.status !== "pending"),
            ),
        )
        .join(),
  );
  return useMemo(() => (namen ? (namen.split(",") as Dienst[]) : []), [namen]);
}

/**
 * Whether `service` serves what the Desk was generated against: one `HEAD` on
 * its document, whose headers carry the fingerprint of the document and of its
 * typed tools. Null where it states neither.
 */
async function imDrift(service: Dienst): Promise<boolean | null> {
  const res = await fetch(`/svc/${service}/api/v1/openapi.json`, { method: "HEAD" });
  if (!res.ok) return null;
  // A proxy that compresses writes the tag as `W/"…"`.
  const rest = /[0-9a-f]{8}/.exec(res.headers.get("etag") ?? "")?.[0];
  const mcp = res.headers.get("mako-mcp-surface");
  const werkzeuge = (GENERIERT as Partial<Record<Dienst, Record<string, string>>>)[service];
  if (!rest && !mcp) return null;
  return (
    (rest !== undefined && rest !== STAND[service]?.abdruck) ||
    (mcp !== null && werkzeuge !== undefined && mcp !== fnv(kanonisch(werkzeuge)))
  );
}

/**
 * The drift banner: a service serving another document or other typed tools
 * than the Desk was generated against is named once, at the top, instead of
 * failing a read later. A service that does not answer is not drift — the view
 * reading it says it is unreachable.
 */
export function Drift() {
  const t = useT();
  const dienste = useGelesen();
  const staende = useQueries({
    queries: dienste.map((service) => ({
      queryKey: driftKey(service),
      queryFn: () => imDrift(service),
      // Asked again when the Desk regains focus — a deploy while it was open
      // shows here — and at most once a minute otherwise.
      staleTime: 60_000,
      refetchOnWindowFocus: true,
      retry: false,
    })),
  });
  const abweichend = dienste.filter((_, i) => staende[i]?.data);
  if (abweichend.length === 0) return null;
  return (
    <div
      role="alert"
      className="flex items-start gap-2 border-b border-critical/30 bg-critical-fill px-(--page-gutter) py-2 text-body text-text lg:px-(--page-gutter-wide)"
    >
      <Icon name="warn" size={14} className="mt-0.5 shrink-0 text-critical" />
      <span>{t.drift.text(abweichend.map((s) => DIENST[s]).join(", "), abweichend.length)}</span>
    </div>
  );
}
