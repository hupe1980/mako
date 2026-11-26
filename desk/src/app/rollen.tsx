// One Desk, worn one Rolle at a time. The Rolle decides the accent,
// the sidebar and its Heute sources; switching clears cached business data, so no row of one Rolle can render under another.

import { useQueryClient } from "@tanstack/react-query";
import { createContext, type ReactNode, useCallback, useContext, useEffect, useState } from "react";
import { flushSync } from "react-dom";
import { katalog } from "../i18n";
import { ROLLE } from "./keys";

export type Rolle = "netz" | "lieferant" | "messstelle" | "energieservice";

interface RolleInfo {
  /** The Rolle's name in the Sprache in force, from the catalogue. */
  readonly label: string;
  marktrolle: string;
  key: string;
  home: "/heute" | "/kunden" | "/prozess";
}

/** A Rolle whose `label` is read from the catalogue each time it is shown. */
function rolle(id: Rolle, marktrolle: string, key: string): RolleInfo {
  return {
    get label() {
      return katalog().rollenNamen[id];
    },
    marktrolle,
    key,
    home: "/heute",
  };
}

/** Each Rolle starts from its Anker; `home` is where the Desk opens for it. */
export const ROLLEN: Record<Rolle, RolleInfo> = {
  netz: rolle("netz", "NB", "1"),
  lieferant: rolle("lieferant", "LF", "2"),
  messstelle: rolle("messstelle", "MSB", "3"),
  energieservice: rolle("energieservice", "ESA", "4"),
};

/** The recorded Marktrolle, named in the active catalogue where the Desk knows it. */
export function rollenName(marktrolle: string): string {
  return (
    Object.values(ROLLEN).find((r) => r.marktrolle === marktrolle.toUpperCase())?.label ??
    marktrolle
  );
}

const ORDER: Rolle[] = ["netz", "lieferant", "messstelle", "energieservice"];

/**
 * The Rollen this person may wear: those their sign-in names, where it names
 * any (the demo persona's `mako_roles`); every Rolle otherwise. What each
 * Rolle shows is still the service's Cedar answer — this only keeps the Desk
 * from offering a Rolle the person cannot act in.
 */
export function heldRollen(marktrollen?: readonly string[]): Rolle[] {
  if (!marktrollen) return ORDER;
  const held = ORDER.filter((r) => marktrollen.includes(ROLLEN[r].marktrolle));
  return held.length > 0 ? held : ORDER;
}

const STORE = "mako-desk.rolle";

function remembered(held: Rolle[]): Rolle {
  try {
    const r = localStorage.getItem(STORE) as Rolle | null;
    if (r && held.includes(r)) return r;
  } catch {
    // storage blocked: fall back to the first Rolle
  }
  return held[0] ?? "netz";
}

interface RolleState {
  rolle: Rolle;
  held: Rolle[];
  wear: (r: Rolle) => void;
}

const Ctx = createContext<RolleState | null>(null);

export function RolleProvider({
  children,
  held: gegeben,
}: {
  children: ReactNode;
  held?: Rolle[];
}) {
  const queries = useQueryClient();
  const held = gegeben ?? ORDER;
  const [gewaehlt, setRolle] = useState<Rolle>(() => remembered(held));
  // Another persona may not hold the Rolle the last one wore.
  const rolle = held.includes(gewaehlt) ? gewaehlt : (held[0] ?? "netz");

  useEffect(() => {
    document.documentElement.dataset.rolle = rolle;
  }, [rolle]);

  const wear = useCallback(
    (next: Rolle) => {
      if (next === rolle || !held.includes(next)) return;
      const apply = () => {
        queries.removeQueries({ predicate: (q) => q.queryKey[0] !== "laufzeit" });
        queries.getMutationCache().clear();
        flushSync(() => setRolle(next));
      };
      if (document.startViewTransition) document.startViewTransition(apply);
      else apply();
      try {
        localStorage.setItem(STORE, next);
      } catch {
        // storage blocked: the choice lasts for this tab
      }
    },
    [rolle, held, queries],
  );

  useEffect(() => {
    if (held.length < 2) return;
    const onKey = (e: KeyboardEvent) => {
      if (!ROLLE.match?.(e)) return;
      const match = held.find((r) => ROLLEN[r].key === e.key);
      if (match) {
        e.preventDefault();
        wear(match);
      }
    };
    window.addEventListener("keydown", onKey);
    return () => window.removeEventListener("keydown", onKey);
  }, [held, wear]);

  return <Ctx.Provider value={{ rolle, held, wear }}>{children}</Ctx.Provider>;
}

export function useRolle(): RolleState {
  const state = useContext(Ctx);
  if (!state) throw new Error("useRolle outside RolleProvider");
  return state;
}
