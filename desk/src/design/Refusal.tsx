import { type ReactNode, useEffect, useRef } from "react";
import { refusalCode } from "../app/codes";
import { useT } from "../i18n";
import { Rohtext } from "./Rohtext";

/**
 * A service said no. The catalogue's sentence for the service's stable
 * `code` is what the operator reads; the service's own text — written for a
 * developer, in English — waits under „Details", marked as served text. One
 * action, the way on. It takes the focus when it appears and stays until the
 * person moves on: a refusal is never dismissed for them.
 */
export function Refusal({
  title,
  raw,
  action,
  message,
  focusDetails = false,
}: {
  title: string;
  /** The service's text as it came, `code: sentence` where it states a code. */
  raw: string;
  action?: ReactNode;
  message?: string;
  focusDetails?: boolean;
}) {
  const t = useT();
  const { sentence } = refusalCode(raw);
  const ref = useRef<HTMLDivElement>(null);
  useEffect(() => {
    const target = focusDetails ? ref.current?.querySelector("summary") : ref.current;
    target?.focus();
  }, [focusDetails]);
  return (
    <div
      ref={ref}
      role="alert"
      tabIndex={-1}
      className="flex flex-col items-start gap-2 rounded-item py-2 outline-offset-4"
    >
      <p className="m-0 text-title3 font-semibold text-text">{title}</p>
      <p className="measure m-0 text-body text-text-2">
        {message ?? sentence ?? t.refusal.unknown}
      </p>
      <Rohtext text={raw} />
      {action && <div className="mt-2">{action}</div>}
    </div>
  );
}
