import { useQuery } from "@tanstack/react-query";
import { useState } from "react";
import { useRolle } from "../app/rollen";
import { call } from "../data/mcp";
import { Panel } from "../design/Panel";
import type { Instant } from "../format/brands";
import { formatInstant, parseInstant } from "../format/date";
import { useT } from "../i18n";

export function SwitchBriefing({ id, cutoff }: { id: string; cutoff: Instant | null | undefined }) {
  const { rolle } = useRolle();
  const t = useT().switchBriefing;
  const [open, setOpen] = useState(false);
  const [input, setInput] = useState("");
  const [chosen, setChosen] = useState<Instant>();
  const [invalid, setInvalid] = useState(false);
  const asOf = chosen || cutoff;
  const query = useQuery({
    queryKey: [rolle, "processd", "get_switch_briefing", id, asOf ?? null],
    queryFn: () =>
      call("processd", "get_switch_briefing", { id, ...(asOf ? { as_of: asOf } : {}) }),
    enabled: open,
    retry: false,
  });
  return (
    <Panel className="p-5">
      <details onToggle={(event) => setOpen(event.currentTarget.open)}>
        <summary className="focus-ring cursor-pointer font-semibold">{t.title}</summary>
        <form
          className="mt-4 flex flex-wrap items-end gap-3"
          onSubmit={(event) => {
            event.preventDefault();
            const parsed = parseInstant(input.trim());
            setInvalid(Boolean(input.trim() && !parsed));
            if (!input.trim() || parsed) setChosen(parsed);
          }}
        >
          <label className="flex flex-col gap-1 text-body">
            {t.cutoff}
            <input
              type="text"
              value={input}
              placeholder={cutoff ?? t.now}
              onChange={(event) => setInput(event.target.value)}
              className="focus-ring rounded border border-separator bg-surface px-2 py-1"
            />
          </label>
          <button type="submit" className="focus-ring rounded px-2 py-1 text-accent">
            {t.show}
          </button>
        </form>
        {invalid && <p role="alert">{t.invalid}</p>}
        {query.isPending && open && <p role="status">{t.loading}</p>}
        {query.isError && <p role="status">{t.unavailable}</p>}
        {query.data && (
          <>
            <p className="mt-3 text-body text-text-2">
              {t.asOf} {formatInstant(query.data.as_of)}
            </p>
            {query.data.inquiries.map((inquiry) => (
              <section className="mt-3 border-t border-separator pt-3" key={inquiry.process_id}>
                <h3 className="font-semibold">
                  {inquiry.supplier} · {t.findings[inquiry.finding]}
                </h3>
                <p>
                  {t.reply} {inquiry.expected_reply_pids.join(" / ")} · {t.due}{" "}
                  {formatInstant(inquiry.due_at)}
                </p>
                <p>{t.actions[inquiry.next_action]}</p>
                {inquiry.evidence.map((e) => (
                  <p key={e.event_id} className="text-body">
                    {t[e.kind]} {formatInstant(e.occurred_at)} · {t.seen}{" "}
                    {formatInstant(e.observed_at)} ·{" "}
                    {e.archive_id ? (
                      <a
                        href={`/svc/makod/api/v1/market-messages/${e.archive_id}`}
                        className="focus-ring text-accent underline"
                      >
                        {e.reference}
                      </a>
                    ) : (
                      <code>{e.reference}</code>
                    )}
                  </p>
                ))}
                <small>{inquiry.source}</small>
              </section>
            ))}
            <p className="mt-4 text-body">
              {t.cases} · {t.opened} {query.data.cases.opened} · {t.explained}{" "}
              {query.data.cases.explained} · {t.unknown} {query.data.cases.unknown} · {t.closed}{" "}
              {query.data.cases.closed} · {t.reopened} {query.data.cases.reopened}
            </p>
          </>
        )}
      </details>
    </Panel>
  );
}
