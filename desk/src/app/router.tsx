import {
  createRootRoute,
  createRoute,
  createRouter,
  Navigate,
  type RouterHistory,
} from "@tanstack/react-router";
import { lazy, type ReactNode } from "react";
import { inboxPage } from "../format/count";

const ZustellungenView = lazy(() =>
  import("../views/Zustellungen").then((m) => ({ default: m.ZustellungenView })),
);

const AnlageView = lazy(() => import("../views/Anlage").then((m) => ({ default: m.AnlageView })));

const ZahlungenView = lazy(() =>
  import("../views/Zahlungen").then((m) => ({ default: m.ZahlungenView })),
);

const FeldauftraegeView = lazy(() =>
  import("../views/Feldauftraege").then((m) => ({ default: m.FeldauftraegeView })),
);
const SperrauftraegeView = lazy(() =>
  import("../views/Sperrauftraege").then((m) => ({ default: m.SperrauftraegeView })),
);

const KlaerfallView = lazy(() =>
  import("../views/Klaerfall").then((m) => ({ default: m.KlaerfallView })),
);

const KlaerfaelleView = lazy(() =>
  import("../views/Klaerfaelle").then((m) => ({ default: m.KlaerfaelleView })),
);

const LokationView = lazy(() =>
  import("../views/Lokation").then((m) => ({ default: m.LokationView })),
);

const GegenparteienView = lazy(() =>
  import("../views/Gegenpartei").then((m) => ({ default: m.GegenparteienView })),
);

const GegenparteiView = lazy(() =>
  import("../views/Gegenpartei").then((m) => ({ default: m.GegenparteiView })),
);

const NachrechnenView = lazy(() =>
  import("../views/Nachrechnen").then((m) => ({ default: m.NachrechnenView })),
);

const FreigabenView = lazy(() =>
  import("../views/FreigabenListe").then((m) => ({ default: m.FreigabenView })),
);

const UeberblickView = lazy(() =>
  import("../views/Ueberblick").then((m) => ({ default: m.UeberblickView })),
);
const ProzessView = lazy(() =>
  import("../views/Prozess").then((m) => ({ default: m.ProzessView })),
);
const KundenView = lazy(() => import("../views/Kunden").then((m) => ({ default: m.KundenView })));
const KundeView = lazy(() => import("../views/Kunde").then((m) => ({ default: m.KundeView })));
const FristenView = lazy(() =>
  import("../views/Fristen").then((m) => ({ default: m.FristenView })),
);
const ShadowReviewView = lazy(() =>
  import("../views/ShadowReview").then((m) => ({ default: m.ShadowReviewView })),
);
const EinrichtungView = lazy(() =>
  import("../views/Einrichtung").then((m) => ({ default: m.EinrichtungView })),
);
const DeadLettersView = lazy(() =>
  import("../views/DeadLetters").then((m) => ({ default: m.DeadLettersView })),
);
const AssistentView = lazy(() =>
  import("../views/Assistent").then((m) => ({ default: m.AssistentView })),
);

import { Page } from "../design/Page";
import { useT } from "../i18n";
import {
  FELDSCHRITTE,
  type Feldschritt,
  QUELLE_IDS,
  type QuelleId,
  SCHRITTE,
  type Schritt,
} from "../inbox/model";
import { HeuteView } from "../views/Heute";
import { ROLLEN, useRolle } from "./rollen";
import { Shell } from "./Shell";

/** The search params `namen`, each kept where the address states a text for it. */
const texte =
  <N extends string>(...namen: N[]) =>
  (search: Record<string, unknown>): { [K in N]?: string } => {
    const s: { [K in N]?: string } = {};
    for (const n of namen) {
      const v = search[n];
      if (typeof v === "string" && v.trim()) s[n] = v.trim();
    }
    return s;
  };

const root = createRootRoute({ component: Shell });

function Home() {
  const { rolle } = useRolle();
  return <Navigate to={ROLLEN[rolle].home} replace />;
}

const index = createRoute({
  getParentRoute: () => root,
  path: "/",
  component: Home,
});

const prozess = createRoute({
  getParentRoute: () => root,
  path: "/prozess",
  validateSearch: (search: Record<string, unknown>): { key?: string; p?: string } => ({
    ...(typeof search.key === "string" && search.key.trim() ? { key: search.key.trim() } : {}),
    ...(typeof search.p === "string" && search.p ? { p: search.p } : {}),
  }),
  component: ProzessView,
});

const heute = createRoute({
  getParentRoute: () => root,
  path: "/heute",
  validateSearch: (
    search: Record<string, unknown>,
  ): { quelle?: QuelleId; seite?: number; nach?: string } => {
    const quelle =
      typeof search.quelle === "string" && (QUELLE_IDS as readonly string[]).includes(search.quelle)
        ? (search.quelle as QuelleId)
        : undefined;
    if (quelle === "anmeldungen") {
      return {
        quelle,
        ...(typeof search.nach === "string" && search.nach && { nach: search.nach }),
      };
    }
    const seite = inboxPage(search.seite);
    return { ...(quelle && { quelle }), ...(seite && { seite }) };
  },
  component: HeuteView,
});

function SupplierRecord({ children }: { children: ReactNode }) {
  const { rolle } = useRolle();
  const t = useT();
  return rolle === "lieferant" ? (
    children
  ) : (
    <Page width="reading" title={t.kundenAnsicht.titel}>
      <p>{t.kundenAnsicht.role}</p>
    </Page>
  );
}

const kunden = createRoute({
  getParentRoute: () => root,
  path: "/kunden",
  validateSearch: (search: Record<string, unknown>): { q?: string } =>
    typeof search.q === "string" && search.q.trim() ? { q: search.q } : {},
  component: () => (
    <SupplierRecord>
      <KundenView />
    </SupplierRecord>
  ),
});

const kunde = createRoute({
  getParentRoute: () => root,
  path: "/kunde/$id",
  component: () => (
    <SupplierRecord>
      <KundeView />
    </SupplierRecord>
  ),
});

const ueberblick = createRoute({
  getParentRoute: () => root,
  path: "/ueberblick",
  component: UeberblickView,
});

const assistent = createRoute({
  getParentRoute: () => root,
  path: "/assistent",
  component: AssistentView,
});

const freigaben = createRoute({
  getParentRoute: () => root,
  path: "/freigaben",
  validateSearch: texte("id", "nach", "malo"),
  component: FreigabenView,
});

const fristen = createRoute({
  getParentRoute: () => root,
  path: "/fristen",
  validateSearch: (search: Record<string, unknown>): { id?: string } =>
    typeof search.id === "string" && search.id ? { id: search.id } : {},
  component: FristenView,
});

const sperrauftraege = createRoute({
  getParentRoute: () => root,
  path: "/sperrauftraege",
  validateSearch: (search: Record<string, unknown>): { id?: string; schritt?: Schritt } => ({
    ...(typeof search.id === "string" && search.id ? { id: search.id } : {}),
    ...(SCHRITTE.includes(search.schritt as Schritt) ? { schritt: search.schritt as Schritt } : {}),
  }),
  component: SperrauftraegeView,
});

const feldauftraege = createRoute({
  getParentRoute: () => root,
  path: "/feldauftraege",
  validateSearch: (search: Record<string, unknown>): { id?: string; schritt?: Feldschritt } => ({
    ...(typeof search.id === "string" && search.id ? { id: search.id } : {}),
    ...(FELDSCHRITTE.includes(search.schritt as Feldschritt)
      ? { schritt: search.schritt as Feldschritt }
      : {}),
  }),
  component: FeldauftraegeView,
});

const hydrogen = createRoute({
  getParentRoute: () => root,
  path: "/wasserstoff",
  validateSearch: (q: Record<string, unknown>): { id?: string } =>
    typeof q.id === "string" ? { id: q.id } : {},
  component: lazy(() =>
    import("../views/HydrogenBalance").then((m) => ({ default: m.HydrogenBalanceView })),
  ),
});

const formatImpact = createRoute({
  getParentRoute: () => root,
  path: "/formatwechsel",
  component: lazy(() =>
    import("../views/FormatImpact").then((m) => ({ default: m.FormatImpactView })),
  ),
});

const shadowReview = createRoute({
  getParentRoute: () => root,
  path: "/schattenbetrieb",
  validateSearch: (search: Record<string, unknown>): { id?: string } =>
    typeof search.id === "string" && search.id ? { id: search.id } : {},
  component: ShadowReviewView,
});
const einrichtung = createRoute({
  getParentRoute: () => root,
  path: "/einrichtung",
  component: EinrichtungView,
});

const zustellungenRoute = createRoute({
  getParentRoute: () => root,
  path: "/zustellungen",
  // The view checks the service against the ones it serves.
  validateSearch: (search: Record<string, unknown>): { dienst?: string } =>
    typeof search.dienst === "string" && search.dienst ? { dienst: search.dienst } : {},
  component: ZustellungenView,
});

const anlage = createRoute({
  getParentRoute: () => root,
  path: "/anlage/$trId",
  component: AnlageView,
});

const zahlungen = createRoute({
  getParentRoute: () => root,
  path: "/zahlungen",
  component: ZahlungenView,
});

const klaerfall = createRoute({
  getParentRoute: () => root,
  path: "/klaerfall/$id",
  component: KlaerfallView,
});

const klaerfaelle = createRoute({
  getParentRoute: () => root,
  path: "/klaerfaelle",
  validateSearch: texte("partner", "ursache", "nach"),
  component: KlaerfaelleView,
});

const lokation = createRoute({
  getParentRoute: () => root,
  path: "/lokation/$id",
  validateSearch: (search: Record<string, unknown>): { knoten?: string } =>
    typeof search.knoten === "string" && search.knoten ? { knoten: search.knoten } : {},
  component: LokationView,
});

const gegenparteien = createRoute({
  getParentRoute: () => root,
  path: "/gegenparteien",
  component: GegenparteienView,
});

const gegenpartei = createRoute({
  getParentRoute: () => root,
  path: "/gegenpartei/$mpId/$rolle",
  component: GegenparteiView,
});

const rechnung = createRoute({
  getParentRoute: () => root,
  path: "/rechnung/$id",
  component: NachrechnenView,
});

const deadLetters = createRoute({
  getParentRoute: () => root,
  path: "/dead-letters",
  component: DeadLettersView,
});

// The gallery is a development page: production builds never import it.
const Gallery = lazy(() => import("../gallery/Gallery").then((m) => ({ default: m.Gallery })));

const gallery = createRoute({
  getParentRoute: () => root,
  path: "/dev/gallery",
  validateSearch: (q: Record<string, unknown>): { kontrast?: "mehr" } =>
    q.kontrast === "mehr" ? { kontrast: "mehr" } : {},
  component: Gallery,
});

// Search params stay strings. The router's default parses them as JSON, which
// turns `?key=51238696012` into a number and a Vorgangsnummer `0042…` into 42 —
// an identifier in this domain is never a number.
const parseSearch = (search: string) =>
  Object.fromEntries(new URLSearchParams(search)) as Record<string, string>;
const stringifySearch = (search: Record<string, unknown>) => {
  const params = new URLSearchParams(
    Object.entries(search).flatMap(([k, v]) => (v === undefined ? [] : [[k, String(v)]])),
  ).toString();
  return params ? `?${params}` : "";
};

const routeTree = root.addChildren(
  import.meta.env.DEV
    ? [
        index,
        ueberblick,
        freigaben,
        fristen,
        sperrauftraege,
        feldauftraege,
        deadLetters,
        rechnung,
        gegenpartei,
        gegenparteien,
        lokation,
        klaerfall,
        klaerfaelle,
        zahlungen,
        anlage,
        zustellungenRoute,
        heute,
        prozess,
        kunden,
        kunde,
        assistent,
        einrichtung,
        shadowReview,
        formatImpact,
        hydrogen,
        gallery,
      ]
    : [
        index,
        ueberblick,
        freigaben,
        fristen,
        sperrauftraege,
        feldauftraege,
        deadLetters,
        rechnung,
        gegenpartei,
        gegenparteien,
        lokation,
        klaerfall,
        klaerfaelle,
        zahlungen,
        anlage,
        zustellungenRoute,
        heute,
        prozess,
        kunden,
        kunde,
        assistent,
        einrichtung,
        shadowReview,
        formatImpact,
        hydrogen,
      ],
);

/** A Desk router — the app makes one; each test makes its own. */
export function createDeskRouter(history?: RouterHistory) {
  return createRouter({
    parseSearch,
    stringifySearch,
    routeTree,
    defaultPreload: "intent",
    ...(history ? { history } : {}),
  });
}

export const router = createDeskRouter();

declare module "@tanstack/react-router" {
  interface Register {
    router: typeof router;
  }
}
