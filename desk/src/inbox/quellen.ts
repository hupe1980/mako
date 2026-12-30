// The inbox sources, one hook each, as the plan's Heute table assigns them to
// the Rollen. A source reads one typed tool and maps its rows; it is enabled
// only for the Rollen that read it, so a hidden one costs no request.

import { useQuery } from "@tanstack/react-query";
import {
  abrechnungsGrund,
  klaerfallAktion,
  klaerfallHerkunft,
  readingReason,
  readingStatus,
  refusalCode,
  sparte,
  ursacheSatz,
} from "../app/codes";
import { nichtErreichbar } from "../app/dienste";
import { disclosed } from "../app/disclosure";
import { feldOrt, feldRolle } from "../app/feld";
import { freigabeGrund, freigabenAbfrage } from "../app/freigabegrund";
import { type Rolle, useRolle } from "../app/rollen";
import { type Answer, type Hinweis, hinweise, type VorschlagArt, vorschlaege } from "../data/agent";
import { lesen, RestAbgelehnt } from "../data/api/lesen";
import { abgelehntWeil, buchungsart } from "../data/buchung";
import { call, ServiceUnavailable, ToolRefusal } from "../data/mcp";
import { invoiceReviewReason, offeneSchritte } from "../data/rechnung";
import type { BusinessDate, Decimal, Instant } from "../format/brands";
import { formatCount } from "../format/count";
import { formatBusinessDate, formatInstant, vormonat } from "../format/date";
import { formatCent, formatEuro } from "../format/money";
import { katalog } from "../i18n";
import { ANMELDUNG_PIDS } from "./anmeldung";
import type { Eintrag, QuelleId, Stand } from "./model";

/** What each Rolle's Heute reads; every Rolle also reads the agent's Hinweise. */
export const QUELLEN: Record<Rolle, QuelleId[]> = {
  // A 31009 MSB-Rechnung reaches NB, LF and ESA alike (PID-Übersicht 4.0),
  // so each holds its received invoices at an open Prüfschritt.
  netz: [
    "freigaben",
    "klaerfaelle",
    "sperrauftraege",
    "feldauftraege",
    "gehalten",
    "korrekturbedarf",
    "anlagen",
  ],
  lieferant: [
    "anmeldungen",
    "freigaben",
    "klaerfaelle",
    "dispute",
    "gehalten",
    "pruefposten",
    "geparkt",
    "nicht_uebermittelt",
    "abrechnungen",
    "mahnungen",
    "zahlungen",
    "guthaben",
  ],
  messstelle: ["freigaben", "klaerfaelle", "feldauftraege", "ableseauftraege"],
  energieservice: ["freigaben", "klaerfaelle", "gehalten"],
};

/** The sources' words, in the Sprache in force. */
const wort = () => katalog().quellen;

/** A page: what one source shows at most per refresh. */
const SEITE = 50;
/** While Heute is on screen, how often it reads again (refetch pauses in a hidden tab). */
const TAKT = 15_000;

/**
 * A failed read in the Desk's words: the service that did not answer, else the
 * catalogue's sentence for the refusal's code, else that the list was not read.
 */
function fehlerText(error: unknown): string {
  if (error instanceof ServiceUnavailable) return nichtErreichbar(error.service);
  const satz =
    error instanceof RestAbgelehnt
      ? refusalCode(`${error.code}: `).sentence
      : error instanceof ToolRefusal
        ? refusalCode(error.message).sentence
        : null;
  return satz ?? wort().nichtGelesen;
}

const roh = (error: unknown): string => (error instanceof Error ? error.message : String(error));

function stand(
  quelle: QuelleId,
  label: string,
  q: { isPending: boolean; error: unknown },
  eintraege: Eintrag[],
  mehr: boolean,
  gesamt?: number,
): Stand {
  return {
    quelle,
    label,
    eintraege,
    laedt: q.isPending,
    fehler: q.error ? fehlerText(q.error) : null,
    roh: q.error ? roh(q.error) : null,
    mehr,
    gesamt,
  };
}

function useFreigaben(aktiv: boolean): Stand {
  const { rolle } = useRolle();
  const q = useQuery({
    ...freigabenAbfrage(rolle),
    enabled: aktiv,
    refetchInterval: TAKT,
  });
  const eintraege: Eintrag[] = (q.data?.freigaben ?? []).map((f) => ({
    id: `freigabe:${f.id}`,
    quelle: "freigaben",
    titel: f.malo_id ?? wort().prozess(f.process_id),
    namingMalo: f.malo_id,
    kennung: true,
    detail: `PID ${f.pid} · ${f.art === "gehalten" ? wort().antwortFestgehalten : wort().antwortOffen}`,
    grund: freigabeGrund(f.grund),
    frist: f.expires_at,
    seit: f.created_at,
    bezug: [f.process_id, ...(f.malo_id ? [f.malo_id] : [])],
    anker: { freigabe: f.id },
    ziel: { to: "/freigaben", search: { id: f.id } },
    freigabe: f,
  }));
  const { weiter, gesamt } = q.data ?? {};
  return stand("freigaben", wort().freigaben, q, eintraege, Boolean(weiter), gesamt);
}

/**
 * processd's Klärfälle — every message refused, dead-lettered or left past
 * its Frist, grouped by partner and message — the earliest due first. A case reads as its
 * cause in the words of the list that defines it (processd's `bedeutung`, else
 * the catalogue's) and what to do about it; the due date is processd's.
 */
function useKlaerfaelle(aktiv: boolean): Stand {
  const { rolle } = useRolle();
  const q = useQuery({
    queryKey: [rolle, "processd", "list_klaerfaelle"],
    queryFn: () => call("processd", "list_klaerfaelle", { limit: SEITE }),
    enabled: aktiv,
    refetchInterval: TAKT,
  });
  const eintraege: Eintrag[] = (q.data?.klaerfaelle ?? []).map((k) => ({
    id: `klaerfall:${k.id}`,
    quelle: "klaerfaelle",
    titel: k.message_ref,
    kennung: true,
    detail: [
      k.pid ? `PID ${k.pid}` : null,
      k.market_reference?.document !== k.message_ref ? k.market_reference?.document : null,
      k.market_reference?.transaction,
      k.answer_context ? katalog().prozessAnsicht.antwortkontext[k.answer_context] : null,
      k.origins.map(klaerfallHerkunft).join(", "),
      klaerfallAktion(k.aktion),
      k.occurrences > 1 ? wort().mal(formatCount(k.occurrences)) : null,
    ]
      .filter(Boolean)
      .join(" · "),
    grund: ursacheSatz(k),
    frist: k.due_at,
    seit: k.opened_at,
    bezug: k.process_id ? [k.process_id] : [],
    anker: k.process_id ? { process: k.process_id } : null,
    ziel: { to: "/klaerfall/$id", params: { id: k.id } },
  }));
  const { weiter, gesamt } = q.data ?? {};
  return stand("klaerfaelle", wort().klaerfaelle, q, eintraege, Boolean(weiter), gesamt);
}

/**
 * The Lieferant's open Anmeldungen in processd's Frist order; their customers'
 * names come with every other item's, from `useBenannt`.
 */
function useAnmeldungen(aktiv: boolean, nach?: string): Stand {
  const { rolle } = useRolle();
  const q = useQuery({
    queryKey: [rolle, "processd", "list_open_processes", ANMELDUNG_PIDS, nach ?? null],
    queryFn: () =>
      call("processd", "list_open_processes", {
        pids: ANMELDUNG_PIDS,
        limit: SEITE,
        ...(nach && { nach }),
      }),
    staleTime: 0,
    enabled: aktiv,
    refetchInterval: TAKT,
  });
  const eintraege: Eintrag[] = (q.data?.prozesse ?? []).map((p) => {
    const id = p.malo_id ?? p.process_id;
    return {
      id: `prozess:${p.process_id}`,
      quelle: "anmeldungen",
      titel: id,
      namingMalo: p.malo_id,
      kennung: true,
      detail: `PID ${p.pid}`,
      grund: wort().anmeldungWartet,
      frist: p.deadline_at ?? null,
      seit: p.started_at,
      bezug: [p.process_id, ...(p.malo_id ? [p.malo_id] : [])],
      anker: p.malo_id ? { malo: p.malo_id } : { process: p.process_id },
      ziel: { to: "/prozess", search: { key: id, p: p.process_id } },
    };
  });
  return {
    ...stand("anmeldungen", wort().anmeldungen, q, eintraege, Boolean(q.data?.weiter)),
    weiter: q.data?.weiter ?? null,
  };
}

/** Angemeldet in vertragd, but no makod process carries it yet — so no Frist. */
function useNichtUebermittelt(aktiv: boolean): Stand {
  const { rolle } = useRolle();
  const q = useQuery({
    queryKey: [rolle, "vertragd", "list_anmeldungen", "ohne_prozess"],
    queryFn: () => call("vertragd", "list_anmeldungen", { ohne_prozess: true, limit: SEITE }),
    enabled: aktiv,
    refetchInterval: 60_000,
  });
  const eintraege: Eintrag[] = (q.data?.anmeldungen ?? []).map((a) => ({
    id: `anmeldung:${a.customer_id}:${a.malo_id}`,
    quelle: "nicht_uebermittelt",
    titel: a.name ?? a.malo_id,
    namingMalo: a.name ? null : a.malo_id,
    kennung: !a.name,
    detail: `${a.malo_id} · ${sparte(a.sparte)} · ${wort().vertrag(a.vertrags_nr)}`,
    grund: wort().nichtUebermitteltGrund,
    frist: null,
    bezug: [a.malo_id],
    anker: { kunde: a.customer_id },
    ziel: { to: "/kunde/$id", params: { id: a.customer_id } },
  }));
  const gesamt = q.data?.gesamt ?? 0;
  return stand(
    "nicht_uebermittelt",
    wort().nichtUebermittelt,
    q,
    eintraege,
    gesamt > eintraege.length,
    q.data?.gesamt,
  );
}

/** Negative Prüfmitteilungen no corrected Summenzeitreihe has answered yet. */
function useKorrekturbedarf(aktiv: boolean): Stand {
  const { rolle } = useRolle();
  const q = useQuery({
    queryKey: [rolle, "netzbilanzd", "list_korrekturbedarf"],
    queryFn: () => call("netzbilanzd", "list_korrekturbedarf", {}),
    enabled: aktiv,
    refetchInterval: TAKT,
  });
  const eintraege: Eintrag[] = (q.data?.korrekturbedarf ?? []).map((k) => ({
    id: `korrektur:${k.pruefmitteilung_id}`,
    quelle: "korrekturbedarf",
    titel: k.bilanzkreis_id,
    kennung: true,
    detail: `${k.zeitreihentyp} · ${k.bilanzierungsgebiet_id} · ${formatBusinessDate(k.period_from)} – ${formatBusinessDate(k.period_to)}`,
    grund: wort().korrekturGrund,
    frist: null,
    bezug: [k.bilanzkreis_id, k.bilanzierungsgebiet_id],
    anker: null,
    ziel: null,
    naechster: wort().korrekturNaechster(formatInstant(k.version)),
  }));
  return stand("korrekturbedarf", wort().korrekturbedarf, q, eintraege, false);
}

/** Reading orders past their ausfuehrt_bis, the Frist as edmd states it. */
function useAbleseauftraege(aktiv: boolean): Stand {
  const { rolle } = useRolle();
  const q = useQuery({
    queryKey: [rolle, "edmd", "list_overdue_reading_orders"],
    queryFn: () => call("edmd", "list_overdue_reading_orders", { limit: SEITE }),
    enabled: aktiv,
    refetchInterval: TAKT,
  });
  const eintraege: Eintrag[] = (q.data?.auftraege ?? []).map((a) => ({
    id: `ablesung:${a.id}`,
    quelle: "ableseauftraege",
    titel: a.malo_id,
    namingMalo: a.malo_id,
    kennung: true,
    detail: `${wort().faellig(formatBusinessDate(a.ausfuehrt_bis))} · ${readingStatus(a.status)}`,
    grund: a.fehlschlag_grund
      ? `${readingReason(a.anlass)} — ${a.fehlschlag_grund}`
      : wort().stehtAus(readingReason(a.anlass)),
    frist: a.frist,
    bezug: [a.malo_id],
    anker: { malo: a.malo_id },
    ziel: { to: "/prozess", search: { key: a.malo_id } },
  }));
  return stand("ableseauftraege", wort().ableseauftraege, q, eintraege, q.data?.saturated ?? false);
}

/**
 * INVOIC in dispute, due by the Zahlungsziel the invoice stated, each titled
 * by who sent it — every Rechnungssteller of the page named in one marktd
 * read, never one per row.
 */
function useDispute(aktiv: boolean): Stand {
  const { rolle } = useRolle();
  const q = useQuery({
    queryKey: [rolle, "invoicd", "list_disputes"],
    queryFn: () => call("invoicd", "list_disputes", {}),
    enabled: aktiv,
    refetchInterval: TAKT,
  });
  const mpIds = [...new Set((q.data?.disputes ?? []).map((d) => d.sender_mp_id))].sort();
  const namen = useQuery({
    queryKey: [rolle, "marktd", "partner_namen", mpIds],
    queryFn: () => call("marktd", "partner_namen", { mp_ids: mpIds }),
    enabled: aktiv && mpIds.length > 0,
    staleTime: 300_000,
  });
  const name = new Map((namen.data?.partner ?? []).map((p) => [p.mp_id, p.name]));
  const eintraege: Eintrag[] = (q.data?.disputes ?? []).map((d) => ({
    id: `prozess:${d.process_id}`,
    quelle: "dispute",
    titel:
      name.get(d.sender_mp_id) ??
      (d.rechnungsnummer ? wort().rechnung(d.rechnungsnummer) : wort().rechnungImDisput),
    kennung: false,
    detail: [
      name.has(d.sender_mp_id) && d.rechnungsnummer ? wort().rechnung(d.rechnungsnummer) : null,
      d.sender_mp_id,
      `PID ${d.pid}`,
      d.abgesendet ? wort().ablehnungVersandt : wort().ablehnungNichtVersandt,
    ]
      .filter(Boolean)
      .join(" · "),
    grund: d.befunde[0]?.bezeichnung ?? wort().disputGrund,
    frist: d.frist ?? null,
    seit: d.received_at,
    bezug: [d.process_id],
    anker: { disput: d.id },
    ziel: { to: "/prozess", search: { key: d.process_id } },
    disput: d,
  }));
  return stand("dispute", wort().dispute, q, eintraege, q.data?.saturated ?? false);
}

/**
 * INVOIC receipts the Entscheidungsbaum held Offen — a Prüfschritt no record
 * answers, no answer sent — due by the Zahlungsziel, the nearest first as
 * invoicd orders them, each titled by its Rechnungssteller as a dispute is.
 */
function useGehalten(aktiv: boolean): Stand {
  const { rolle } = useRolle();
  const q = useQuery({
    queryKey: [rolle, "invoicd", "list_held_receipts"],
    queryFn: () => call("invoicd", "list_held_receipts", {}),
    enabled: aktiv,
    refetchInterval: TAKT,
  });
  const mpIds = [...new Set((q.data?.gehalten ?? []).map((g) => g.sender_mp_id))].sort();
  const namen = useQuery({
    queryKey: [rolle, "marktd", "partner_namen", mpIds],
    queryFn: () => call("marktd", "partner_namen", { mp_ids: mpIds }),
    enabled: aktiv && mpIds.length > 0,
    staleTime: 300_000,
  });
  const name = new Map((namen.data?.partner ?? []).map((p) => [p.mp_id, p.name]));
  const eintraege: Eintrag[] = (q.data?.gehalten ?? []).map((g) => {
    const schritte = offeneSchritte(g.offen);
    const erster = schritte[0];
    const reason = invoiceReviewReason(g.offen);
    return {
      id: `prozess:${g.process_id}`,
      quelle: "gehalten",
      titel:
        name.get(g.sender_mp_id) ??
        (g.rechnungsnummer ? wort().rechnung(g.rechnungsnummer) : wort().gehalten),
      kennung: false,
      detail: [
        name.has(g.sender_mp_id) && g.rechnungsnummer ? wort().rechnung(g.rechnungsnummer) : null,
        g.sender_mp_id,
        `PID ${g.pid}`,
        g.bestellung_ref ? wort().bestellung(g.bestellung_ref) : null,
      ]
        .filter(Boolean)
        .join(" · "),
      grund: erster
        ? wort().gehaltenGrund(schritte.length, formatCount(schritte.length), erster.detail)
        : reason
          ? katalog().rechnungen[reason]
          : wort().gehaltenOhneSchritt,
      frist: (g.frist as Instant | null) ?? null,
      bezug: [g.process_id],
      anker: null,
      ziel: { to: "/prozess", search: { key: g.process_id } },
      gehalten: g,
    };
  });
  return stand("gehalten", wort().gehalten, q, eintraege, q.data?.saturated ?? false);
}

/** Billing records the risk check held for a person, highest risk first. */
function usePruefposten(aktiv: boolean): Stand {
  const { rolle } = useRolle();
  const q = useQuery({
    queryKey: [rolle, "billingd", "list_review_queue"],
    queryFn: () => call("billingd", "list_review_queue", { limit: SEITE }),
    enabled: aktiv,
    refetchInterval: TAKT,
  });
  const eintraege: Eintrag[] = (q.data?.records ?? []).map((r) => ({
    id: `pruefung:${r.id}`,
    quelle: "pruefposten",
    titel: r.malo_id,
    namingMalo: r.malo_id,
    kennung: true,
    detail: `${r.rechnungsnummer} · ${formatBusinessDate(r.period_from)} – ${formatBusinessDate(r.period_to)} · ${formatEuro(r.total_brutto_eur as Decimal)}`,
    grund:
      r.risk_findings[0]?.message ??
      (r.risk_band === "HELD" ? wort().angehalten : wort().zurPruefung),
    frist: null,
    bezug: [r.malo_id],
    anker: { malo: r.malo_id },
    ziel: null,
    seit: r.created_at,
    pruefposten: r,
  }));
  return stand("pruefposten", wort().pruefposten, q, eintraege, q.data?.saturated ?? false);
}

/**
 * Bookings the ledger refused for good, oldest first — each titled by its
 * MaLo, which `useBenannt` turns into the customer's name.
 */
function useGeparkt(aktiv: boolean): Stand {
  const { rolle } = useRolle();
  const q = useQuery({
    queryKey: [rolle, "accountingd", "list_parked_bookings"],
    queryFn: () => call("accountingd", "list_parked_bookings", { limit: SEITE }),
    enabled: aktiv,
    refetchInterval: TAKT,
  });
  const eintraege: Eintrag[] = (q.data?.buchungen ?? []).map((b) => ({
    id: `buchung:${b.key}`,
    quelle: "geparkt",
    titel: b.malo_id,
    namingMalo: b.malo_id,
    kennung: true,
    detail: [
      b.beleg ? wort().beleg(b.beleg) : null,
      wort().buchungsdatum(formatBusinessDate(b.buchungsdatum)),
      wort().geparktSeit(formatInstant(b.seit)),
    ]
      .filter(Boolean)
      .join(" · "),
    grund: `${buchungsart(b.art)} ${formatCent(b.betrag_ct)} — ${abgelehntWeil(b.code)}`,
    frist: null,
    bezug: [b.malo_id],
    anker: { buchung: b.key },
    ziel: null,
    seit: b.seit,
    geparkt: b,
  }));
  return stand("geparkt", wort().geparkt, q, eintraege, q.data?.saturated ?? false);
}

/**
 * Billing periods billingd owes and has not billed, the earliest due date
 * first as billingd orders them. The due date is a business date and the
 * days left are billingd's count, shown as stated — the Desk computes neither.
 */
function useAbrechnungen(aktiv: boolean): Stand {
  const { rolle } = useRolle();
  const q = useQuery({
    queryKey: [rolle, "billingd", "list_unbilled_periods"],
    queryFn: () => call("billingd", "list_unbilled_periods", { limit: SEITE }),
    enabled: aktiv,
    refetchInterval: TAKT,
  });
  const eintraege: Eintrag[] = (q.data?.periods ?? []).map((p) => ({
    id: `abrechnung:${p.lf_mp_id}:${p.malo_id}:${p.period_from}:${p.period_to}`,
    quelle: "abrechnungen",
    titel: p.malo_id,
    namingMalo: p.malo_id,
    kennung: true,
    detail: [
      `${formatBusinessDate(p.period_from)} – ${formatBusinessDate(p.period_to)}`,
      katalog().billingWatch.issuer(p.lf_mp_id),
      p.final_invoice ? wort().schlussrechnung : null,
      wort().faelligAm(formatBusinessDate(p.due_on)),
      wort().tageOffen(p.days_left, formatCount(Math.abs(p.days_left))),
    ]
      .filter(Boolean)
      .join(" · "),
    grund: abrechnungsGrund(p.reason_code),
    frist: null,
    bezug: [p.malo_id],
    anker: { malo: p.malo_id },
    ziel: { to: "/prozess", search: { key: p.malo_id } },
  }));
  return {
    ...stand("abrechnungen", wort().abrechnungen, q, eintraege, q.data?.saturated ?? false),
    discovery: q.data?.discovery ?? null,
  };
}

/**
 * accountingd's open Mahnfälle — each account's current Mahnstufe, the amount
 * due and the date it is due by, as accountingd states them; the Desk orders
 * nothing and computes no Frist.
 */
function useMahnungen(aktiv: boolean): Stand {
  const { rolle } = useRolle();
  const q = useQuery({
    queryKey: [rolle, "accountingd", "list_dunning"],
    queryFn: () => call("accountingd", "list_dunning", { limit: SEITE }),
    enabled: aktiv,
    refetchInterval: 60_000,
  });
  const eintraege: Eintrag[] = (q.data?.faelle ?? []).map((m) => ({
    id: `mahnung:${m.id}`,
    quelle: "mahnungen",
    titel: m.account_id,
    kennung: true,
    detail: [wort().faelligAm(formatBusinessDate(m.due_date)), formatEuro(m.amount_due_eur)].join(
      " · ",
    ),
    grund: wort().mahnstufe(formatCount(m.stufe)),
    frist: null,
    seit: m.issued_at,
    bezug: [m.account_id],
    anker: null,
    ziel: null,
  }));
  return stand("mahnungen", wort().mahnungen, q, eintraege, q.data?.saturated ?? false);
}

/** Payments no account took, as accountingd lists them; each opens the Zahlungen view. */
function useZahlungen(aktiv: boolean): Stand {
  const { rolle } = useRolle();
  const q = useQuery({
    queryKey: [rolle, "rest", "accountingd", "unmatched"],
    queryFn: () =>
      lesen("accountingd", "/svc/accountingd/api/v1/payments/unmatched", {
        query: { limit: SEITE },
      }),
    enabled: aktiv,
    refetchInterval: 60_000,
  });
  const eintraege: Eintrag[] = (q.data?.payments ?? []).map((z) => ({
    id: `zahlung:${z.payment_id}`,
    quelle: "zahlungen",
    titel: z.reference,
    kennung: false,
    detail: [
      formatEuro(z.amount_eur as Decimal),
      formatBusinessDate(z.value_date as BusinessDate),
      z.iban_masked,
    ]
      .filter(Boolean)
      .join(" · "),
    grund: wort().zahlungOhneKonto,
    frist: null,
    seit: z.received_at as Instant,
    bezug: [],
    anker: null,
    ziel: { to: "/zahlungen" },
  }));
  return stand(
    "zahlungen",
    katalog().zahlungen.zeileZahlungen,
    q,
    eintraege,
    q.data?.saturated ?? false,
  );
}

/** Guthaben past their due date, as accountingd lists them. */
function useGuthaben(aktiv: boolean): Stand {
  const { rolle } = useRolle();
  const q = useQuery({
    queryKey: [rolle, "rest", "accountingd", "credit-payouts"],
    queryFn: () =>
      lesen("accountingd", "/svc/accountingd/api/v1/credit-payouts", {
        query: { overdue: true, limit: SEITE },
      }),
    enabled: aktiv,
    refetchInterval: 60_000,
  });
  const eintraege: Eintrag[] = (q.data?.payouts ?? []).map((g) => ({
    id: `guthaben:${g.payout_id}`,
    quelle: "guthaben",
    titel: g.malo_id,
    namingMalo: g.malo_id,
    kennung: true,
    detail: [
      formatEuro(g.amount_eur as Decimal),
      wort().faelligAm(formatBusinessDate(g.due_on as BusinessDate)),
    ].join(" · "),
    grund: wort().guthabenFaellig(g.rechnungsnummer),
    frist: null,
    bezug: [g.malo_id],
    anker: null,
    ziel: { to: "/zahlungen" },
  }));
  return stand(
    "guthaben",
    katalog().zahlungen.zeileGuthaben,
    q,
    eintraege,
    q.data?.saturated ?? false,
  );
}

/** Orders and Stornierungen a Lieferant waits on an answer to, by the Frist processd states. */
function useSperrauftraege(aktiv: boolean): Stand {
  const { rolle } = useRolle();
  const schritt = (s: "stornierung" | "antwort") => ({
    queryKey: [rolle, "rest", "processd", "sperrauftraege", s, SEITE],
    queryFn: () =>
      lesen("processd", "/svc/processd/api/v1/sperr-orders", {
        query: { schritt: s, limit: SEITE },
      }),
    enabled: aktiv,
    refetchInterval: TAKT,
  });
  const storno = useQuery(schritt("stornierung"));
  const antwort = useQuery(schritt("antwort"));
  const eintraege: Eintrag[] = [
    ...(storno.data?.orders ?? []),
    ...(antwort.data?.orders ?? []),
  ].map((o) => ({
    id: `sperrauftrag:${o.id}`,
    quelle: "sperrauftraege",
    titel: o.malo_id,
    namingMalo: o.malo_id,
    kennung: true,
    detail: `${sparte(o.sparte)} · ${wort().lieferant(o.lf_mp_id)}`,
    grund:
      o.schritt === "stornierung" ? wort().sperrStornierung : wort().sperrAntwort(o.order_type),
    frist: o.schritt_faellig_at ?? null,
    seit: o.created_at,
    bezug: [...(o.process_id ? [o.process_id] : []), o.malo_id],
    anker: null,
    ziel: { to: "/sperrauftraege", search: { id: o.id } },
  }));
  return stand(
    "sperrauftraege",
    wort().sperrauftraege,
    { isPending: storno.isPending || antwort.isPending, error: storno.error ?? antwort.error },
    eintraege,
    Boolean(storno.data?.saturated || antwort.data?.saturated),
  );
}

/** Feldaufträge that wait for a person here: to plan, to report, to clear. */
function useFeldauftraege(aktiv: boolean): Stand {
  const { rolle } = useRolle();
  const q = useQuery({
    queryKey: [rolle, "rest", "processd", "feldauftraege", "zu_tun", SEITE],
    queryFn: () =>
      lesen("processd", "/svc/processd/api/v1/feldauftraege", {
        query: { rolle: feldRolle(rolle), zu_tun: true, limit: SEITE },
      }),
    enabled: aktiv,
    refetchInterval: TAKT,
  });
  const eintraege: Eintrag[] = (q.data?.auftraege ?? []).map((o) => ({
    id: `feldauftrag:${o.id}`,
    quelle: "feldauftraege",
    titel: feldOrt(o.einsatzort).text,
    namingMalo: null,
    kennung: feldOrt(o.einsatzort).kennung,
    detail: `${wort().feldArt[o.art]} · ${sparte(o.sparte)}`,
    grund: o.schritt ? wort().feldSchritt[o.schritt] : wort().feldArt[o.art],
    frist: o.schritt_faellig_at ?? null,
    seit: o.created_at,
    bezug: [o.process_id, o.einsatzort.malo_id].filter((x) => x != null),
    anker: null,
    ziel: { to: "/feldauftraege", search: { id: o.id } },
  }));
  return stand("feldauftraege", wort().feldauftraege, q, eintraege, q.data?.saturated ?? false);
}

/**
 * EEG plants that need a person: no MaStR entry (the payment is reduced),
 * support ending soon, and not settled for last month — einsd's three lists,
 * one source, each plant opening its Anlage page. A list that failed says so
 * under its name; the other two still show.
 */
function useAnlagen(aktiv: boolean): Stand {
  const { rolle } = useRolle();
  const [jahr, monat] = vormonat();
  const ohne = useQuery({
    queryKey: [rolle, "rest", "einsd", "ohne-mastr"],
    queryFn: () =>
      lesen("einsd", "/svc/einsd/api/v1/anlagen/ohne-mastr", { query: { limit: SEITE } }),
    enabled: aktiv,
    refetchInterval: 300_000,
  });
  const ende = useQuery({
    queryKey: [rolle, "rest", "einsd", "foerderung-auslaufend"],
    queryFn: () =>
      lesen("einsd", "/svc/einsd/api/v1/anlagen/foerderung-auslaufend", {
        query: { limit: SEITE },
      }),
    enabled: aktiv,
    refetchInterval: 300_000,
  });
  const offen = useQuery({
    queryKey: [rolle, "rest", "einsd", "unabgerechnet", jahr, monat],
    queryFn: () =>
      lesen("einsd", "/svc/einsd/api/v1/anlagen/unabgerechnet/{year}/{month}", {
        path: { year: jahr, month: monat },
        query: { limit: SEITE },
      }),
    enabled: aktiv,
    refetchInterval: 300_000,
  });
  const k = katalog().anlage;
  const zeile = (tr: string, malo: string, grund: string, art: string): Eintrag => ({
    id: `anlage:${art}:${tr}`,
    quelle: "anlagen",
    titel: tr,
    kennung: true,
    detail: `MaLo ${malo}`,
    grund,
    frist: null,
    bezug: [malo],
    anker: null,
    ziel: { to: "/anlage/$trId", params: { trId: tr } },
  });
  const eintraege: Eintrag[] = [
    ...(ohne.data?.plants ?? []).map((p) => zeile(p.tr_id, p.malo_id, k.ohneMastrGrund, "mastr")),
    ...(ende.data?.plants ?? []).map((p) =>
      zeile(
        p.tr_id,
        p.malo_id,
        k.foerderendeGrund(p.foerderendedatum ? formatBusinessDate(p.foerderendedatum) : ""),
        "ende",
      ),
    ),
    ...(offen.data?.plants ?? []).map((p) =>
      zeile(
        p.tr_id,
        p.malo_id,
        k.unabgerechnetGrund(`${`${monat}`.padStart(2, "0")}/${jahr}`),
        "offen",
      ),
    ),
  ];
  // Three reads, one row: the list that failed is named, and the others count.
  const listen = [
    [k.ohneMastrListe, ohne],
    [k.foerderendeListe, ende],
    [k.unabgerechnetListe, offen],
  ] as const;
  const gescheitert = listen.filter(([, q]) => q.error);
  const s = stand(
    "anlagen",
    k.pruefen,
    { isPending: listen.some(([, q]) => q.isPending), error: null },
    eintraege,
    listen.some(([, q]) => q.data?.weiter),
    gescheitert.length === 0 && listen.every(([, q]) => q.data)
      ? listen.reduce((n, [, q]) => n + (q.data?.gesamt ?? 0), 0)
      : undefined,
  );
  if (gescheitert.length === 0) return s;
  return {
    ...s,
    fehler: gescheitert.map(([name, q]) => `${name}: ${fehlerText(q.error)}`).join(" · "),
    roh: [...new Set(gescheitert.map(([, q]) => roh(q.error)))].join(" · "),
  };
}

/** The agent's open Hinweise, for every Rolle; agentd absent is no failure of Heute. */
export function useHinweise(): { hinweise: Hinweis[]; fehler: string | null } {
  const { rolle } = useRolle();
  const q = useQuery({
    queryKey: [rolle, "agentd", "hinweise"],
    queryFn: hinweise,
    refetchInterval: 60_000,
    retry: false,
  });
  return { hinweise: q.data ?? [], fehler: q.error ? fehlerText(q.error) : null };
}

/** Each kind's waiting proposals, by entry id. */
export type Wartend = Record<VorschlagArt, Map<string, Answer>>;

/**
 * The proposals waiting on the Freigaben, Dispute and geparkte Buchungen on
 * screen, in one read. Polled while one is still being prepared or not yet
 * admitted; quiet once each has its answer. A failure shows no proposal — the
 * decision stands on its own.
 */
export function useVorschlaege(ids: Partial<Record<VorschlagArt, string[]>>): Wartend {
  const { rolle } = useRolle();
  const gefragt = (Object.entries(ids) as [VorschlagArt, string[]][]).filter(
    ([, v]) => v.length > 0,
  );
  const q = useQuery({
    queryKey: [rolle, "agentd", "vorschlaege", gefragt],
    queryFn: () => vorschlaege(ids),
    enabled: gefragt.length > 0,
    retry: false,
    refetchInterval: (query) => {
      const d = query.state.data;
      if (!d) return false;
      const offen = gefragt.some(([art, v]) =>
        v.some((id) => !d[art]?.[id] || d[art]?.[id]?.status === "running"),
      );
      return offen ? 15_000 : false;
    },
  });
  const m: Wartend = { freigabe: new Map(), disput: new Map(), buchung: new Map() };
  for (const art of ["freigabe", "disput", "buchung"] as const)
    for (const [id, a] of Object.entries(q.data?.[art] ?? {})) if (a) m[art].set(id, a);
  return m;
}

/** A Hinweis no item carries is an item of its own, due when it says. */
export function alsEintrag(h: Hinweis): Eintrag {
  const ziel = h.anker.find((a) => a.art !== "process")?.wert ?? h.anker[0]?.wert;
  const malo = h.anker.find((a) => a.art === "malo")?.wert;
  const prozess = h.anker.find((a) => a.art === "process")?.wert;
  return {
    id: `hinweis:${h.task}`,
    quelle: "hinweise",
    titel: h.titel ?? h.skill ?? wort().hinweis,
    kennung: false,
    detail: h.anker.map((a) => a.wert).join(" · "),
    grund: disclosed(h.text),
    frist: (h.faellig as Instant | null) ?? null,
    bezug: h.anker.map((a) => a.wert),
    anker: malo ? { malo } : prozess ? { process: prozess } : null,
    ziel: { to: "/prozess", search: { key: ziel ?? "" } },
  };
}

/**
 * The Lieferant reads a MaLo by its customer: every item still titled by its
 * MaLo-ID can take its name from one vertragd read for the visible page.
 */
export function useBenannt(eintraege: Eintrag[], aktiv: boolean): Eintrag[] {
  const { rolle } = useRolle();
  const malos = [...new Set(eintraege.flatMap((e) => (e.namingMalo ? [e.namingMalo] : [])))].sort();
  const q = useQuery({
    queryKey: [rolle, "vertragd", "kunden_zu_malos", malos],
    queryFn: () => call("vertragd", "kunden_zu_malos", { malos }),
    enabled: aktiv && malos.length > 0,
    staleTime: 60_000,
  });
  const kunde = new Map((q.data?.kunden ?? []).map((k) => [k.malo_id, k]));
  if (kunde.size === 0) return eintraege;
  return eintraege.map((e) => {
    const k = e.namingMalo ? kunde.get(e.namingMalo) : undefined;
    if (!k?.name || (e.anker && "kunde" in e.anker && e.anker.kunde !== k.customer_id)) return e;
    return {
      ...e,
      titel: k.name,
      kennung: false,
      detail: [e.titel, e.detail, k.kunden_nr].filter(Boolean).join(" · "),
      anker: e.anker && !("malo" in e.anker) ? e.anker : { kunde: k.customer_id },
      // Only a generic MaLo lookup can become a customer lookup. A task owns its destination.
      ziel:
        !e.ziel || (e.ziel.to === "/prozess" && !e.ziel.search.p)
          ? { to: "/kunde/$id", params: { id: k.customer_id } }
          : e.ziel,
    };
  });
}

/**
 * Every source of the active Rolle, in the order its table names them — or
 * only those in `nur`, the rest asking nothing.
 */
export function useQuellen(rolle: Rolle, nur?: readonly QuelleId[], nach?: string): Stand[] {
  const liest = new Set(QUELLEN[rolle].filter((q) => !nur || nur.includes(q)));
  const alle = [
    useAnmeldungen(liest.has("anmeldungen"), nach),
    useFreigaben(liest.has("freigaben")),
    useKlaerfaelle(liest.has("klaerfaelle")),
    useNichtUebermittelt(liest.has("nicht_uebermittelt")),
    useKorrekturbedarf(liest.has("korrekturbedarf")),
    useAbleseauftraege(liest.has("ableseauftraege")),
    useDispute(liest.has("dispute")),
    useGehalten(liest.has("gehalten")),
    usePruefposten(liest.has("pruefposten")),
    useGeparkt(liest.has("geparkt")),
    useAbrechnungen(liest.has("abrechnungen")),
    useMahnungen(liest.has("mahnungen")),
    useZahlungen(liest.has("zahlungen")),
    useGuthaben(liest.has("guthaben")),
    useAnlagen(liest.has("anlagen")),
    useSperrauftraege(liest.has("sperrauftraege")),
    useFeldauftraege(liest.has("feldauftraege")),
  ];
  return [...liest].flatMap((id) => alle.filter((s) => s.quelle === id));
}
