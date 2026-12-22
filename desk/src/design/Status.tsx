import type { ReactNode } from "react";
import { Icon, STATUS_ICON } from "./Icon";

export type StatusTon = keyof typeof STATUS_ICON | "neutral";

const TON: Record<StatusTon, string> = {
  critical: "bg-critical-fill text-critical",
  soon: "bg-soon-fill text-soon",
  done: "bg-done-fill text-done",
  info: "bg-info-fill text-info",
  neutral: "bg-fill text-text-2",
};

/**
 * A state as the service names it: the word, its icon and its tint, always
 * together — never colour alone. `gross` stands beside a record's title.
 */
export function Status({
  ton,
  gross = false,
  className = "",
  children,
}: {
  ton: StatusTon;
  gross?: boolean;
  className?: string;
  children: ReactNode;
}) {
  return (
    <span
      data-ton={ton}
      className={`inline-flex shrink-0 items-center gap-1 rounded-full align-middle font-semibold whitespace-nowrap ${
        gross ? "h-6 px-2.5 text-body" : "h-5 px-2 text-caption"
      } ${TON[ton]} ${className}`}
    >
      {ton !== "neutral" && <Icon name={STATUS_ICON[ton]} size={gross ? 14 : 12} />}
      {children}
    </span>
  );
}
