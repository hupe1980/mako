# AGENTS.md — desk/

mako Desk, the operator's web UI: React 19, TypeScript (strict), Vite, Tailwind
4, React Aria Components, TanStack Router/Query. It uses documented REST operations
and typed MCP reads. Business writes use the services’ REST routes.

## Run it

```bash
just dev           # the seeded estate + the Desk with hot reload on :5173, persona switch in the account menu
just dev-ui        # the Desk on desk/fixtures — no services, no Docker
just desk-gen      # refresh services/*/mcp.snapshot.json and regenerate src/data/gen
just desk-check    # generated types current, tsc, biome, vitest — part of `just ci`
just desk-vergleich  # Einrichtung screenshots against desk/vergleich/; --bless after a deliberate change
```

Node comes from `.node-version`; npm ships with it. `npm ci` runs no install
script (`allowScripts` in `package.json`).

## Rules

- **The Desk computes nothing that decides.** A Frist, amount, Werktag, verdict
  or permission comes from a service; the Desk renders it. Only `src/format/`
  turns an instant or an amount into text, and `cargo xtask check-desk` refuses
  `new Date(`, `Date.now(`, `Number(`, `parseFloat(` … anywhere else.
- **Name no service.** An operator knows the Marktkommunikation, not
  `makod`: captions, errors and source chips name services through
  `src/app/dienste.ts`, never by their crate name.
- **The assistant uses agentd's run API** (`src/data/agent.ts`):
  a question starts a run, its answer arrives sentence by sentence with the
  check agentd made — the Desk shows `belegt`, it never decides it.
- **Use the typed business read.** Lokation, Konto and Anlage use `lesen`
  from `src/data/api/client.ts` with routes in the generated OpenAPI types.
  Use this client for new documented REST reads. For MCP, `call(service, tool, args)` accepts the
  tools in `src/data/gen/<service>.ts`, generated from the service's
  `mcp.snapshot.json`; `<service>Untyped` lists the rest. To read a new tool,
  give it an output type in the service (`#[tool(output_schema = …)]` with a
  `CallToolResult::structured` answer), then `just desk-gen`.
- **Never edit `src/data/gen/`.** `npm run gen -- --check` fails on a hand edit.
- **Business dates stay strings.** `BusinessDate`, `Instant` and `Decimal` are
  branded strings; format them with `src/format/`, never through `Date` or
  `number`. Unit tests run with `TZ=America/New_York`, so a date that is only
  right in Germany fails.
- **No request per row; the service orders, filters and counts.** A tenant
  holds up to two million MaLos. A list is the service's page (keyset
  `nach`/`weiter`, a `gesamt` or `saturated` beside it), a page's names come
  from one batch call (vertragd `kunden_zu_malos`), and the Desk never sorts
  or counts a page as if it were the whole list. The view tests count the
  calls a page costs.
- **One Rolle at a time.** Every query key starts with the Rolle; switching
  clears the cache (`src/app/rollen.tsx`). No view combines two Rollen's data.
- **Agent text keeps its disclosure.** Render a model's text through `AiNote`,
  with agentd's `AI-generated.` sentence first, as text.
- **Every word on screen comes from the catalogue** (`src/i18n/`). Add the
  German string to `de.ts` and its English twin to `en.ts` — `en` is typed as
  `de`'s shape, so a missing key is a type error — and read it with
  `const t = useT()` (`katalog()` outside a component). A sentence with a value
  in it is a function (`zeile: (pid, zustand) => …`), so word order is the
  language's. The market's vocabulary (MaLo, Frist, PID, APERAK, Lieferbeginn,
  Klärfall, Werktag, Antwortcode, process names) stays German in `en.ts` too.
  The words only one lazily loaded view needs live in
  `src/i18n/ansichten/<view>.ts`, both languages in the one file, read with
  `useWorte(…)`: they ship with the view and stay out of the first paint.
  `cargo xtask check-desk` refuses JSX text and a literal `aria-label`,
  `title`, `placeholder`, `label`, `textValue` or `alt` in any `.tsx`, with no
  file exempt, and in any `.ts` module a literal text property (`label:`,
  `titel:`, `was:`, `verb:`, …) or a code table naming a value in words
  (`STORNO: "Storno"`); `src/i18n/i18n.test.tsx` renders the views under a marking
  catalogue and refuses any unmarked word.
- **A list that opens entries is a `ListDetail`** (`src/design/ListDetail.tsx`)
  of `ListRow`s: ↑ ↓ select, ↵ opens into the detail, esc returns to the row,
  the selection in the address; one pane at a phone's width.
- **The design is the stack's.** `src/design/stack.css` and
  `src/design/Icon.tsx` are copied whole from the umbrella's `design/`, stamp
  and all, and never edited here; its `design/README.md` is the rulebook.
  `src/design/tokens.css` holds only what the Desk adds, and redefines no
  stack token (`stack.test.ts`). A component names a token: `lint/gestaltung.grit`
  refuses a raw colour, duration, type size or radius, and a written-out
  `aria-label`. To take a new state, copy both files again.
- **A new control appears in `/dev/gallery` in every state.** The gallery
  shows light beside dark, `?kontrast=mehr` raises the contrast.
- **A new route gets a line in `scripts/routen.ts`** with an address the
  recorded answers fill. `npm run zugang` scans each one and the gallery with
  axe in light, dark and more contrast, and fails on one violation or on a
  route without a line; `npm run aria` compares its accessibility tree.
- **The focus ring is the stack's, on every focusable element.** Nothing sets
  `outline-none` on a control; a row in a clipped list pulls the ring inside
  with `data-[focus-visible]:-outline-offset-3`.
- **Every word addresses the operator as „du"**: short, verbs first
  („Prüf die Schreibweise"). `src/i18n/i18n.test.tsx` refuses a formal „Sie"
  or „Ihr" in `de.ts`.
- **Dependencies are few on purpose.** A new runtime package needs a reason
  in the pull request, and its licence must already be in `deny.toml`.

## Building a view

The next view is right by default when it follows these five, each of them
held by `cargo xtask check-desk` or a test:

1. **Page.** Wrap it in `design/Page.tsx`: `width="reading"` for a
   document-like view (≈720 px), `width="work"` for a list, table or grid.
   `title`, an optional one-line `subtitle`, an optional `trailing` action. A
   view sets no width of its own (`max-w-*`, `mx-auto` are refused) — a
   paragraph that needs a line length takes `.measure`.
2. **Type.** The ramp in `design/stack.css`: `text-large-title`
   (page title), `text-title2` (a card's or detail's head), `text-headline`
   (a section head, a row's first line), `text-body`, `text-callout`,
   `text-caption`. Regular and `font-semibold` only; no all-caps, no
   tracking, no `text-[NNpx]`. A secondary label is sentence case in
   `text-text-2`. Mono is for EDIFACT, segment text and config paths; an ID
   is system font with tabular figures.
3. **Status.** `design/Status.tsx`: the word, its icon and its tint together —
   `critical` (refused, failed, overdue), `soon` (a Frist is near, nothing
   else), `info` (in progress), `done`. A solid fill is the one primary
   `Button`'s. A chart's series take `chart-1` … `chart-6`, never a status.
4. **Codes.** A status or enum a service returns goes through its catalogue
   table (`src/app/codes.ts`, `eintrag(…)`); a tool's refusal renders through
   `design/Refusal.tsx` — the catalogue's sentence for the `code`, the
   service's text under „Details", one action. A read that failed is a
   `Notice` with the service's text in `raw`; one under way is a `Skeleton`.
5. **The assistant follows the work.** Hinweise and the Fragen composer sit
   below the view's content, the Hinweise folded to one line; a model's text
   is upright, set off by a 2px `--ai` rule and the sparkle only.

A key/value block is `AngabenListe` + `Angabe` (`design/ListDetail.tsx`):
Get Info's two columns, names trailing-aligned, an empty value left out.
