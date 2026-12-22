import type { ReactNode } from "react";
import { Icon, type IconName } from "./Icon";
import { Rohtext } from "./Rohtext";

/** A content surface. */
export function Panel({ children, className = "" }: { children: ReactNode; className?: string }) {
  return (
    <section
      className={`squircle rounded-panel border border-separator bg-surface shadow-panel ${className}`}
    >
      {children}
    </section>
  );
}

/** A quiet, centred state: nothing to show, nothing went wrong — one glyph, one line. */
export function EmptyState({
  title,
  glyph,
  children,
}: {
  title: string;
  glyph?: IconName;
  children?: ReactNode;
}) {
  return (
    <div className="flex flex-col items-center justify-center gap-2 px-6 py-16 text-center">
      {glyph && <Icon name={glyph} size={28} className="mb-1 text-done" />}
      <p className="m-0 text-title2 font-semibold text-text">{title}</p>
      {children && <div className="max-w-sm text-body text-text-2">{children}</div>}
    </div>
  );
}

/** A state that needs the reader: a refusal or a failure, with the service's words —
 * or an assurance (`info`) the reader can rely on. */
export function Notice({
  tone,
  title,
  raw,
  children,
}: {
  tone: "refusal" | "failure" | "info";
  title: string;
  /** The service's own text as it came: kept under „Details". */
  raw?: string;
  children?: ReactNode;
}) {
  const look =
    tone === "failure"
      ? "border-critical/30 bg-critical-fill"
      : tone === "info"
        ? "border-done/30 bg-done-fill"
        : "border-separator bg-fill";
  return (
    <div
      role={tone === "info" ? "status" : "alert"}
      className={`squircle rounded-panel border p-4 ${look}`}
    >
      <p className="m-0 text-body font-semibold text-text">{title}</p>
      {children && <div className="mt-1 text-body text-text">{children}</div>}
      {raw && (
        <div className="mt-1">
          <Rohtext text={raw} />
        </div>
      )}
    </div>
  );
}
