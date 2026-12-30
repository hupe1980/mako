import type { IconName } from "../design/Icon";
import type { Katalog } from "../i18n";
import type { Rolle } from "./rollen";

interface Destination {
  to:
    | "/wasserstoff"
    | "/heute"
    | "/freigaben"
    | "/ueberblick"
    | "/fristen"
    | "/sperrauftraege"
    | "/feldauftraege"
    | "/kunden"
    | "/prozess"
    | "/gegenparteien"
    | "/assistent"
    | "/zustellungen"
    | "/schattenbetrieb"
    | "/formatwechsel"
    | "/einrichtung"
    | "/dev/gallery";
  label: string;
  icon: IconName;
  detailPrefix?: string;
}

/** Shared by the sidebar, its mobile sheet and command search. */
export function navigation(
  t: Katalog,
  role: Rolle,
  shadowReview: boolean,
  hydrogenBalances = false,
) {
  const work: Destination[] = [
    { to: "/heute", label: t.shell.heute, icon: "tray" },
    { to: "/freigaben", label: t.shell.freigaben, icon: "check" },
    { to: "/ueberblick", label: t.shell.ueberblick, icon: "bars" },
  ];
  if (role === "netz")
    work.push({ to: "/sperrauftraege", label: t.quellen.sperrauftraege, icon: "lock" });
  if (role === "netz" || role === "messstelle")
    work.push({ to: "/feldauftraege", label: t.quellen.feldauftraege, icon: "clock" });
  const lookup: Destination[] = [];
  if (role === "lieferant")
    lookup.push({ to: "/kunden", detailPrefix: "/kunde/", label: t.shell.kunden, icon: "person" });
  lookup.push(
    { to: "/prozess", label: t.shell.prozesse, icon: "flow" },
    {
      to: "/gegenparteien",
      detailPrefix: "/gegenpartei/",
      label: t.gegenpartei.liste,
      icon: "person",
    },
  );
  const system: Destination[] = [
    { to: "/assistent", label: t.shell.assistent, icon: "sparkle" },
    { to: "/zustellungen", label: t.zustellungen.titel, icon: "download" },
  ];
  if (hydrogenBalances)
    lookup.push({ to: "/wasserstoff", label: t.shell.wasserstoff, icon: "bars" });
  if (shadowReview && role === "netz")
    system.push({ to: "/schattenbetrieb", label: t.shell.schattenbetrieb, icon: "flow" });
  system.push({ to: "/formatwechsel", label: t.shell.formatwechsel, icon: "flow" });
  system.push({ to: "/einrichtung", label: t.einrichtung.nav, icon: "tune" });
  if (import.meta.env.DEV)
    system.push({ to: "/dev/gallery", label: t.shell.gallery, icon: "grid" });
  return [
    { title: t.shell.groupWork, items: work },
    { title: t.shell.groupLookUp, items: lookup },
    { title: t.shell.groupSystem, items: system },
  ];
}
