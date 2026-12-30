import { type ReactNode, useState } from "react";
import type { ProcessdAntwortOption, ProcessdSperrOrderDetail } from "../data/api/schema";
import { type SperrBody, type SperrEntscheidung, sperrSenden } from "../data/sperrauftrag";
import { CodeWahl, Umschalter } from "../design/Auswahl";
import { Eingabefeld, Textfeld } from "../design/Eingabe";
import { Haken } from "../design/Haken";
import { berlinEingabewert, berlinZeitpunkt, jetztBerlin } from "../format/date";
import { parseBetrag } from "../format/money";
import { useWorte } from "../i18n";
import { SPERRAUFTRAEGE } from "../i18n/ansichten/sperrauftraege";
import { SendeSchritt } from "./SendeSchritt";

type Auftrag = ProcessdSperrOrderDetail;
type Art = "antwort" | "bericht";
type Responsible = NonNullable<SperrBody<"fail">["responsible"]>;

const RESPONSIBLE: readonly Responsible[] = ["nobody", "customer", "contractor", "operator"];

/**
 * The steps open on the order: the answer to a Stornierung before anything
 * else, the answer to the order, the report of a visit. What each may say
 * comes with the order.
 */
export function SperrSchritte({ o }: { o: Auftrag }) {
  const w = useWorte(SPERRAUFTRAEGE);
  const [meldung, setMeldung] = useState("");
  const storno = o.stornierungsantworten.length > 0;
  // A form belongs to the step it was opened for: once the order moved on, it starts anew.
  const stand = `${o.schritt}:${o.sperrversuche}:${o.storno_eingegangen_at}`;
  return (
    <>
      {storno && <Stornierung key={`s:${stand}`} o={o} onGesendet={setMeldung} />}
      {!storno && o.antworten.length > 0 && (
        <Antwort key={`a:${stand}`} o={o} onGesendet={setMeldung} />
      )}
      {o.ergebnisse.length > 0 && <Bericht key={`b:${stand}`} o={o} onGesendet={setMeldung} />}
      <p role="status" className={meldung ? "m-0 text-body text-text-2" : "sr-only"}>
        {meldung && w.gesendet[meldung as Art]}
      </p>
    </>
  );
}

/** The answer or the report, in the frame every step shares. */
function Schritt({
  o,
  art,
  entscheidung,
  onGesendet,
  ...rest
}: {
  o: Auftrag;
  art: Art;
  titel: string;
  text?: ReactNode;
  /** What is sent, or null while something is missing. */
  entscheidung: SperrEntscheidung | null;
  knopf: string;
  destruktiv?: boolean;
  onGesendet: (art: Art) => void;
  children: ReactNode;
}) {
  const w = useWorte(SPERRAUFTRAEGE);
  const antwort = art === "antwort";
  return (
    <SendeSchritt
      {...rest}
      schluessel={`sperrauftrag/${o.id}`}
      handlung={{ dienst: "processd", aktion: antwort ? "sperr_antworten" : "sperr_berichten" }}
      darf={antwort ? o.darf_antworten : o.darf_berichten}
      darfNicht={antwort ? w.darfNicht.antworten : w.darfNicht.berichten}
      vorgemerkt={w.vorgemerkt[art]}
      senden={entscheidung && ((v) => sperrSenden(o.id, entscheidung, v))}
      onGesendet={() => onGesendet(art)}
    />
  );
}

const alsCodes = (optionen: readonly ProcessdAntwortOption[], marke?: string) =>
  optionen.map((a) => ({
    code: a.antwortcode,
    bedeutung: a.bedeutung,
    marke: a.vorgeschlagen ? (marke ?? null) : null,
  }));

function Stornierung({ o, onGesendet }: { o: Auftrag; onGesendet: (art: Art) => void }) {
  const w = useWorte(SPERRAUFTRAEGE);
  const k = w.storno;
  const [code, setCode] = useState<string | null>(null);
  const wahl = o.stornierungsantworten.find((a) => a.antwortcode === code);
  return (
    <Schritt
      o={o}
      art="antwort"
      titel={k.titel}
      text={k.text}
      knopf={wahl && !wahl.zustimmung ? w.antwort.nein : w.antwort.ja}
      destruktiv={wahl?.zustimmung === false}
      entscheidung={
        wahl ? { tuer: "cancellation-answer", body: { antwortcode: wahl.antwortcode } } : null
      }
      onGesendet={onGesendet}
    >
      <CodeWahl
        label={k.code}
        codes={alsCodes(o.stornierungsantworten)}
        value={code}
        onChange={setCode}
      />
    </Schritt>
  );
}

function Antwort({ o, onGesendet }: { o: Auftrag; onGesendet: (art: Art) => void }) {
  const k = useWorte(SPERRAUFTRAEGE).antwort;
  const vorschlag = o.antworten.find((a) => a.vorgeschlagen);
  const [zustimmung, setZustimmung] = useState<boolean | null>(vorschlag?.zustimmung ?? null);
  const [code, setCode] = useState<string | null>(vorschlag?.antwortcode ?? null);
  const [grund, setGrund] = useState("");
  const [kosten, setKosten] = useState("");
  const [von, setVon] = useState("");
  const [bis, setBis] = useState("");
  const seite = (ja: boolean) => o.antworten.filter((a) => a.zustimmung === ja);
  const wahl = o.antworten.find((a) => a.antwortcode === code);

  const spanneLeer = !von.trim() && !bis.trim();
  const mindestbetrag = parseBetrag(von);
  const hoechstbetrag = parseBetrag(bis);
  const spanne = mindestbetrag && hoechstbetrag ? { mindestbetrag, hoechstbetrag } : null;
  const vollstaendig =
    wahl &&
    (!wahl.bemerkung_erforderlich || grund.trim()) &&
    (!wahl.kosten_erforderlich || (kosten.trim() && (spanneLeer || spanne)));

  return (
    <Schritt
      o={o}
      art="antwort"
      titel={k.titel}
      text={k.text}
      knopf={zustimmung === false ? k.nein : k.ja}
      destruktiv={zustimmung === false}
      entscheidung={
        vollstaendig
          ? {
              tuer: "answer",
              body: {
                antwortcode: wahl.antwortcode,
                ...(wahl.bemerkung_erforderlich && { bemerkung: grund.trim() }),
                ...(wahl.kosten_erforderlich && {
                  kosten: { beschreibung: kosten.trim(), ...(spanne && { spanne }) },
                }),
              },
            }
          : null
      }
      onGesendet={onGesendet}
    >
      <Umschalter
        label={k.seite}
        value={zustimmung === null ? null : zustimmung ? "ja" : "nein"}
        onChange={(s) => {
          const ja = s === "ja";
          const codes = seite(ja);
          setZustimmung(ja);
          setCode(
            (codes.find((a) => a.vorgeschlagen) ?? (codes.length === 1 ? codes[0] : undefined))
              ?.antwortcode ?? null,
          );
        }}
        wahl={[
          { id: "ja", text: k.ja },
          { id: "nein", text: k.nein },
        ]}
      />
      {zustimmung !== null && (
        <CodeWahl
          label={`${k.code} ${o.antwort_codeliste}`}
          codes={alsCodes(seite(zustimmung), k.vorgeschlagen)}
          value={code}
          onChange={setCode}
        />
      )}
      {wahl?.bemerkung_erforderlich && (
        <Textfeld label={k.begruendung} value={grund} onChange={setGrund} />
      )}
      {wahl?.kosten_erforderlich && (
        <>
          <Textfeld label={k.kosten} value={kosten} onChange={setKosten} />
          <div className="flex flex-wrap gap-3">
            {(
              [
                [k.von, von, setVon],
                [k.bis, bis, setBis],
              ] as const
            ).map(([label, value, set]) => (
              <Eingabefeld
                key={label}
                label={label}
                value={value}
                onChange={set}
                breite="zahl"
                inputMode="decimal"
                fehler={value.trim() !== "" && parseBetrag(value) === null && k.keinBetrag}
              />
            ))}
          </div>
          {!spanneLeer && !spanne && <p className="m-0 text-caption text-text-2">{k.spanne}</p>}
        </>
      )}
    </Schritt>
  );
}

function Bericht({ o, onGesendet }: { o: Auftrag; onGesendet: (art: Art) => void }) {
  const w = useWorte(SPERRAUFTRAEGE);
  const k = w.bericht;
  const arten = [...new Set(o.ergebnisse.map((e) => e.ergebnis))];
  const codes = (e: (typeof arten)[number] | null) => o.ergebnisse.filter((x) => x.ergebnis === e);
  const [ergebnis, setErgebnis] = useState<(typeof arten)[number] | null>(null);
  const [code, setCode] = useState<string | null>(null);
  const [wann, setWann] = useState(jetztBerlin);
  const [text, setText] = useState("");
  const [wer, setWer] = useState<Responsible | null>(null);
  const [endgueltig, setEndgueltig] = useState(false);

  const zeitpunkt = berlinZeitpunkt(wann);
  const bleibtOffen = ergebnis === "failed" && o.weiterer_versuch_moeglich && !endgueltig;

  let entscheidung: SperrEntscheidung | null = null;
  if (ergebnis === "executed" && code && zeitpunkt)
    entscheidung = {
      tuer: "execute",
      body: {
        executed_at: zeitpunkt,
        pruefschritt_code: code,
        ...(text.trim() && { note: text.trim() }),
      },
    };
  else if (ergebnis && ergebnis !== "executed" && code && text.trim())
    entscheidung = {
      tuer: "fail",
      body: {
        reason: text.trim(),
        pruefschritt_code: code,
        bisherige_versuche: o.sperrversuche,
        msb_refused: ergebnis === "msb_refused",
        endgueltig: ergebnis === "failed" && endgueltig,
        ...(wer && ergebnis === "failed" && { responsible: wer }),
      },
    };

  return (
    <Schritt
      o={o}
      art="bericht"
      titel={k.titel}
      text={o.schritt === "stornierung" && k.waehrendStorno}
      knopf={k.senden}
      entscheidung={entscheidung}
      onGesendet={onGesendet}
    >
      <Umschalter
        label={k.seite}
        value={ergebnis}
        onChange={(e) => {
          const neu = codes(e);
          setErgebnis(e);
          setCode(neu.length === 1 ? (neu[0]?.pruefschritt_code ?? null) : null);
        }}
        wahl={arten.map((id) => ({ id, text: k[id] }))}
      />
      {codes(ergebnis).length > 1 && (
        <CodeWahl
          label={k.code}
          codes={codes(ergebnis).map((e) => ({
            code: e.pruefschritt_code,
            bedeutung: e.bedeutung,
          }))}
          value={code}
          onChange={setCode}
        />
      )}
      {ergebnis === "executed" && (
        <Eingabefeld
          type="datetime-local"
          label={k.wann}
          value={wann}
          onChange={setWann}
          min={o.beauftragt_at ? berlinEingabewert(o.beauftragt_at) : undefined}
          fehler={zeitpunkt === null && k.keineZeit}
        />
      )}
      {ergebnis && (
        <Textfeld
          label={ergebnis === "executed" ? k.notiz : k.warum}
          value={text}
          onChange={setText}
        />
      )}
      {ergebnis === "failed" && (
        <>
          <p className="m-0 text-caption text-text-2">{k.wer}</p>
          <Umschalter
            label={k.wer}
            value={wer}
            onChange={setWer}
            wahl={RESPONSIBLE.map((id) => ({ id, text: k.responsible[id] ?? id }))}
          />
          {o.weiterer_versuch_moeglich && (
            <Haken isSelected={endgueltig} onChange={setEndgueltig}>
              {k.endgueltig}
            </Haken>
          )}
        </>
      )}
      {ergebnis && (
        <p className="m-0 text-body text-text-2">
          {bleibtOffen ? k.bleibtOffen : o.process_id ? k.gehtRaus : k.beendet}
        </p>
      )}
    </Schritt>
  );
}
