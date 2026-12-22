import { Focusable, Tooltip, TooltipTrigger } from "react-aria-components";
import type { Instant } from "../format/brands";
import { formatInstant, formatInstantUtc } from "../format/date";
import { distance, type Urgency, useNow } from "../format/frist";
import { useT } from "../i18n";
import { Icon, type IconName, STATUS_ICON } from "./Icon";

const LOOK: Record<Urgency, string> = {
  lapsed: "bg-critical-fill text-critical",
  critical: "bg-critical-fill text-critical",
  soon: "bg-soon-fill text-soon",
  calm: "text-text-2",
};

const SYMBOL: Record<Urgency, IconName> = {
  lapsed: STATUS_ICON.critical,
  critical: STATUS_ICON.critical,
  soon: STATUS_ICON.soon,
  calm: "clock",
};

/**
 * The Frist-Uhr: how far a deadline is, in words and colour, with the instant
 * in Berlin and UTC on hover or focus. `now` is injectable for the gallery.
 */
export function FristUhr({
  due,
  now,
  compact = false,
  gross = false,
}: {
  due: Instant;
  now?: number;
  /** In a list that already says the Frist has lapsed: „vor 2 Tagen", not „abgelaufen vor …". */
  compact?: boolean;
  /** The page's one headline Frist, top right of a record. */
  gross?: boolean;
}) {
  const t = useT();
  const ticking = useNow();
  const { urgency, text } = distance(due, now ?? ticking, compact);
  return (
    <TooltipTrigger delay={300}>
      <Focusable>
        <time
          dateTime={due}
          // biome-ignore lint/a11y/noNoninteractiveTabindex: the tooltip with the exact instant must be reachable by keyboard
          tabIndex={0}
          className={`inline-flex items-center gap-1 rounded-full font-semibold whitespace-nowrap ${gross ? "h-9 px-3 text-title1" : "h-6 px-2 text-body"} ${LOOK[urgency]}`}
        >
          <Icon name={SYMBOL[urgency]} size={gross ? 20 : 14} />
          <span className="sr-only">{t.fristUhr[urgency]}: </span>
          {text}
        </time>
      </Focusable>
      <Tooltip
        offset={6}
        className="rounded-control bg-surface-raised px-3 py-2 text-body text-text shadow-popover"
      >
        <div className="font-semibold">{t.zeit.uhr(formatInstant(due))}</div>
        <div className="text-caption text-text-2">{formatInstantUtc(due)}</div>
      </Tooltip>
    </TooltipTrigger>
  );
}
