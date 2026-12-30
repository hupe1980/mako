import { useQuery } from "@tanstack/react-query";
import { useState } from "react";
import { useRolle } from "../app/rollen";
import { type Antwort, lesen, RestAbgelehnt } from "../data/api/lesen";
import { ServiceUnavailable } from "../data/mcp";
import { Button } from "../design/Button";
import { Eingabefeld } from "../design/Eingabe";
import { Page } from "../design/Page";
import { Notice, Panel } from "../design/Panel";
import type { BusinessDate } from "../format/brands";
import { formatCount } from "../format/count";
import { formatBusinessDate, heuteBerlin, tageVerschoben } from "../format/date";
import { useWorte } from "../i18n";
import { FORMATWECHSEL } from "../i18n/ansichten/formatwechsel";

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
  const t = useWorte(FORMATWECHSEL);
  type Finding = (typeof data.refusals)[number];
  const messages = new Map<string, [Finding, ...Finding[]]>();
  for (const row of data.refusals) {
    const key = JSON.stringify([row.file, row.message_ref, row.pid]);
    const findings = messages.get(key);
    if (findings) findings.push(row);
    else messages.set(key, [row]);
  }
  return (
    <div className="flex flex-col gap-5">
      <Panel className="flex flex-col gap-4 p-5">
        <div>
          <h2 className="m-0 text-title2 font-semibold">{data.fv}</h2>
          <p className="m-0 mt-0.5 text-body text-text-2">
            {t.period} {formatBusinessDate(data.window.from as BusinessDate)} –{" "}
            {formatBusinessDate(data.window.to as BusinessDate)}
          </p>
        </div>
        {data.revalidated === 0 && (
          <p role="status" className="m-0 text-body font-semibold">
            {t.noCoverage}
          </p>
        )}
        <dl className="m-0 grid gap-3 sm:grid-cols-3">
          {(
            [
              [t.assessed, data.revalidated],
              [t.affected, data.affected_messages],
              [t.findings, data.refusals.length],
            ] as const
          ).map(([label, count]) => (
            <div key={label} className="flex flex-col-reverse gap-0.5">
              <dt className="text-callout text-text-2">{label}</dt>
              <dd className="num m-0 text-title1 font-semibold">{formatCount(count)}</dd>
            </div>
          ))}
        </dl>
        <ul className="m-0 flex list-none flex-col gap-1 border-t border-separator p-0 pt-3 text-body text-text-2">
          {data.candidates.map((c) => (
            <li key={c.message_type}>
              <strong className="font-semibold text-text">{c.message_type}</strong> · {c.against}
              {c.sources.map((s) => (
                <span key={s.file} className="block text-callout">
                  {t.source} · {s.file}
                </span>
              ))}
            </li>
          ))}
        </ul>
      </Panel>
      {Array.from(messages, ([key, rows]) => {
        const r = rows[0];
        return (
          <article key={key}>
            <Panel className="flex flex-col gap-3 p-5">
              <div>
                <h2 className="m-0 text-headline">
                  {r.message_type} · {r.pid} · {r.message_ref}
                </h2>
                <p className="m-0 mt-0.5 text-body text-text-2">
                  {r.richtung === "ausgang" ? t.outbound : t.inbound} · {r.counterparty} ·{" "}
                  {formatBusinessDate(r.date as BusinessDate)}
                </p>
                {r.builder && (
                  <p className="m-0 text-callout text-text-2">
                    {t.builder} · {r.builder}
                  </p>
                )}
              </div>
              <ul className="m-0 flex list-none flex-col p-0">
                {rows.map((row) => (
                  <li
                    key={JSON.stringify([row.rule_id, row.segment_position, row.message])}
                    className="border-t border-separator py-2"
                  >
                    <p className="m-0 text-body">
                      <span className="font-semibold">{row.segment}</span> · {t.position}{" "}
                      {row.segment_position} ·{" "}
                      <code className="text-callout break-all">{row.rule_id}</code>
                    </p>
                    <details className="mt-1 text-callout text-text-2">
                      <summary className="w-fit cursor-pointer rounded-mark py-1">
                        {t.details}
                      </summary>
                      <p className="m-0">{row.message}</p>
                      <p className="m-0">{row.rule_status.join(" · ")}</p>
                    </details>
                  </li>
                ))}
              </ul>
              <p className="m-0 text-caption break-all text-text-2">{r.file}</p>
            </Panel>
          </article>
        );
      })}
      {data.pid_changes.length > 0 && (
        <Panel className="p-5">
          <h2 className="m-0 mb-2 text-headline">{t.pidChanges}</h2>
          <ul className="m-0 flex list-none flex-col gap-1 p-0 text-body">
            {data.pid_changes.map((p) => (
              <li key={JSON.stringify([p.file, p.pid, p.change, p.counterparty])}>
                {p.pid} · {p.change === "added" ? t.added : t.removed}
                <span className="text-text-2"> · {p.file}</span>
              </li>
            ))}
          </ul>
        </Panel>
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
            <Panel key={label} className="p-5">
              <h2 className="m-0 mb-2 text-headline">{label}</h2>
              <dl className="m-0 flex flex-col">
                {Object.entries(counts).map(([key, count]) => {
                  const reason = label === t.unread ? reasons.find((r) => r === key) : undefined;
                  return (
                    <div
                      key={key}
                      className="flex justify-between gap-3 border-t border-separator py-1.5 text-body first:border-t-0"
                    >
                      <dt>{reason ? t[reason] : key}</dt>
                      <dd className="num m-0 font-semibold">
                        {count !== undefined && formatCount(count)}
                      </dd>
                    </div>
                  );
                })}
              </dl>
            </Panel>
          ),
      )}
    </div>
  );
}

/** The next 1 April or 1 October: when a format release usually takes effect. */
function naechsterStichtag(): string {
  const heute = heuteBerlin();
  const jahr = heute.slice(0, 4);
  return (
    [`${jahr}-04-01`, `${jahr}-10-01`].find((stichtag) => stichtag > heute) ??
    `${tageVerschoben(heute, 365).slice(0, 4)}-04-01`
  );
}

export function FormatImpactView() {
  const t = useWorte(FORMATWECHSEL);
  const { rolle } = useRolle();
  const [tag, setTag] = useState(naechsterStichtag);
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
          const next = `fv${tag.replaceAll("-", "")}`;
          if (next === fv) void q.refetch();
          else setFv(next);
        }}
      >
        <Eingabefeld label={t.candidate} type="date" value={tag} onChange={setTag} breite="kurz" />
        <Button type="submit" variant="primary" className="h-9" isDisabled={!tag || q.isFetching}>
          {t.compare}
        </Button>
      </form>
      {q.isFetching && (
        <p role="status" className="m-0 text-body text-text-2">
          {t.loading}
        </p>
      )}
      {q.isError ? (
        <Notice
          tone="refusal"
          title={
            error instanceof RestAbgelehnt && error.status === 403
              ? t.denied
              : error instanceof RestAbgelehnt && error.code === "format_impact_not_configured"
                ? t.unconfigured
                : t.unavailable
          }
        />
      ) : (
        q.data && <ImpactReport data={q.data} />
      )}
    </Page>
  );
}
