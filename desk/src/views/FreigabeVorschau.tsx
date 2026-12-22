import { useId } from "react";
import { AngabenListe } from "../design/ListDetail";
import { Notice } from "../design/Panel";
import { eintrag, useT } from "../i18n";
import { type Entscheidungsprobe, useMarketPreview } from "./entscheidungsprobe";
import { MarketReferenceFields } from "./MarketReferenceFields";
import { QuickLook } from "./QuickLook";

/**
 * What the decision sends, as the services render it: processd's verdict on
 * the decision, then the message makod's door builds from processd's body —
 * every segment under its AHB name, its findings beside it. A command makod
 * cannot rehearse shows processd's body as it is.
 */
export function FreigabeVorschau({ probe }: { probe: Entscheidungsprobe }) {
  const t = useT();
  const k = t.freigabeVorschau;
  const id = useId();
  const nachricht = useMarketPreview(probe);
  const refused = nachricht.data?.urteil === "abgelehnt";
  const selection = refused ? nachricht.data?.selection : undefined;
  const references = selection?.open_orders ?? selection?.open_references;
  const reason = refused ? nachricht.data?.grund : probe.grund?.text;
  return (
    <section aria-labelledby={id} className="flex flex-col gap-2">
      <h4 id={id} className="m-0 text-caption font-semibold text-text-2">
        {k.titel}
      </h4>
      <p
        className={`m-0 text-body ${refused || probe.urteil === "abgelehnt" ? "text-critical" : "text-text"}`}
      >
        {refused ? k.nachrichtAbgelehnt : eintrag(k.urteil, probe.urteil)}
        {probe.grund && t.codes[probe.grund.code] && <> — {t.codes[probe.grund.code]}</>}
      </p>
      {selection && (
        <Notice
          tone="refusal"
          title={
            t.codes[selection.code] ??
            (selection.code === "market_reference_ambiguous" ? k.ambiguous : k.unmatched)
          }
        >
          {references && references.length > 0 && (
            <ol aria-label={k.references} className="m-0 flex list-none flex-col gap-3 p-0">
              {references.map((reference) => (
                <li
                  key={JSON.stringify(reference)}
                  className="min-w-0 border-t border-separator pt-2"
                >
                  <AngabenListe>
                    <MarketReferenceFields reference={reference} />
                  </AngabenListe>
                </li>
              ))}
            </ol>
          )}
        </Notice>
      )}
      {reason && (
        <details>
          <summary className="cursor-default text-caption">{t.refusal.details}</summary>
          <span lang="en" className="text-callout">
            {reason}
          </span>
        </details>
      )}
      {nachricht.data?.nachrichten.map((n, i) => (
        // biome-ignore lint/suspicious/noArrayIndexKey: one rehearsal's messages, in makod's order
        <QuickLook key={i} nachricht={n} />
      ))}
      {nachricht.isError && (
        <Notice tone="info" title={k.ohneDarstellung}>
          <pre className="m-0 font-mono text-callout break-words whitespace-pre-wrap">
            {JSON.stringify(probe.payload, null, 2)}
          </pre>
        </Notice>
      )}
    </section>
  );
}
