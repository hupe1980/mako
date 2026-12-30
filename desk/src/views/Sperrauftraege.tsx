import { keepPreviousData, useQuery } from "@tanstack/react-query";
import { Link, useNavigate, useSearch } from "@tanstack/react-router";
import { sparte } from "../app/codes";
import { nichtErreichbar } from "../app/dienste";
import { useRolle } from "../app/rollen";
import { lesen, RestAbgelehnt } from "../data/api/lesen";
import type { ProcessdSperrOrderDetail, ProcessdSperrOrderRow } from "../data/api/schema";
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
import { SourceChip } from "../design/SourceChip";
import { Status, type StatusTon } from "../design/Status";
import { formatCount } from "../format/count";
import { formatBusinessDate, formatInstant } from "../format/date";
import { eintrag, useT, useWorte } from "../i18n";
import { SPERRAUFTRAEGE } from "../i18n/ansichten/sperrauftraege";
import { SCHRITTE } from "../inbox/model";
import { SperrSchritte } from "./SperrSchritte";

/** A page of the queue, as processd orders it. */
const SEITE = 100;

const TON: Record<ProcessdSperrOrderRow["status"], StatusTon> = {
  pending: "info",
  rejected: "neutral",
  executed: "done",
  failed: "critical",
  cancelled: "neutral",
};

/** What there is to do on the order, or what became of it. */
function useAufgabe() {
  const t = useT();
  const w = useWorte(SPERRAUFTRAEGE);
  return (o: ProcessdSperrOrderRow): string => {
    switch (o.schritt) {
      case "stornierung":
        return t.quellen.sperrStornierung;
      case "antwort":
        return t.quellen.sperrAntwort(o.order_type);
      case "ausfuehrung":
        return w.titel.ausfuehrung(o.order_type);
      case "bericht":
        return w.titel.bericht;
      default:
        return w.titel.zu(o.order_type, eintrag(w.status, o.status));
    }
  };
}

/** When the Lieferant wants it done, and what speaks against that date. */
function Termin({ o }: { o: ProcessdSperrOrderDetail }) {
  const t = useT();
  const w = useWorte(SPERRAUFTRAEGE).termin;
  const offen = o.status === "pending";
  return (
    <Abschnitt titel={w.titel}>
      <p className="m-0 text-body text-text">
        {o.ausfuehrung_um
          ? w.fest(t.zeit.uhr(formatInstant(o.ausfuehrung_um)))
          : o.ausfuehrung_am
            ? w.fest(formatBusinessDate(o.ausfuehrung_am))
            : o.fruehestens_am
              ? w.frueh(formatBusinessDate(o.fruehestens_am))
              : w.unverzueglich}
      </p>
      {o.arbeitszeit && (
        <p className="m-0 text-body text-text-2">
          {o.arbeitszeit === "auch_ausserhalb" ? w.auchAusserhalb : w.innerhalb}
        </p>
      )}
      {offen && o.vorlauffrist_eingehalten === false && o.vorlauffrist_spaetester_ut && (
        <p className="m-0 flex items-start gap-1.5 text-body text-critical">
          <Icon name="warn" size={14} className="mt-0.5 shrink-0" />
          {w.zuSpaet(formatBusinessDate(o.vorlauffrist_spaetester_ut))}
        </p>
      )}
      {offen && o.msb_fenster && !o.msb_fenster.eingehalten && (
        <p className="m-0 flex items-start gap-1.5 text-body text-text-2">
          <Icon name="info" size={14} className="mt-0.5 shrink-0" />
          {w.msb(formatBusinessDate(o.msb_fenster.fruehester_sperrtermin))}
        </p>
      )}
    </Abschnitt>
  );
}

function Treffpunkt({ o }: { o: ProcessdSperrOrderDetail }) {
  const w = useWorte(SPERRAUFTRAEGE).ort;
  const zeilen = [
    o.treffpunkt_strasse,
    [o.treffpunkt_land, o.treffpunkt_plz, o.treffpunkt_ort].filter(Boolean).join(" "),
    o.treffpunkt_hinweis,
  ].filter(Boolean);
  return (
    <Abschnitt titel={w.titel}>
      {zeilen.length ? (
        <address className="text-body text-text not-italic">
          {zeilen.map((z) => (
            <span key={z} className="block">
              {z}
            </span>
          ))}
        </address>
      ) : (
        <p className="m-0 text-body text-text-2">{w.keiner}</p>
      )}
    </Abschnitt>
  );
}

function Detail({ o }: { o: ProcessdSperrOrderDetail }) {
  const w = useWorte(SPERRAUFTRAEGE);
  const aufgabe = useAufgabe();
  return (
    <article className="flex flex-col gap-5 px-6 pt-6 pb-8">
      <header className="flex flex-col gap-2">
        <h2 className="m-0 text-title2 font-semibold">{aufgabe(o)}</h2>
        <p className="m-0 flex flex-wrap items-center gap-x-3 gap-y-1 text-body text-text-2">
          <span>
            {o.malo_id} · {w.art[o.order_type]} · {sparte(o.sparte)}
          </span>
          {o.schritt ? (
            o.schritt_faellig_at && <FristUhr due={o.schritt_faellig_at} />
          ) : (
            <Status ton={TON[o.status]}>{eintrag(w.status, o.status)}</Status>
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
      {o.conflict && (
        <Notice tone="failure" title={w.konflikt}>
          {w.konfliktText}
        </Notice>
      )}
      {o.schritt === "bericht" && o.iftsta_last_error && (
        <Notice tone="failure" title={w.haengt} raw={o.iftsta_last_error}>
          {w.haengtText}
        </Notice>
      )}
      <Termin o={o} />
      <Treffpunkt o={o} />
      {o.hinweis && (
        <Abschnitt titel={w.hinweis}>
          <p className="measure m-0 text-body whitespace-pre-line text-text">{o.hinweis}</p>
        </Abschnitt>
      )}
      <SperrSchritte o={o} />
    </article>
  );
}

function Angaben({ o }: { o: ProcessdSperrOrderDetail }) {
  const t = useT();
  const w = useWorte(SPERRAUFTRAEGE);
  const f = w.feld;
  const grund = o.fail_reason ?? o.letzter_versuch_grund;
  return (
    <AngabenListe>
      <Angabe name={f.malo}>{o.malo_id}</Angabe>
      <Angabe name={f.sparte}>{sparte(o.sparte)}</Angabe>
      <Angabe name={f.lieferant}>{o.lf_mp_id}</Angabe>
      <Angabe name={f.eingang}>{t.zeit.uhr(formatInstant(o.created_at))}</Angabe>
      <Angabe name={f.antwort}>
        {o.antwortcode && (
          <span className="flex flex-wrap items-center gap-2">
            {o.antwortcode}
            <SourceChip quelle={{ dokument: o.antwort_codeliste }} />
          </span>
        )}
      </Angabe>
      <Angabe name={f.storno}>{o.storno_code}</Angabe>
      <Angabe name={f.faellig}>
        {o.ausfuehrung_faellig_am && formatBusinessDate(o.ausfuehrung_faellig_am)}
      </Angabe>
      <Angabe name={f.besuche}>{o.sperrversuche > 0 && formatCount(o.sperrversuche)}</Angabe>
      <Angabe name={f.letzter}>
        {o.letzter_versuch_am && t.zeit.uhr(formatInstant(o.letzter_versuch_am))}
      </Angabe>
      <Angabe name={f.grund}>{grund}</Angabe>
      <Angabe name={f.wer}>{o.responsible && eintrag(w.bericht.responsible, o.responsible)}</Angabe>
      <Angabe name={f.ausgefuehrt}>
        {o.executed_at && t.zeit.uhr(formatInstant(o.executed_at))}
      </Angabe>
      <Angabe name={f.notiz}>{o.execution_note}</Angabe>
      <Angabe name={f.rueckmeldung}>
        {o.iftsta_faellig_am &&
          !o.iftsta_dispatched_at &&
          o.process_id &&
          formatBusinessDate(o.iftsta_faellig_am)}
      </Angabe>
      <Angabe name={f.uebermittelt}>
        {o.iftsta_dispatched_at && t.zeit.uhr(formatInstant(o.iftsta_dispatched_at))}
      </Angabe>
      <Angabe name={f.referenz}>{o.external_ref}</Angabe>
    </AngabenListe>
  );
}

/**
 * Sperraufträge: every Sperr- and Entsperrauftrag of the grid in the order
 * processd states, what is due first on top. The selected order shows its
 * date, its Treffpunkt and the one thing it waits for.
 */
export function SperrauftraegeView() {
  const t = useT();
  const w = useWorte(SPERRAUFTRAEGE);
  const { rolle } = useRolle();
  const { id, schritt } = useSearch({ from: "/sperrauftraege" });
  const navigate = useNavigate({ from: "/sperrauftraege" });
  const aufgabe = useAufgabe();
  const netz = rolle === "netz";
  const q = useQuery({
    queryKey: [rolle, "rest", "processd", "sperrauftraege", schritt ?? null, SEITE],
    queryFn: () =>
      lesen("processd", "/svc/processd/api/v1/sperr-orders", {
        query: { ...(schritt && { schritt }), limit: SEITE },
      }),
    enabled: netz,
    placeholderData: keepPreviousData,
    refetchInterval: 30_000,
  });
  const auftrag = useQuery({
    queryKey: [rolle, "rest", "processd", "sperrauftrag", id],
    queryFn: () =>
      lesen("processd", "/svc/processd/api/v1/sperr-orders/{id}", { path: { id: id ?? "" } }),
    enabled: netz && id !== undefined,
    refetchInterval: 30_000,
  });
  const titel = t.quellen.sperrauftraege;
  if (!netz)
    return (
      <Page width="reading" title={titel}>
        <p className="m-0 text-body text-text-2">{w.nurNetz}</p>
      </Page>
    );

  const zeilen = q.data?.orders ?? [];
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
      wahl={[{ id: "alle", text: w.alle }, ...SCHRITTE.map((s) => ({ id: s, text: w.schritt[s] }))]}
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

  const o = auftrag.data;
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
      liste={zeilen.map((z) => (
        <ListRow
          key={z.id}
          id={z.id}
          textValue={`${z.malo_id} ${aufgabe(z)}`}
          title={z.malo_id}
          subtitle={`${aufgabe(z)} · ${sparte(z.sparte)}`}
          trailing={z.schritt_faellig_at && <FristUhr due={z.schritt_faellig_at} compact />}
        />
      ))}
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
          </div>
        )
      }
      angaben={o ? <Angaben o={o} /> : null}
    />
  );
}

function Fehler({ error }: { error: Error }) {
  const w = useWorte(SPERRAUFTRAEGE);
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
