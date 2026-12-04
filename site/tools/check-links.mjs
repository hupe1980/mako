// Reject relative Markdown links, and rustdoc intra-doc links, in site content.
//
// `zola check` runs with `internal_level = "error"`, so a dead `@/docs/…` link
// fails the build. Only Zola's own syntax is resolved: a plain `[text](x.md)`
// or `(section/)` is emitted verbatim, resolves against whatever URL the reader
// is on, and 404s without failing anything. So the rule is an allow-list: an
// internal target is `@/`-rooted, or a file co-located with its page.
import { readdir, readFile } from "node:fs/promises";
import { existsSync } from "node:fs";
import { dirname, join, relative } from "node:path";

const ROOT = new URL("../content/", import.meta.url).pathname;
const SCHEMA_URL = "https://hupe1980.github.io/mako/schemas/events/v1/";
const SCHEMAS = new URL("../static/schemas/events/v1/", import.meta.url).pathname;

/** Every Markdown link and image, whatever its target. */
const MD_LINK = /!?\[[^\]]*\]\(\s*([^)\s]+)(?:\s+"[^"]*")?\s*\)/g;

/**
 * Targets a Markdown link may carry:
 *
 * - `@/docs/section/page.md` — Zola's internal link syntax, which `zola check`
 *   resolves and fails the build on when it is dead. Section indexes are
 *   `@/docs/section/_index.md`, not `section/`.
 * - `http:` / `https:` — external, checked by `zola check --skip-external-links`
 *   only when that flag is absent, but never silently wrong internally.
 * - `#anchor` — same-page.
 * - `mailto:` — not a page.
 *
 * - a bare file name (`shot-light.png`) that exists beside the page — a
 *   co-located asset, which Zola copies next to the rendered page.
 *
 * Anything else is relative, unresolved and unvalidated.
 */
const ALLOWED_TARGET = /^(?:@\/|https?:|#|mailto:)/;

/** A file stored beside the page, served beside it: a bare name, not a page. */
const isColocated = (page, target) =>
  !target.includes("/") && !target.endsWith(".md") && existsSync(join(dirname(page), target));

async function* markdownFiles(dir) {
  for (const entry of await readdir(dir, { withFileTypes: true })) {
    const path = join(dir, entry.name);
    if (entry.isDirectory()) yield* markdownFiles(path);
    else if (entry.name.endsWith(".md")) yield path;
  }
}

/**
 * A rustdoc intra-doc link in a file rustdoc never renders.
 *
 * `[`Thing`]` resolves inside a `///` comment and nowhere else. In Markdown it
 * is a *shortcut reference link*, so without a matching `[`Thing`]: target`
 * definition it renders as the literal text `[Thing]` — brackets and all.
 *
 * The habit comes from writing doc comments all day and it has landed three
 * separate ways in this repo: a private item linked from a public doc (which
 * `cargo doc` rejects), a link to a crate `xtask` does not depend on (same),
 * and twelve of these in READMEs and site pages, which nothing rejected because
 * Markdown has no opinion about them.
 */
const RUSTDOC_LINK = /\[(`[^`\]\n]+`)\](?![(:])/g;

/** Fenced and indented code, where these shapes are quotations rather than links. */
const stripCode = (src) =>
  src.replace(/```[\s\S]*?```/g, "").replace(/^ {4,}\S.*$/gm, "");

const missingSchemas = [];
const offenders = [];
const rustdocLinks = [];
const duplicateAnchors = [];
for await (const file of markdownFiles(ROOT)) {
  const src = await readFile(file, "utf8");
  const lines = src.split("\n");
  lines.forEach((line, i) => {
    for (const m of line.matchAll(MD_LINK)) {
      if (m[1].startsWith(SCHEMA_URL)) {
        const name = m[1].slice(SCHEMA_URL.length);
        if (!/^[\w.-]+\.json$/.test(name) || !existsSync(join(SCHEMAS, name))) {
          missingSchemas.push(`${relative(ROOT, file)}:${i + 1}  ${name}`);
        }
        continue;
      }
      if (ALLOWED_TARGET.test(m[1])) continue;
      if (isColocated(file, m[1])) continue;
      offenders.push(`${relative(ROOT, file)}:${i + 1}  ${m[0]}  → target "${m[1]}"`);
    }
  });

  const body = stripCode(src);
  const anchors = new Set();
  for (const heading of body.matchAll(/^ {0,3}#{1,6}[^\n]*\{#([^\s}]+)[^}]*\}\s*$/gm)) {
    const id = heading[1];
    if (anchors.has(id)) duplicateAnchors.push(`${relative(ROOT, file)}  #${id}`);
    anchors.add(id);
  }
  const defined = new Set(
    [...body.matchAll(/^\[([^\]]+)\]:/gm)].map((m) => m[1]),
  );
  for (const m of body.matchAll(RUSTDOC_LINK)) {
    if (defined.has(m[1])) continue;
    rustdocLinks.push(`${relative(ROOT, file)}  [${m[1]}]`);
  }
}

if (missingSchemas.length > 0) {
  console.error("check-links: missing local event schemas\n" + missingSchemas.join("\n"));
  process.exit(1);
}

if (duplicateAnchors.length > 0) {
  console.error("check-links: repeated explicit heading IDs\n" + duplicateAnchors.join("\n"));
  process.exit(1);
}

if (rustdocLinks.length > 0) {
  console.error(
    `\ncheck-links: ${rustdocLinks.length} rustdoc intra-doc link(s) in Markdown.\n\n` +
      rustdocLinks.map((o) => `  ${o}`).join("\n") +
      `\n\nMarkdown has no intra-doc links: without a \`[\`Thing\`]: target\` definition\n` +
      `each renders as the literal text \`[Thing]\`. Drop the brackets and keep the\n` +
      `code span, or write a real link.\n`,
  );
  process.exit(1);
}

if (offenders.length > 0) {
  console.error(
    `\ncheck-links: ${offenders.length} relative Markdown link(s).\n\n` +
      offenders.map((o) => `  ${o}`).join("\n") +
      `\n\nZola resolves internal links written as \`@/docs/section/page.md\` and fails\n` +
      `the build when one is dead. Anything else — \`page.md\`, \`section/\`, \`../x\` —\n` +
      `is emitted verbatim, so it is never validated and 404s in the browser.\n` +
      `Rewrite each as an \`@/\` link; a section index is \`@/docs/section/_index.md\`.\n`,
  );
  process.exit(1);
}

console.log(
  "check-links: every internal link is @/-rooted and no rustdoc intra-doc link " +
    "is left in Markdown",
);
