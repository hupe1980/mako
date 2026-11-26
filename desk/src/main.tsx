import "./design/tokens.css";
import { QueryClient, QueryClientProvider } from "@tanstack/react-query";
import { RouterProvider } from "@tanstack/react-router";
import { type ReactNode, StrictMode } from "react";
import { createRoot } from "react-dom/client";
import { applyRememberedAppearance } from "./app/appearance";
import { runtimeConfig } from "./app/laufzeit";
import { usePersona } from "./app/persona";
import { heldRollen, RolleProvider } from "./app/rollen";
import { router } from "./app/router";
import { applyRememberedSprache } from "./i18n";

applyRememberedAppearance();

const queries = new QueryClient({
  defaultOptions: {
    queries: { retry: false, staleTime: 10_000, refetchOnWindowFocus: true },
  },
});

const root = document.getElementById("root");
if (!root) throw new Error("index.html has no #root");

/** The Rollen the signed-in persona holds — every Rolle outside the demo. */
function Rollen({ children }: { children: ReactNode }) {
  const { aktiv } = usePersona();
  return <RolleProvider held={heldRollen(aktiv?.rollen)}>{children}</RolleProvider>;
}

const mount = root;
// Resolve the active persona before a bookmarked record starts its first role-scoped read.
void Promise.all([applyRememberedSprache(), queries.ensureQueryData(runtimeConfig)]).then(() =>
  createRoot(mount).render(
    <StrictMode>
      <QueryClientProvider client={queries}>
        <Rollen>
          <RouterProvider router={router} />
        </Rollen>
      </QueryClientProvider>
    </StrictMode>,
  ),
);
