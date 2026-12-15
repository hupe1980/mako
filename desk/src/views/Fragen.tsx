import { useMutation } from "@tanstack/react-query";
import { useRouter } from "@tanstack/react-router";
import { type ReactNode, useEffect, useId, useRef, useState } from "react";
import { Button as AriaButton, Form, Input, TextField } from "react-aria-components";
import { runStatus } from "../app/codes";
import { quelle } from "../app/dienste";
import { disclosure as disclosureSentence } from "../app/disclosure";
import { fragenAnmelden } from "../app/frage";
import { useHold } from "../app/Holds";
import { FRAGEN } from "../app/keys";
import { folgen, offenerLauf } from "../app/laeufe";
import { useRolle } from "../app/rollen";
import {
  AgentAbgelehnt,
  AKTION,
  type Anker,
  type Answer,
  ankerArt,
  type Bilanz,
  fragen,
  schicksal,
  type Vorschlag,
} from "../data/agent";
import { useVerweigert, Verweigert } from "../data/verweigert";
import { Icon } from "../design/Icon";
import type { BusinessDate } from "../format/brands";
import { formatBusinessDate } from "../format/date";
import { useT } from "../i18n";
import { Bewertung } from "./Bewertung";
import { DESK_ASSISTANT, useKatalog, VorschlagBilanz } from "./Bilanz";
import {
  Belege,
  SpurAnsicht,
  StoppKnopf,
  spurStand,
  useLaufStand,
  useOeffnen,
  useStoppTaste,
} from "./Spur";

/**
 * One sentence of an answer, with the read it cites and agentd's check of it —
 * and, from a streamed run, the numbers of the trail's steps it rests on.
 */
export function Satz({ s, belege }: { s: Answer["saetze"][number]; belege?: ReactNode }) {
  const f = useT().fragen;
  return (
    <li className="flex flex-col gap-1.5 py-2 first:pt-0 last:pb-0">
      <p className={`m-0 text-body ${s.quelle ? "text-text" : "text-text-2"}`}>{s.text}</p>
      {s.quelle && (
        <span className="flex flex-wrap items-center gap-2">
          {belege}
          <span className="inline-flex h-5 items-center gap-1 rounded-full border border-ai-border px-2 text-caption text-ai">
            <Icon name="doc" size={11} />
            {quelle(s.quelle)}
          </span>
          {!s.belegt && (
            <span
              title={f.nichtBelegtTitel}
              className="inline-flex h-5 items-center gap-1 rounded-full bg-info-fill px-2 text-caption font-semibold text-info"
            >
              <Icon name="warn" size={11} />
              {f.nichtBelegt}
            </span>
          )}
        </span>
      )}
    </li>
  );
}

/** `anthropic/claude-sonnet-5` → `claude-sonnet-5 · anthropic`. */
function modellName(m: string): string {
  const [anbieter, name] = m.split("/");
  return name ? `${name} · ${anbieter}` : m;
}

/**
 * What the run is reading, each read ticked off once it answered — read off
 * the answer where agentd's stream of steps cannot be.
 */
export function Lesen({ schritte }: { schritte: Answer["schritte"] }) {
  const f = useT().fragen;
  if (schritte.length === 0) {
    return (
      <p role="status" className="m-0 mt-4 flex items-center gap-2 text-body text-text-2">
        <span className="inline-block size-2 animate-pulse rounded-full bg-ai" aria-hidden="true" />
        {f.ueberlegt}
      </p>
    );
  }
  return (
    <ul role="status" aria-label={f.liest} className="m-0 mt-4 flex list-none flex-col gap-1.5 p-0">
      {schritte.map((s, i) => (
        // biome-ignore lint/suspicious/noArrayIndexKey: a run's reads only append, so a position names one read for good
        <li key={i} className="flex items-center gap-2 text-body text-text-2">
          {s.fertig ? (
            <Icon name="check" size={14} className="text-ai" />
          ) : (
            <span
              className="inline-block size-2 animate-pulse rounded-full bg-ai"
              aria-hidden="true"
            />
          )}
          <span className={s.fertig ? "" : "text-text"}>
            {s.fertig ? f.gelesen(quelle(s.quelle)) : f.liestGerade(quelle(s.quelle))}
          </span>
        </li>
      ))}
    </ul>
  );
}

/**
 * The assistant's proposal for a Freigabe, a Disput or a geparkte Buchung:
 * what to do, the code, finding or date it rests on, and the one sentence why,
 * checked like any other — with one line of how its proposals fared.
 * „Übernehmen" fills the decision form and sends nothing; „Verwerfen" hides it
 * and, once its hold ends, says so beside the run — a routine decision, taken
 * back with „Rückgängig".
 */
export function VorschlagKarte({
  v,
  run,
  onUebernehmen,
  onVerwerfen,
  disclosure,
  hinweis,
  befund,
  bilanz,
}: {
  v: Vorschlag;
  run: string;
  /** Absent where the proposal leaves nothing to fill in. */
  onUebernehmen?: ((v: Vorschlag, run: string) => void) | undefined;
  /** Told when the person sets the proposal aside (`true`) and takes that back (`false`). */
  onVerwerfen?: ((verworfen: boolean) => void) | undefined;
  /** agentd's disclosure, where the card stands outside the answer that carries it. */
  disclosure?: string;
  /** What taking it in would mean, where there is nothing to take in. */
  hinweis?: string | undefined;
  /**
   * The finding a Disput's proposal rests on, as the Rechnungseingang names it
   * in German; the proposal itself carries only the finding's identifier.
   */
  befund?: string | undefined;
  /** The assistant's record for the card's last line; read from the catalog when absent. */
  bilanz?: Bilanz | null | undefined;
}) {
  const f = useT().fragen;
  const [weg, setWeg] = useState(false);
  const hold = useHold();
  if (weg) return null;
  return (
    <div className="mt-3 rounded-[12px] border border-ai bg-surface p-3">
      {disclosure && (
        <p className="m-0 mb-1 text-caption font-semibold text-ai">
          {disclosureSentence(disclosure)}
        </p>
      )}
      <p className="m-0 flex flex-wrap items-center gap-2 text-caption font-semibold text-ai">
        <Icon name="sparkle" size={12} />
        {f.vorschlag}
        <span className="text-text">
          {AKTION[v.aktion]}
          {v.antwortcode && <span className="ml-1">{v.antwortcode}</span>}
          {v.aktion === "neu_buchen" && v.buchungsdatum && (
            <span className="ml-1">
              {f.am(formatBusinessDate(v.buchungsdatum as BusinessDate))}
            </span>
          )}
        </span>
        {befund && (
          <span className="font-normal text-text-2">
            {f.wegen} <span className="text-text">{befund}</span>
          </span>
        )}
      </p>
      <p className="m-0 mt-1 text-body text-text">{v.begruendung}</p>
      {hinweis && <p className="m-0 mt-1 text-caption text-text-2">{hinweis}</p>}
      <div className="mt-2 flex flex-wrap items-center gap-2">
        {v.quelle && (
          <span className="inline-flex h-5 items-center gap-1 rounded-full border border-ai-border px-2 text-caption text-ai">
            <Icon name="doc" size={11} />
            {quelle(v.quelle)}
          </span>
        )}
        {!v.belegt && (
          <span className="inline-flex h-5 items-center gap-1 rounded-full bg-info-fill px-2 text-caption font-semibold text-info">
            <Icon name="warn" size={11} />
            {f.nichtBelegt}
          </span>
        )}
        <span className="flex-1" />
        <AriaButton
          onPress={() => {
            setWeg(true);
            onVerwerfen?.(true);
            hold(
              `vorschlag/${run}`,
              f.verworfen,
              // What became of a proposal is the assistant's quality signal;
              // a lost one costs nothing the person sees.
              ({ keepalive }) => schicksal(run, "dismissed", keepalive),
              () => {
                setWeg(false);
                onVerwerfen?.(false);
              },
            );
          }}
          className="focus-ring h-7 rounded-full px-3 text-body text-text-2 data-[hovered]:bg-fill data-[hovered]:text-text"
        >
          {f.verwerfen}
        </AriaButton>
        {onUebernehmen && (
          <AriaButton
            onPress={() => onUebernehmen(v, run)}
            aria-keyshortcuts="U"
            className="focus-ring inline-flex h-7 items-center gap-2 rounded-control bg-fill px-3 text-body text-text data-[hovered]:bg-fill-strong"
          >
            {f.uebernehmen}
            <kbd aria-hidden className="font-sans text-caption opacity-80">
              U
            </kbd>
          </AriaButton>
        )}
      </div>
      <VorschlagBilanz bilanz={bilanz} />
    </div>
  );
}

/**
 * Fragen: ask the assistant about the Anker on screen. Each read the run
 * makes arrives as a line of the trail while it reads, Send turns into Stop
 * (Esc too), and the answer comes sentence by sentence, each with the steps it
 * rests on and the service read it cites; a sentence whose figures that read
 * does not carry is marked — agentd checked it, the Desk only shows the
 * verdict. Leaving mid-answer keeps the run going as a pill in the top bar,
 * and coming back picks it up.
 */
export function Fragen({
  anker,
  onVorschlag,
}: {
  anker: Anker;
  /** Where a proposal goes when the person takes it — the decision form. */
  onVorschlag?: (v: Vorschlag, run: string) => void;
}) {
  const t = useT();
  const f = t.fragen;
  const disclosureId = useId();
  const { rolle } = useRolle();
  const router = useRouter({ warn: false }) as ReturnType<typeof useRouter> | undefined;
  const ankerKey = JSON.stringify(anker);
  // A run this view left behind unread is picked up again.
  const [run, setRun] = useState<string | undefined>(() => offenerLauf(ankerKey, rolle)?.run);
  const [frage, setFrage] = useState(() => offenerLauf(ankerKey, rolle)?.frage ?? "");
  const feld = useRef<HTMLInputElement>(null);
  // The catalog names the model that answers, and a catalog that cannot be
  // read means agentd is absent: then Fragen is not offered at all.
  const skill = useKatalog();
  const modell = skill.data?.find((f) => f.name === DESK_ASSISTANT)?.modell;
  useEffect(() => {
    const onKey = (e: KeyboardEvent) => {
      if (!FRAGEN.match?.(e)) return;
      e.preventDefault();
      feld.current?.focus();
    };
    window.addEventListener("keydown", onKey);
    return () => window.removeEventListener("keydown", onKey);
  }, []);
  const verweigert = useVerweigert({ dienst: "agentd", aktion: "fragen" });
  const kind = ankerArt(anker);
  const start = useMutation({
    mutationFn: (q: string) => fragen(q, anker),
    onSuccess: (id, q) => {
      folgen(id, {
        frage: q,
        anker: ankerKey,
        rolle,
        zurueck: router?.state.location.href ?? `${location.pathname}${location.search}`,
        pille: true,
      });
      setRun(id);
    },
  });
  const stand = useLaufStand(run);
  const { lauf, live } = stand;
  useStoppTaste(run, live);
  const [oeffnen, aufSchritt] = useOeffnen();
  const ask = (q: string) => {
    if (!q.trim()) return;
    setFrage(q);
    setRun(undefined);
    start.mutate(q.trim());
  };
  // ⌘K can ask too: the palette offers it while this panel is on screen.
  const askRef = useRef(ask);
  askRef.current = ask;
  useEffect(() => fragenAnmelden((q) => askRef.current(q)), []);
  if (skill.isError) return null;
  if (verweigert) {
    return (
      <section
        aria-label={f.titel}
        className="flex items-center gap-2 border-l-2 border-ai py-1 pl-4 text-body text-text-2"
      >
        <Icon name="sparkle" size={16} className="shrink-0 text-ai" />
        {f.nichtErlaubt(verweigert)}
      </section>
    );
  }
  const fehler = start.error ?? stand.fehler;
  const antwortDa = stand.antwort;
  const schritte = lauf?.schritte ?? [];

  return (
    <section aria-label={f.titel} className="border-l-2 border-ai py-1 pl-4">
      <Form
        onSubmit={(e) => {
          e.preventDefault();
          if (!live) ask(frage);
        }}
        className="flex items-center gap-2"
      >
        <Icon name="sparkle" size={16} className="shrink-0 text-ai" />
        <TextField
          aria-label={f.feld}
          aria-describedby={disclosureId}
          value={frage}
          onChange={setFrage}
          className="flex-1"
        >
          <Input
            ref={feld}
            placeholder={f.platzhalter}
            className="h-9 w-full rounded-control border border-separator bg-surface px-3 text-body text-text outline-none placeholder:text-text-2 focus:ring-2 focus:ring-ai-border"
          />
        </TextField>
        {live && run ? (
          <StoppKnopf lauf={lauf} run={run} />
        ) : (
          <AriaButton
            type="submit"
            isDisabled={!frage.trim() || start.isPending}
            className="morph focus-ring h-9 rounded-control bg-fill px-3 text-body text-text data-[hovered]:bg-fill-strong data-[disabled]:opacity-40"
          >
            {f.senden}
          </AriaButton>
        )}
      </Form>

      <p id={disclosureId} className="m-0 mt-2 pl-6 text-caption text-text-2">
        {f.antwortetMit(modell ? modellName(modell) : undefined)}
      </p>
      {lauf?.stoppFehler && (
        <p className="m-0 mt-2 pl-6 text-caption text-critical">
          {f.nichtStoppbar(lauf.stoppFehler)}
        </p>
      )}

      {!run && !start.isPending && (
        <div className="mt-3 flex flex-wrap gap-2">
          {Object.values(f.vorschlaege[kind]).map((v) => (
            <AriaButton
              key={v}
              onPress={() => ask(v)}
              className="focus-ring h-7 rounded-full border border-ai-border bg-surface px-3 text-body text-text data-[hovered]:bg-fill"
            >
              {v}
            </AriaButton>
          ))}
        </div>
      )}

      {stand.gestreamt ? (
        <SpurAnsicht schritte={schritte} stand={spurStand(stand)} oeffnen={oeffnen} />
      ) : (
        (start.isPending || (run && live)) && <Lesen schritte={stand.gelesen} />
      )}

      {fehler && !(fehler instanceof Verweigert) && (
        <p className="m-0 mt-4 text-body text-critical">
          {fehler instanceof AgentAbgelehnt ? f.nichtAngenommen(fehler.message) : f.nichtErreichbar}
        </p>
      )}

      {antwortDa && (
        <div className="mt-4">
          <p className="m-0 mb-2 text-caption font-semibold text-ai">
            {disclosureSentence(antwortDa.disclosure)}
          </p>
          {antwortDa.status === "succeeded" ? (
            <>
              <ul aria-label={f.antwort} className="m-0 list-none divide-y divide-ai-border p-0">
                {antwortDa.saetze.map((s) => (
                  <Satz
                    key={s.text}
                    s={s}
                    belege={<Belege satz={s} schritte={schritte} onOeffnen={aufSchritt} />}
                  />
                ))}
              </ul>
              {antwortDa.vorschlag && onVorschlag && (
                <VorschlagKarte
                  v={antwortDa.vorschlag}
                  run={antwortDa.run}
                  onUebernehmen={onVorschlag}
                />
              )}
              {!stand.gestreamt && antwortDa.schritte.length > 0 && (
                <p className="m-0 mt-3 text-caption text-text-2">
                  {f.gelesen(
                    [...new Set(antwortDa.schritte.map((s) => quelle(s.quelle)))].join(", "),
                  )}
                </p>
              )}
              <div className="mt-3">
                <Bewertung run={antwortDa.run} initial={antwortDa.hilfreich} />
              </div>
            </>
          ) : (
            <div className="flex flex-wrap items-center gap-3">
              <p className="m-0 text-body text-text-2">
                {f.keineAntwort(runStatus(antwortDa.status))}
              </p>
              <AriaButton
                onPress={() => ask(frage)}
                className="focus-ring h-7 rounded-full border border-ai-border bg-surface px-3 text-body text-text data-[hovered]:bg-fill"
              >
                {f.nochmal}
              </AriaButton>
            </div>
          )}
        </div>
      )}
    </section>
  );
}
