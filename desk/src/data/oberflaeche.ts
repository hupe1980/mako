// The fingerprint of a service's typed MCP surface: for every tool with an
// output schema — the tools the Desk's types are generated from — its input
// and output schema in canonical JSON, hashed. `npm run gen` writes each
// snapshot's fingerprints into src/data/gen; the service computes the same over
// what it serves and states it as a header (`mako_service::openapi`), so the two
// can be compared without a version number either side has to remember to bump.

export interface Werkzeug {
  name: string;
  inputSchema?: unknown;
  outputSchema?: unknown;
}

/** JSON with every object's keys sorted, so key order never changes a fingerprint. */
export function kanonisch(v: unknown): string {
  if (Array.isArray(v)) return `[${v.map(kanonisch).join(",")}]`;
  if (v !== null && typeof v === "object")
    return `{${Object.keys(v)
      .sort()
      .map((k) => `${JSON.stringify(k)}:${kanonisch((v as Record<string, unknown>)[k])}`)
      .join(",")}}`;
  return JSON.stringify(v) ?? "null";
}

/** FNV-1a, 32 bits, as eight hex digits: a fingerprint, not a defence. */
export function fnv(text: string): string {
  let h = 0x811c9dc5;
  for (let i = 0; i < text.length; i++) {
    h ^= text.charCodeAt(i);
    h = Math.imul(h, 0x01000193);
  }
  return (h >>> 0).toString(16).padStart(8, "0");
}

/** Each typed tool's fingerprint, by name; an untyped tool has none. */
export function fingerabdruecke(tools: Werkzeug[]): Record<string, string> {
  return Object.fromEntries(
    tools
      .filter((t) => t.outputSchema !== null && t.outputSchema !== undefined)
      .map((t) => [
        t.name,
        fnv(kanonisch({ inputSchema: t.inputSchema ?? null, outputSchema: t.outputSchema })),
      ]),
  );
}
