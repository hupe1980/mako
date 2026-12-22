import { useT } from "../i18n";

/**
 * A read still under way, in the content's shape. It stays invisible for the
 * first 300 ms (`.skeleton`), so a fast answer never flashes it; a screen
 * reader is told once, politely.
 */
export function Skeleton({ className }: { className: string }) {
  const t = useT();
  return (
    <div role="status" aria-busy="true">
      <span className="sr-only">{t.steuer.laedt}</span>
      <div aria-hidden="true" className={`skeleton ${className}`} />
    </div>
  );
}
