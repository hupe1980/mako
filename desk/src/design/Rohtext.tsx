import { useT } from "../i18n";
import { Icon } from "./Icon";

/** A service's own text, written for a developer in English: it waits under „Details". */
export function Rohtext({ text }: { text: string }) {
  const t = useT();
  return (
    <details className="group">
      <summary className="inline-flex min-h-6 cursor-default list-none items-center gap-1 rounded-item text-callout text-text-2 hover:text-text [&::-webkit-details-marker]:hidden">
        <Icon name="chevron" size={11} className="transition-transform group-open:rotate-90" />
        {t.refusal.details}
      </summary>
      <p lang="en" className="measure m-0 mt-1 font-mono text-callout break-words">
        {text}
      </p>
    </details>
  );
}
