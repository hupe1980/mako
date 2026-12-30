import { keepPreviousData, useQuery } from "@tanstack/react-query";
import { Link, useNavigate, useSearch } from "@tanstack/react-router";
import { sparte } from "../app/codes";
import { nichtErreichbar } from "../app/dienste";
import { feldOrt, feldRolle } from "../app/feld";
import { useRolle } from "../app/rollen";
import { lesen, RestAbgelehnt } from "../data/api/lesen";
import type { ProcessdFeldauftrag, ProcessdSparte } from "../data/api/schema";
import type { Angaben, Ergebnis, Zaehler } from "../data/feldauftrag";
import { ServiceUnavailable } from "../data/mcp";
import { Umschalter } from "../design/Auswahl";
import { Button } from "../design/Button";
import { FristUhr } from "../design/FristUhr";
import { Icon } from "../design/Icon";
import { Abschnitt, Angabe, AngabenListe, ListDetail } from "../design/ListDetail";
import { ListRow } from "../design/ListRow";
import { Page } from "../design/Page";
import { EmptyState, Notice, Panel } from "../design/Panel";
import { Skeleton } from "../design/Skeleton";
import { Status, type StatusTon } from "../design/Status";
import { formatCount } from "../format/count";
import {
  berlinTag,
  formatBerlinTime,
  formatBusinessDate,
  formatInstant,
  formatInstantDay,
} from "../format/date";
import { formatDecimal } from "../format/money";
import { useT, useWorte } from "../i18n";
import { FELDAUFTRAEGE } from "../i18n/ansichten/feldauftraege";
import { FELDSCHRITTE } from "../inbox/model";
import { FeldSchritte } from "./FeldSchritte";

/** A page of the orders, as processd orders them. */
const SEITE = 100;

const TON: Record<ProcessdFeldauftrag["status"], StatusTon> = {
  angelegt: "info",
  vergeben: "info",
  terminiert: "info",
  erledigt: "done",
  gescheitert: "critical",
  storniert: "neutral",
};

/** What the order waits for, or what became of it. */
function useAufgabe() {
  const t = useT();
  const w = useWorte(FELDAUFTRAEGE);
  return (o: ProcessdFeldauftrag): string =>
    o.schritt ? t.quellen.feldSchritt[o.schritt] : w.status[o.status];
}

function Wann({ o }: { o: ProcessdFeldauftrag }) {
  const t = useT();
  const w = useWorte(FELDAUFTRAEGE).wann;
  const { fruehestens_am: von, spaetestens_am: bis, letzter_arbeitstag: letzter } = o.fenster;
  const tag = formatBusinessDate;
  return (
    <Abschnitt titel={w.titel}>
      {o.termin && (
        <p className="m-0 text-body text-text">
          {berlinTag(o.termin.von) === berlinTag(o.termin.bis)
            ? w.termin(
                formatInstantDay(o.termin.von),
                formatBerlinTime(o.termin.von),
                formatBerlinTime(o.termin.bis),
              )
            : w.terminMehrtaegig(
                t.zeit.uhr(formatInstant(o.termin.von)),
                t.zeit.uhr(formatInstant(o.termin.bis)),
              )}
        </p>
      )}
      {(von || bis || !o.termin) && (
        <p className={`m-0 text-body ${o.termin ? "text-text-2" : "text-text"}`}>
          {von && bis
            ? w.zwischen(tag(von), tag(bis))
            : von
              ? w.ab(tag(von))
              : bis
                ? w.bis(tag(bis))
                : w.offen}
        </p>
      )}
      {!o.abgeschlossen_at && !o.termin && bis && letzter !== bis && (
        <p className="m-0 flex items-start gap-1.5 text-body text-text-2">
          <Icon name="info" size={14} className="mt-0.5 shrink-0" />
          {letzter ? w.letzter(tag(letzter)) : w.keinArbeitstag}
        </p>
      )}
    </Abschnitt>
  );
}

function Wo({ o }: { o: ProcessdFeldauftrag }) {
  const w = useWorte(FELDAUFTRAEGE).wo;
  const { strasse, plz, ort, geraetenummer, zugang } = o.einsatzort;
  const zeilen = [strasse, [plz, ort].filter(Boolean).join(" ")].filter(Boolean);
  return (
    <Abschnitt titel={w.titel}>
      <address className="text-body text-text not-italic">
        {(zeilen.length > 0 ? zeilen : [feldOrt(o.einsatzort).text]).map((z) => (
          <span key={z} className="block break-words">
            {z}
          </span>
        ))}
      </address>
      {geraetenummer && <p className="m-0 text-body text-text-2">{w.zaehler(geraetenummer)}</p>}
      {zugang && <p className="measure m-0 text-body text-text">{w.zugang(zugang)}</p>}
    </Abschnitt>
  );
}

function Detail({ o }: { o: ProcessdFeldauftrag }) {
  const t = useT();
  const w = useWorte(FELDAUFTRAEGE);
  const aufgabe = useAufgabe();
  // The service checked both against the schema of the order's kind.
  const ergebnis = (o.ergebnis_nach_storno ?? o.ergebnis) as Ergebnis | null | undefined;
  return (
    <article className="flex flex-col gap-5 px-6 pt-6 pb-8">
      <header className="flex flex-col gap-2">
        <h2 className="m-0 text-title2 font-semibold">{aufgabe(o)}</h2>
        <p className="m-0 flex flex-wrap items-center gap-x-3 gap-y-1 text-body text-text-2">
          <span>
            {t.quellen.feldArt[o.art]} · {sparte(o.sparte)}
          </span>
          {o.schritt_faellig_at ? (
            <FristUhr due={o.schritt_faellig_at} />
          ) : (
            <Status ton={TON[o.status]}>{w.status[o.status]}</Status>
          )}
        </p>
        {o.process_id && (
          <Link
            to="/prozess"
            search={{ key: o.process_id }}
            className="inline-flex w-fit items-center gap-1 rounded-item text-body text-accent no-underline hover:underline"
          >
            {w.prozess}
            <Icon name="chevron" size={14} />
          </Link>
        )}
      </header>
      {o.meldung === "abgewiesen" && (
        <Notice
          tone="failure"
          title={w.abgewiesen}
          {...(o.meldung_fehler && { raw: o.meldung_fehler })}
        >
          {w.abgewiesenText}
        </Notice>
      )}
      {o.ergebnis_nach_storno && (
        <Notice tone="failure" title={w.nachStorno}>
          {w.nachStornoText}
        </Notice>
      )}
      <Abschnitt titel={w.auftrag.titel}>
        {o.beschreibung && (
          <p className="measure m-0 text-body whitespace-pre-line text-text">{o.beschreibung}</p>
        )}
        {o.produkte.map((p) => (
          <p key={p.code} className="m-0 text-body text-text">
            <span lang="de">{p.bezeichnung ?? p.code}</span>
            {p.bezeichnung && <span className="text-text-2"> · {p.code}</span>}
          </p>
        ))}
        {!o.beschreibung && o.produkte.length === 0 && (
          <p className="m-0 text-body text-text-2">{w.auftrag.keine}</p>
        )}
      </Abschnitt>
      <Wann o={o} />
      <Wo o={o} />
      {ergebnis && (
        <Abschnitt titel={w.ergebnis}>
          <Gemeldet e={ergebnis} sparte={o.sparte} />
        </Abschnitt>
      )}
      <FeldSchritte o={o} />
    </article>
  );
}

/** A result as it was reported, whatever kind of work it closes. */
function Gemeldet({ e, sparte: s }: { e: Ergebnis; sparte: ProcessdSparte }) {
  const w = useWorte(FELDAUFTRAEGE);
  const f = w.feld;
  const a = (e.ausgang === "erledigt" ? e.angaben : {}) as Partial<
    Angaben["zaehlerwechsel"] &
      Angaben["imsys_einbau"] &
      Angaben["inbetriebsetzung"] &
      Angaben["technikaenderung"]
  >;
  const zaehler = (z: Zaehler | undefined) =>
    z && (
      <>
        <span className="block">{z.geraetenummer}</span>
        {z.zaehlerstaende.map((r) => (
          <span key={r.obis} className="block text-text-2 tabular-nums">
            {r.obis} · {formatDecimal(r.stand)} {w.einheit[s]}
          </span>
        ))}
      </>
    );
  return (
    <AngabenListe>
      <Angabe name={f.besuch}>{formatBusinessDate(e.besuch_am)}</Angabe>
      <Angabe name={f.grund}>{e.ausgang === "gescheitert" && w.melden.gruende[e.grund]}</Angabe>
      <Angabe name={f.ausgebaut}>{zaehler(a.ausgebaut)}</Angabe>
      <Angabe name={f.eingebaut}>{zaehler(a.eingebaut)}</Angabe>
      <Angabe name={f.smgw}>{a.smgw_id}</Angabe>
      <Angabe name={f.erreichbar}>
        {a.gateway_erreichbar !== undefined && (a.gateway_erreichbar ? w.melden.ja : w.melden.nein)}
      </Angabe>
      <Angabe name={f.inBetrieb}>
        {a.in_betrieb_seit && formatBusinessDate(a.in_betrieb_seit)}
      </Angabe>
      <Angabe name={f.ausgefuehrt}>{a.ausgefuehrt}</Angabe>
      <Angabe name={f.geraete}>{a.geraetenummern?.join(", ")}</Angabe>
      <Angabe name={f.bemerkung}>{e.bemerkung}</Angabe>
      <Angabe name={f.bericht}>{e.bericht}</Angabe>
    </AngabenListe>
  );
}

function AuftragsAngaben({ o }: { o: ProcessdFeldauftrag }) {
  const t = useT();
  const w = useWorte(FELDAUFTRAEGE);
  const f = w.feld;
  return (
    <AngabenListe>
      <Angabe name={f.malo}>{o.einsatzort.malo_id}</Angabe>
      <Angabe name={f.melo}>{o.einsatzort.melo_id}</Angabe>
      <Angabe name={f.sparte}>{sparte(o.sparte)}</Angabe>
      <Angabe name={f.status}>{w.status[o.status]}</Angabe>
      <Angabe name={f.eingang}>{t.zeit.uhr(formatInstant(o.created_at))}</Angabe>
      <Angabe name={f.auftraggeber}>{o.partner_mp_id}</Angabe>
      <Angabe name={f.auftragsreferenz}>{o.auftragsreferenz}</Angabe>
      <Angabe name={f.quelle}>{o.fenster.quelle}</Angabe>
      <Angabe name={f.referenz}>{o.external_ref}</Angabe>
      <Angabe name={f.meldung}>{w.meldung[o.meldung]}</Angabe>
      <Angabe name={f.abschluss}>
        {o.abgeschlossen_at && t.zeit.uhr(formatInstant(o.abgeschlossen_at))}
      </Angabe>
      <Angabe name={f.storno}>{o.storno_grund}</Angabe>
    </AngabenListe>
  );
}

/**
 * Feldaufträge: every visit the Rolle owes, what is due first on top. The
 * selected order shows what to do, when and where, and takes its plan and its
 * result.
 */
export function FeldauftraegeView() {
  const t = useT();
  const w = useWorte(FELDAUFTRAEGE);
  const { rolle } = useRolle();
  const { id, schritt } = useSearch({ from: "/feldauftraege" });
  const navigate = useNavigate({ from: "/feldauftraege" });
  const aufgabe = useAufgabe();
  const hat = rolle === "netz" || rolle === "messstelle";
  const q = useQuery({
    queryKey: [rolle, "rest", "processd", "feldauftraege", schritt ?? null, SEITE],
    queryFn: () =>
      lesen("processd", "/svc/processd/api/v1/feldauftraege", {
        query: { rolle: feldRolle(rolle), ...(schritt && { schritt }), limit: SEITE },
      }),
    enabled: hat,
    placeholderData: keepPreviousData,
    refetchInterval: 30_000,
  });
  const auftrag = useQuery({
    queryKey: [rolle, "rest", "processd", "feldauftrag", id],
    queryFn: () =>
      lesen("processd", "/svc/processd/api/v1/feldauftraege/{id}", { path: { id: id ?? "" } }),
    enabled: hat && id !== undefined,
    refetchInterval: 30_000,
  });
  const titel = t.quellen.feldauftraege;
  if (!hat)
    return (
      <Page width="reading" title={titel}>
        <p className="m-0 text-body text-text-2">{w.andereRolle}</p>
      </Page>
    );

  const zeilen = q.data?.auftraege ?? [];
  const filter = (
    <Umschalter
      label={w.filter}
      value={schritt ?? "alle"}
      onChange={(s) =>
        navigate({
          search: { ...(id && { id }), ...(s !== "alle" && { schritt: s }) },
          replace: true,
        })
      }
      wahl={[
        { id: "alle", text: w.alle },
        ...FELDSCHRITTE.map((s) => ({ id: s, text: w.schritt[s] })),
      ]}
    />
  );

  if (zeilen.length === 0 && !id) {
    return (
      <Page width="reading" title={titel} subtitle={w.untertitel}>
        {(schritt || q.data) && filter}
        {q.isPending && <Skeleton className="h-24" />}
        {q.isError && <Fehler error={q.error} />}
        {q.data && (
          <Panel>
            <EmptyState title={schritt ? w.leerFilter : w.leer} glyph="check" />
          </Panel>
        )}
      </Page>
    );
  }

  // The caller may hold both Rollen; this view shows the active one's orders.
  const o = auftrag.data?.rolle === feldRolle(rolle) ? auftrag.data : undefined;
  return (
    <ListDetail
      label={w.liste}
      kopf={
        <div className="flex flex-col gap-3">
          <h1 className="m-0 text-title2 font-semibold">{titel}</h1>
          {filter}
          {q.isError && <Fehler error={q.error} />}
        </div>
      }
      initiallyOpen={id !== undefined}
      selected={id ?? null}
      onSelect={(next) =>
        navigate({ search: { id: next, ...(schritt && { schritt }) }, replace: true })
      }
      liste={zeilen.map((z) => {
        const ort = feldOrt(z.einsatzort).text;
        return (
          <ListRow
            key={z.id}
            id={z.id}
            textValue={`${ort} ${aufgabe(z)}`}
            title={ort}
            subtitle={`${aufgabe(z)} · ${t.quellen.feldArt[z.art]}`}
            trailing={z.schritt_faellig_at && <FristUhr due={z.schritt_faellig_at} compact />}
          />
        );
      })}
      fuss={
        <>
          {q.data && zeilen.length === 0 && (
            <p className="m-0 px-5 py-3 text-body text-text-2">{w.leerFilter}</p>
          )}
          {q.data?.saturated && (
            <p className="m-0 border-t border-separator px-5 py-3 text-body text-text-2">
              {w.mehr(formatCount(zeilen.length))}
            </p>
          )}
        </>
      }
      detail={
        id === undefined ? null : o ? (
          <Detail key={o.id} o={o} />
        ) : (
          <div className="p-6">
            {auftrag.isPending && <Skeleton className="h-40" />}
            {auftrag.isError && (
              <div className="flex flex-col items-start gap-3">
                <Fehler error={auftrag.error} />
                <Button onPress={() => void auftrag.refetch()}>{w.nochmal}</Button>
              </div>
            )}
            {auftrag.data && <Notice tone="failure" title={w.nichtGefunden} />}
          </div>
        )
      }
      angaben={o ? <AuftragsAngaben o={o} /> : null}
    />
  );
}

function Fehler({ error }: { error: Error }) {
  const w = useWorte(FELDAUFTRAEGE);
  return (
    <Notice
      tone="failure"
      title={
        error instanceof ServiceUnavailable
          ? nichtErreichbar("processd")
          : error instanceof RestAbgelehnt && error.status === 404
            ? w.nichtGefunden
            : w.nichtGeladen
      }
      raw={error.message}
    />
  );
}
