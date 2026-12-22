import type { CSSProperties } from "react";

/** Every rule the page's stylesheets hold, inside layers and media queries too. */
function* regeln(liste: Iterable<CSSRule>): Generator<CSSRule> {
  for (const r of liste) {
    yield r;
    if (r instanceof CSSGroupingRule) yield* regeln(r.cssRules);
  }
}

/**
 * The tokens the stylesheets set under `prefers-contrast: more`, as an inline
 * style — read from the loaded rules, so the gallery shows what the system
 * preference shows and holds no second copy of a value.
 */
export function mehrKontrast(): CSSProperties {
  const tokens: Record<string, string> = {};
  for (const sheet of document.styleSheets)
    for (const media of regeln(sheet.cssRules)) {
      if (!(media instanceof CSSMediaRule) || !media.conditionText.includes("prefers-contrast"))
        continue;
      for (const r of regeln(media.cssRules))
        if (r instanceof CSSStyleRule)
          for (const name of r.style)
            if (name.startsWith("--")) tokens[name] = r.style.getPropertyValue(name);
    }
  return tokens as CSSProperties;
}
