import { useQuery } from "@tanstack/react-query";
import { useState } from "react";
import { useRolle } from "../app/rollen";
import { type Antwort, lesen, RestAbgelehnt } from "../data/api/lesen";
import { ServiceUnavailable } from "../data/mcp";
import { Button } from "../design/Button";
import { Page } from "../design/Page";
import type { BusinessDate } from "../format/brands";
import { formatBusinessDate } from "../format/date";
import { useT } from "../i18n";

const path = "/svc/makod/api/v1/format-candidates/{fv}/impact";
const reasons = [
  "compressed",
  "unnamed",
  "unparseable",
  "outside_deployment",
  "no_binding_profile",
  "baseline_mismatch",
] as const;

export function ImpactReport({ data }: { data: Antwort<typeof path> }) {
  const t = useT().formatImpact;
  type Finding = (typeof data.refusals)[number];
  const messages = new Map<string, [Finding, ...Finding[]]>();
  for (const row of data.refusals) {
    const key = JSON.stringify([row.file, row.message_ref, row.pid]);
    const findings = messages.get(key);
    if (findings) findings.push(row);
    else messages.set(key, [row]);
  }
  return (
    <section className="flex flex-col gap-4">
      <p>
        {data.fv} · {t.period} {formatBusinessDate(data.window.from as BusinessDate)} –{" "}
        {formatBusinessDate(data.window.to as BusinessDate)}
      </p>
      {data.candidates.map((c) => (
        <div key={c.message_type}>
          <strong>{c.message_type}</strong> · {c.against}
          {c.sources.map((s) => (
            <p key={s.file}>
              {t.source} · {s.file}
            </p>
          ))}
        </div>
      ))}
      {data.revalidated === 0 && <p role="status">{t.noCoverage}</p>}
      <dl className="grid gap-3 sm:grid-cols-3">
        {(
          [
            [t.assessed, data.revalidated],
            [t.affected, data.affected_messages],
            [t.findings, data.refusals.length],
          ] as const
        ).map(([label, count]) => (
          <div key={label}>
            <dt>{label}</dt>
            <dd className="text-title font-semibold">{count}</dd>
          </div>
        ))}
      </dl>
      {Array.from(messages, ([key, rows]) => {
        const r = rows[0];
        return (
          <article key={key} className="border-t border-separator py-3">
            <h2>
              {r.message_type} · {r.pid} · {r.message_ref}
            </h2>
            <p>
              {r.richtung === "ausgang" ? t.outbound : t.inbound} · {r.counterparty} ·{" "}
              {formatBusinessDate(r.date as BusinessDate)}
            </p>
            {r.builder && (
              <p>
                {t.builder} · {r.builder}
              </p>
            )}
            <ul>
              {rows.map((row) => (
                <li key={JSON.stringify([row.rule_id, row.segment_position, row.message])}>
                  <p>
                    {row.segment} · {t.position} {row.segment_position} · <code>{row.rule_id}</code>
                  </p>
                  <details>
                    <summary>{t.details}</summary>
                    <p>{row.message}</p>
                    <p>{row.rule_status.join(" · ")}</p>
                  </details>
                </li>
              ))}
            </ul>
            <p>{r.file}</p>
          </article>
        );
      })}
      {data.pid_changes.length > 0 && (
        <section>
          <h2>{t.pidChanges}</h2>
          {data.pid_changes.map((p) => (
            <p key={JSON.stringify([p.file, p.pid, p.change, p.counterparty])}>
              {p.pid} · {p.change === "added" ? t.added : t.removed} · {p.file}
            </p>
          ))}
        </section>
      )}
      {(
        [
          [t.unchanged, data.not_revalidated],
          [t.outside, data.message_types_not_covered],
          [t.unread, data.not_read],
        ] as const
      ).map(
        ([label, counts]) =>
          Object.keys(counts).length > 0 && (
            <section key={label}>
              <h2>{label}</h2>
              <dl>
                {Object.entries(counts).map(([key, count]) => {
                  const reason = label === t.unread ? reasons.find((r) => r === key) : undefined;
                  return (
                    <div key={key} className="flex gap-2">
                      <dt>{reason ? t[reason] : key}</dt>
                      <dd>{count}</dd>
                    </div>
                  );
                })}
              </dl>
            </section>
          ),
      )}
    </section>
  );
}

export function FormatImpactView() {
  const t = useT().formatImpact;
  const { rolle } = useRolle();
  const [input, setInput] = useState("");
  const [fv, setFv] = useState("");
  const q = useQuery({
    queryKey: [rolle, "makod", "format-impact", fv],
    enabled: !!fv,
    retry: false,
    queryFn: ({ signal }) => lesen("makod", path, { path: { fv } }, signal),
  });
  const error = q.error instanceof ServiceUnavailable ? q.error.cause : q.error;
  return (
    <Page width="reading" title={t.title}>
      <form
        className="flex flex-wrap items-end gap-3"
        onSubmit={(e) => {
          e.preventDefault();
          const next = input.trim();
          if (next === fv) void q.refetch();
          else setFv(next);
        }}
      >
        <label>
          {t.candidate}
          <input
            required
            value={input}
            placeholder={t.example}
            onChange={(e) => setInput(e.target.value)}
            className="focus-ring block rounded-control border border-separator p-2"
          />
        </label>
        <Button type="submit" isDisabled={!input.trim() || q.isFetching}>
          {t.compare}
        </Button>
      </form>
      {q.isFetching && <p role="status">{t.loading}</p>}
      {q.isError ? (
        <p role="alert">
          {error instanceof RestAbgelehnt && error.status === 403
            ? t.denied
            : error instanceof RestAbgelehnt && error.code === "format_impact_not_configured"
              ? t.unconfigured
              : t.unavailable}
        </p>
      ) : (
        q.data && <ImpactReport data={q.data} />
      )}
    </Page>
  );
}
