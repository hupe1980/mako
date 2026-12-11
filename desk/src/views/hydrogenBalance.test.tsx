import { QueryClient, QueryClientProvider } from "@tanstack/react-query";
import { createMemoryHistory, RouterProvider } from "@tanstack/react-router";
import { cleanup, fireEvent, render, screen } from "@testing-library/react";
import { afterEach, expect, it, vi } from "vitest";
import { RolleProvider } from "../app/rollen";
import { createDeskRouter } from "../app/router";

afterEach(() => {
  cleanup();
  vi.unstubAllGlobals();
});

it("renders the receipt's reported quality and exact quantity without rounding", async () => {
  vi.stubGlobal("fetch", async (url: string) => {
    if (url.endsWith("/hydrogen/balances/test-id"))
      return Response.json({
        message: { documentNumber: "doc-1" },
        parties: { sender: { partnerCode: "wm" }, recipient: { partnerCode: "bk" } },
        balancingData: {
          clusterId: "cluster-a",
          internalAccount: "account-a",
          asOfDate: "2028-06-13T16:21:00Z",
          balancingFigures: [
            {
              quantityType: "BGBalance",
              values: [
                {
                  periodStart: "2028-06-13T16:00:00Z",
                  periodEnd: "2028-06-13T16:15:00Z",
                  quality: "preliminary",
                  quantity: "-0.12345678901234567890123456789",
                },
              ],
            },
          ],
        },
      });
    if (url === "/config.json") return Response.json({});
    return Response.json({ result: { content: [], structuredContent: {} } });
  });
  const router = createDeskRouter(
    createMemoryHistory({ initialEntries: ["/wasserstoff?id=test-id"] }),
  );
  await router.load();
  render(
    <QueryClientProvider client={new QueryClient()}>
      <RolleProvider>
        <RouterProvider router={router} />
      </RolleProvider>
    </QueryClientProvider>,
  );
  expect(await screen.findByText("-0,12345678901234567890123456789")).toBeTruthy();
  expect(screen.getByText("Vorläufig")).toBeTruthy();
  expect(screen.getByText("account-a")).toBeTruthy();
});

it("imports the original file text and opens the returned receipt", async () => {
  const source = '{"account":"Köln","quantity":0.12345678901234567890123456789}';
  let posted: unknown;
  const receipt = "9dbcd193-f84d-4c8f-aad4-6bc67b05647a";
  const fetcher = vi.fn(async (url: string, init?: RequestInit) => {
    if (url.endsWith("/hydrogen/balances") && init?.method === "POST") {
      posted = JSON.parse(String(init.body));
      if (String(init.body).includes("Causer"))
        return Response.json({ code: "hydrogen_zero_balance_causer" }, { status: 422 });
      return Response.json({ id: receipt });
    }
    if (url.endsWith(receipt)) return Response.json({ code: "forbidden" }, { status: 403 });
    return Response.json({});
  });
  vi.stubGlobal("fetch", fetcher);
  const router = createDeskRouter(createMemoryHistory({ initialEntries: ["/wasserstoff"] }));
  await router.load();
  render(
    <QueryClientProvider client={new QueryClient()}>
      <RolleProvider>
        <RouterProvider router={router} />
      </RolleProvider>
    </QueryClientProvider>,
  );
  const input = await screen.findByLabelText("Bilanzdatei öffnen");
  const invalid = Uint8Array.of(0x22, 0xff, 0x22);
  fireEvent.change(input, {
    target: { files: [{ size: invalid.length, arrayBuffer: async () => invalid.buffer }] },
  });
  expect(
    await screen.findByText("Speichere die Bilanzdatei als UTF-8 und öffne sie erneut."),
  ).toBeTruthy();
  expect(posted).toBeUndefined();
  const rejected = new TextEncoder().encode('{"helperCauser":"Causer"}');
  fireEvent.change(input, {
    target: { files: [{ size: rejected.length, arrayBuffer: async () => rejected.buffer }] },
  });
  expect(
    await screen.findByText(
      "Ein kumulierter Nullsaldo muss als Helfer eingestuft sein. Bitte den Absender, die Einstufung zu prüfen.",
    ),
  ).toBeTruthy();
  const valid = new TextEncoder().encode(source);
  fireEvent.change(input, {
    target: { files: [{ size: valid.length, arrayBuffer: async () => valid.buffer }] },
  });
  expect(
    await screen.findByText(
      "Dir fehlt die BKV-Berechtigung oder die Meldung gehört zu einem anderen Marktpartner.",
    ),
  ).toBeTruthy();
  expect(posted).toEqual({ document: source });
  expect(router.state.location.search).toMatchObject({ id: receipt });
});
