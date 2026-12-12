import { QueryClient, QueryClientProvider } from "@tanstack/react-query";
import { createMemoryHistory, RouterProvider } from "@tanstack/react-router";
import { cleanup, fireEvent, render, screen } from "@testing-library/react";
import { afterEach, expect, it, vi } from "vitest";
import fixture from "../../fixtures/format-impact.json";
import { RolleProvider } from "../app/rollen";
import { createDeskRouter } from "../app/router";

async function open(answer: () => Response) {
  localStorage.setItem("mako-desk.rolle", "netz");
  vi.stubGlobal(
    "fetch",
    vi.fn(async (url: string) => {
      if (url.endsWith("/api/v1/format-candidates/fv20270401/impact")) return answer();
      if (url === "/config.json") return Response.json({});
      return Response.json({ result: { content: [], structuredContent: {} } });
    }),
  );
  const router = createDeskRouter(createMemoryHistory({ initialEntries: ["/formatwechsel"] }));
  await router.load();
  render(
    <QueryClientProvider
      client={new QueryClient({ defaultOptions: { queries: { retry: false } } })}
    >
      <RolleProvider>
        <RouterProvider router={router} />
      </RolleProvider>
    </QueryClientProvider>,
  );
  fireEvent.change(await screen.findByLabelText("Konsultationsfassung"), {
    target: { value: "fv20270401" },
  });
  fireEvent.click(screen.getByRole("button", { name: "Vergleichen" }));
}

afterEach(() => {
  cleanup();
  vi.unstubAllGlobals();
  localStorage.clear();
});

it("keeps two findings on one message and shows unread inputs", async () => {
  await open(() => Response.json(fixture));
  expect(await screen.findByText("AHB-55001-00008-NAD-3055-CODE")).toBeTruthy();
  expect(screen.getByText("AHB-55001-00009-NAD-3055-CODE")).toBeTruthy();
  expect(screen.getAllByRole("article")).toHaveLength(1);
  expect(screen.getByText("Betroffene Nachrichten").nextElementSibling?.textContent).toBe("1");
  expect(screen.getByText("Neue Regelbefunde").nextElementSibling?.textContent).toBe("2");
  expect(screen.getByText("Nicht lesbare Dateien")).toBeTruthy();
});

it("keeps an empty sample unassessed", async () => {
  await open(() =>
    Response.json({
      ...fixture,
      revalidated: 0,
      affected_messages: 0,
      refusals: [],
      not_read: {},
      not_revalidated: {},
      message_types_not_covered: {},
    }),
  );
  expect(
    await screen.findByText("Keine Nachricht geprüft. Die Auswirkung bleibt offen."),
  ).toBeTruthy();
});

it.each([
  [403, "forbidden", "Dir fehlt die Berechtigung für diesen Vergleich."],
  [
    503,
    "format_impact_not_configured",
    "Für diesen Vergleich sind Kandidaten und Nachrichtenarchiv noch nicht eingerichtet.",
  ],
])("reports the service refusal %s", async (status, code, message) => {
  await open(() => Response.json({ code }, { status: Number(status) }));
  expect((await screen.findByRole("alert")).textContent).toBe(message);
  expect(screen.queryByText("Betroffene Nachrichten")).toBeNull();
});
