import { skipToken, useQuery } from "@tanstack/react-query";
import type { Aktion, Werte } from "../app/aktionen";
import { useRolle } from "../app/rollen";
import type { CodeAuswahl, Freigabe } from "../data/gen/processd";
import { call, type ToolOutput } from "../data/mcp";
import { proben } from "../data/probe";
import { faktenZumCode, faktKoerper } from "../format/fakt";

export type Entscheidungsprobe = ToolOutput<"processd", "rehearse_decision">;

/**
 * processd's rehearsal of the decision the form holds — the command, the body
 * and its hash, or the refusal the decision route would answer with. Asked
 * again whenever the choice changes; nothing is sent.
 */
function useEntscheidungsprobe(
  f: Freigabe | null,
  gewaehlt: "freigeben" | "ablehnen" | null,
  code: string | null,
  codes: CodeAuswahl | null,
  values: Record<string, string>,
  note: string,
) {
  const { rolle } = useRolle();
  const bereit = f !== null && gewaehlt !== null && (!codes || code !== null);
  const facts = faktKoerper(
    faktenZumCode(
      (gewaehlt === "freigeben" ? f?.fakten_freigeben : f?.fakten_ablehnen) ?? [],
      code,
    ),
    values,
  );
  const bemerkung = note.trim() || undefined;
  return useQuery({
    queryKey: [rolle, "processd", "rehearse_decision", f?.id, gewaehlt, code, facts, bemerkung],
    queryFn: f
      ? () =>
          call("processd", "rehearse_decision", {
            id: f.id,
            ...facts,
            ...(bemerkung && { bemerkung }),
            freigeben: gewaehlt === "freigeben",
            ...(codes && code ? { antwort_code: code, antwort_tree: codes.ebd } : {}),
          })
      : skipToken,
    enabled: bereit,
  });
}

/** Render the exact body processd prepared under the active role. */
export function useMarketPreview(p: Entscheidungsprobe | undefined, enabled = true) {
  const { rolle } = useRolle();
  return useQuery({
    queryKey: [rolle, "makod", "probe", p?.marktrolle, p?.command, p?.body_sha256],
    queryFn: () => proben(p?.command ?? "", p?.payload ?? {}, p?.marktrolle ?? undefined),
    enabled: enabled && p?.urteil === "besteht" && Boolean(p.command && p.body_sha256),
    retry: false,
  });
}

/**
 * Whether what taking in `vorschlag` would send can be rendered by the
 * services: processd rehearses the proposed decision and makod renders its
 * message. `ja` also for a decision that sends no message; `nein` where either
 * refuses — then the proposal is never taken in unchanged (M84 SR-035).
 */
export function useDarstellbar(
  f: Freigabe | null,
  vorschlag: { aktion: string; antwortcode: string | null } | null,
): "ja" | "nein" | "offen" {
  const { rolle } = useRolle();
  const freigeben = vorschlag?.aktion === "freigeben";
  const allowed = freigeben
    ? f?.kann_freigeben
    : vorschlag?.aktion === "ablehnen" && f?.kann_ablehnen;
  const codes = freigeben ? (f?.codes_freigeben ?? null) : (f?.codes_ablehnen ?? null);
  const probe = useQuery({
    queryKey: [
      rolle,
      "processd",
      "rehearse_decision",
      f?.id,
      vorschlag?.aktion,
      vorschlag?.antwortcode,
    ],
    queryFn: () =>
      call("processd", "rehearse_decision", {
        id: f?.id ?? "",
        freigeben,
        ...(codes && vorschlag?.antwortcode
          ? { antwort_code: vorschlag.antwortcode, antwort_tree: codes.ebd }
          : {}),
      }),
    enabled: Boolean(allowed),
  });
  const p = probe.data;
  const nachricht = useMarketPreview(p, Boolean(allowed));
  if (!allowed) return "nein";
  if (probe.isError || p?.urteil === "abgelehnt") return "nein";
  if (p?.urteil === "ohne_nachricht") return "ja";
  if (nachricht.isError) return "nein";
  if (nachricht.data) return nachricht.data.urteil === "besteht" ? "ja" : "nein";
  return "offen";
}

/** The form and command palette must send the hash of the same checked choice. */
export function useDecision(f: Freigabe | null, action: Aktion | undefined, values: Werte) {
  const choice = action?.id === "freigeben" || action?.id === "ablehnen" ? action.id : null;
  const probe = useEntscheidungsprobe(
    f,
    choice,
    values.code,
    action?.codes ?? null,
    values.fakten ?? {},
    action?.feld ? values.text : "",
  );
  const preview = useMarketPreview(probe.data);
  const koerper = probe.data?.body_sha256 ?? null;
  const needsWire = action?.fakten?.some((fact) => fact.feld === "nachricht");
  const ready =
    Boolean(action?.bereit(values)) &&
    (!f ||
      (!probe.isFetching &&
        !preview.isFetching &&
        probe.data?.urteil !== "abgelehnt" &&
        preview.data?.urteil !== "abgelehnt" &&
        (!needsWire || (Boolean(koerper) && preview.data?.urteil === "besteht"))));
  return { probe, koerper, ready };
}
