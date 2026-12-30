import { readFileSync } from "node:fs";
import { resolve } from "node:path";
import { QueryClient, QueryClientProvider } from "@tanstack/react-query";
import { cleanup, render, screen, waitFor } from "@testing-library/react";
import { afterEach, describe, expect, it, vi } from "vitest";
import { Drift } from "../app/Drift";
import { abdruck } from "./api/dokument";
import { STAND } from "./api/stand";
import { marktdOberflaeche } from "./gen/marktd";
import { processdOberflaeche } from "./gen/processd";
import { fingerabdruecke, fnv, kanonisch, type Werkzeug } from "./oberflaeche";

// The drift banner: the fingerprints a service states against the ones the
// Desk was generated from. A typed read against a changed tool fails later and
// obscurely; the banner says so up front, naming the service.

const snapshot = (svc: string) =>
  JSON.parse(
    readFileSync(
      resolve(import.meta.dirname, `../../../services/${svc}/mcp.snapshot.json`),
      "utf8",
    ),
  ) as Werkzeug[];

const GENERIERT = {
  marktd: { etag: `"${STAND.marktd?.abdruck}"`, mcp: fnv(kanonisch(marktdOberflaeche)) },
  processd: { etag: `"${STAND.processd?.abdruck}"`, mcp: fnv(kanonisch(processdOberflaeche)) },
};
type Dienst = keyof typeof GENERIERT;
type Kopf = { etag?: string; mcp?: string };

/** The Desk after it read from `gelesen`, each service stating the headers of `kopf`. */
async function zeige(gelesen: Dienst[], kopf: (svc: Dienst) => Kopf | null) {
  const fetch = vi.fn(async (url: string, _init?: RequestInit) => {
    const k = kopf(url.split("/")[2] as Dienst);
    if (!k) return new Response(null, { status: 503 });
    const headers = new Headers();
    if (k.etag) headers.set("etag", k.etag);
    if (k.mcp) headers.set("mako-mcp-surface", k.mcp);
    return new Response(null, { headers });
  });
  vi.stubGlobal("fetch", fetch);
  const client = new QueryClient({ defaultOptions: { queries: { retry: false } } });
  for (const svc of gelesen) client.setQueryData(["netz", svc, "ein_werkzeug"], {});
  render(
    <QueryClientProvider client={client}>
      <Drift />
    </QueryClientProvider>,
  );
  await waitFor(() => {
    for (const svc of gelesen)
      expect(client.getQueryState(["drift", svc])?.status).not.toBe("pending");
  });
  return fetch.mock.calls.map(([url, init]) => `${init?.method ?? "GET"} ${url}`);
}

afterEach(() => {
  cleanup();
  vi.unstubAllGlobals();
});

describe("the MCP surface fingerprint", () => {
  it("does not depend on key order or tool order", () => {
    const tools = snapshot("processd");
    const shuffled = [...tools]
      .reverse()
      .map((t) => Object.fromEntries(Object.entries(t).reverse())) as unknown as typeof tools;
    expect(kanonisch(fingerabdruecke(shuffled))).toBe(kanonisch(fingerabdruecke(tools)));
  });

  it("changes when a typed tool's output changes, and not for an untyped one", () => {
    const tools = snapshot("processd");
    const stand = fnv(kanonisch(fingerabdruecke(tools)));
    const changed = tools.map((t) => (t.name === "get_process" ? { ...t, outputSchema: {} } : t));
    expect(fnv(kanonisch(fingerabdruecke(changed)))).not.toBe(stand);
    const untyped = [...tools, { name: "neu", inputSchema: {} }];
    expect(fnv(kanonisch(fingerabdruecke(untyped)))).toBe(stand);
  });

  // The vector `mako_service::openapi` tests too: both sides compute the same.
  it("is the one the services compute", () => {
    const vektor = JSON.parse(
      '{"z":[1,1.0,0.5,-0.0,18446744073709551615,1e21,0.0000001],"ä":"Zeile\\n\\"Tab\\"\\t\\u0001","\\ud83d\\ude00":null,"\\uffee":true,"a":{}}',
    );
    expect(abdruck(vektor)).toBe("58c4f3ff");
    const tools: Werkzeug[] = [
      { name: "b", inputSchema: { type: "object" }, outputSchema: { x: 1 } },
      { name: "a", inputSchema: {}, outputSchema: null },
    ];
    expect(fnv(kanonisch(fingerabdruecke(tools)))).toBe("caa65617");
  });
});

describe("the drift banner", () => {
  it("asks each service the view reads once, for its headers alone", async () => {
    const calls = await zeige(["marktd", "processd"], (svc) => GENERIERT[svc]);
    expect(calls.sort()).toEqual([
      "HEAD /svc/marktd/api/v1/openapi.json",
      "HEAD /svc/processd/api/v1/openapi.json",
    ]);
    expect(screen.queryByRole("alert")).toBeNull();
  });

  it("names the service whose typed tools differ, and no other", async () => {
    await zeige(["marktd", "processd"], (svc) =>
      svc === "processd" ? { ...GENERIERT.processd, mcp: "00000000" } : GENERIERT[svc],
    );
    const banner = await screen.findByRole("alert");
    expect(banner.textContent).toContain("Prozessüberwachung");
    expect(banner.textContent).not.toContain("Marktstammdaten");
    expect(banner.textContent).not.toContain("processd");
  });

  it("names a service whose REST document differs", async () => {
    await zeige(["marktd"], () => ({ ...GENERIERT.marktd, etag: '"00000000"' }));
    expect((await screen.findByRole("alert")).textContent).toContain("Marktstammdaten");
  });

  it("reads the tag of a compressed answer", async () => {
    await zeige(["marktd"], () => ({ ...GENERIERT.marktd, etag: `W/${GENERIERT.marktd.etag}` }));
    expect(screen.queryByRole("alert")).toBeNull();
  });

  it("says nothing about a service that states no fingerprint or does not answer", async () => {
    await zeige(["marktd", "processd"], (svc) => (svc === "marktd" ? {} : null));
    expect(screen.queryByRole("alert")).toBeNull();
  });
});
