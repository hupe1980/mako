import { useState } from "react";
import type { ProcessdArt, ProcessdFeldauftrag, ProcessdSparte } from "../data/api/schema";
import {
  type Angaben,
  type Ergebnis,
  type FeldEntscheidung,
  feldHandlung,
  feldSenden,
  GRUENDE,
  type Grund,
  type Zaehler,
} from "../data/feldauftrag";
import { Umschalter } from "../design/Auswahl";
import { Button } from "../design/Button";
import { Eingabefeld, Textfeld } from "../design/Eingabe";
import { Haken } from "../design/Haken";
import { Icon } from "../design/Icon";
import type { BusinessDate, Decimal, Instant } from "../format/brands";
import { berlinTag, berlinZeitpunkt, formatBerlinTime, heuteBerlin } from "../format/date";
import { parseDezimal } from "../format/money";
import { useWorte } from "../i18n";
import { FELDAUFTRAEGE } from "../i18n/ansichten/feldauftraege";
import { SendeSchritt } from "./SendeSchritt";

type Tuer = FeldEntscheidung["tuer"];
interface FormProps {
  o: ProcessdFeldauftrag;
  onGesendet: (tuer: Tuer) => void;
}

/** What a person may do on an open order: plan it, report it, withdraw it. */
export function FeldSchritte({ o }: { o: ProcessdFeldauftrag }) {
  const w = useWorte(FELDAUFTRAEGE);
  const offen = !o.abgeschlossen_at;
  const [tuer, setTuer] = useState<Tuer>(o.schritt === "planen" ? "planung" : "ergebnis");
  const [gesendet, setGesendet] = useState<Tuer | null>(null);
  const props = { o, onGesendet: setGesendet };
  return (
    <>
      {offen && (
        <div className="flex flex-col gap-3">
          <Umschalter
            label={w.naechster}
            value={tuer}
            onChange={setTuer}
            wahl={[
              { id: "planung", text: w.planen.wahl },
              { id: "ergebnis", text: w.melden.wahl },
              // A market order ends with its result, never here.
              ...(o.process_id ? [] : [{ id: "stornierung" as const, text: w.stornieren.wahl }]),
            ]}
          />
          {tuer === "planung" && (
            <Planen key={JSON.stringify([o.termin, o.external_ref])} {...props} />
          )}
          {tuer === "ergebnis" && <Melden {...props} />}
          {tuer === "stornierung" && <Stornieren {...props} />}
        </div>
      )}
      <p role="status" className={gesendet ? "m-0 text-body text-text-2" : "sr-only"}>
        {gesendet &&
          { planung: w.planen, ergebnis: w.melden, stornierung: w.stornieren }[gesendet].gesendet}
      </p>
    </>
  );
}

const schluessel = (o: ProcessdFeldauftrag) => `feldauftrag/${o.id}`;
const wenn = <T,>(e: T | null, f: (e: T) => FeldEntscheidung, id: string) =>
  e === null ? null : (v: Parameters<typeof feldSenden>[2]) => feldSenden(id, f(e), v);

/** The day and the hours of the visit, and the number it runs under elsewhere. */
function Planen({ o, onGesendet }: FormProps) {
  const w = useWorte(FELDAUFTRAEGE);
  const k = w.planen;
  const uhr = (at: Instant | undefined) => (at ? formatBerlinTime(at) : "");
  const [tag, setTag] = useState<string>(o.termin ? berlinTag(o.termin.von) : "");
  const [von, setVon] = useState(uhr(o.termin?.von));
  const [bis, setBis] = useState(uhr(o.termin?.bis));
  const [referenz, setReferenz] = useState(o.external_ref ?? "");

  const leer = !tag && !von && !bis;
  const ganz = Boolean(tag && von && bis);
  const beginn = ganz ? berlinZeitpunkt(`${tag}T${von}`) : null;
  const ende = ganz ? berlinZeitpunkt(`${tag}T${bis}`) : null;
  const falsch = ganz && bis <= von;
  const luecke = ganz && !falsch && (!beginn || !ende);
  const termin = beginn && ende && !falsch ? { von: beginn, bis: ende } : null;
  const plan =
    leer || termin
      ? {
          ...(referenz.trim() && { external_ref: referenz.trim() }),
          ...(termin && { termin }),
        }
      : null;

  return (
    <SendeSchritt
      schluessel={schluessel(o)}
      handlung={feldHandlung("planung")}
      darfNicht={w.darfNicht.melden}
      titel={k.wahl}
      text={o.status !== "angelegt" && k.text}
      knopf={k.senden}
      vorgemerkt={k.vorgemerkt}
      senden={wenn(plan, (body) => ({ tuer: "planung", body }), o.id)}
      onGesendet={() => onGesendet("planung")}
    >
      <div className="flex flex-wrap gap-3">
        <Eingabefeld
          type="date"
          label={k.tag}
          value={tag}
          onChange={setTag}
          breite="kurz"
          min={o.fenster.fruehestens_am ?? undefined}
          max={o.fenster.spaetestens_am ?? undefined}
        />
        <Eingabefeld type="time" label={k.von} value={von} onChange={setVon} breite="zahl" />
        <Eingabefeld type="time" label={k.bis} value={bis} onChange={setBis} breite="zahl" />
      </div>
      {!leer && !ganz && <p className="m-0 text-caption text-text-2">{k.halb}</p>}
      {(falsch || luecke) && (
        <p className="m-0 text-caption text-critical">{falsch ? k.falsch : k.keineZeit}</p>
      )}
      <Eingabefeld label={k.referenz} value={referenz} onChange={setReferenz} />
    </SendeSchritt>
  );
}

function Stornieren({ o, onGesendet }: FormProps) {
  const w = useWorte(FELDAUFTRAEGE);
  const k = w.stornieren;
  const [grund, setGrund] = useState("");
  return (
    <SendeSchritt
      schluessel={schluessel(o)}
      handlung={feldHandlung("stornierung")}
      darfNicht={w.darfNicht.stornieren}
      titel={k.wahl}
      text={k.text}
      knopf={k.senden}
      destruktiv
      vorgemerkt={k.vorgemerkt}
      senden={wenn(
        grund.trim() || null,
        (g) => ({ tuer: "stornierung", body: { grund: g } }),
        o.id,
      )}
      onGesendet={() => onGesendet("stornierung")}
    >
      <Textfeld label={k.grund} value={grund} onChange={setGrund} />
    </SendeSchritt>
  );
}

/** The day a report starts from: the appointment's once it is over, else today. */
function besuchstag(o: ProcessdFeldauftrag): BusinessDate {
  const heute = heuteBerlin();
  const termin = o.termin && berlinTag(o.termin.von);
  return termin && termin <= heute ? termin : heute;
}

function Melden({ o, onGesendet }: FormProps) {
  const w = useWorte(FELDAUFTRAEGE);
  const k = w.melden;
  const [ausgang, setAusgang] = useState<Ergebnis["ausgang"] | null>(null);
  const [besuch, setBesuch] = useState<string>(() => besuchstag(o));
  const [bericht, setBericht] = useState(o.external_ref ?? "");
  const [bemerkung, setBemerkung] = useState("");
  const [grund, setGrund] = useState<Grund | null>(null);
  const [angaben, setAngaben] = useState<Angaben[ProcessdArt] | null>(null);
  const Fragen = FRAGEN[o.art];

  const kopf =
    besuch && bericht.trim()
      ? {
          besuch_am: besuch as BusinessDate,
          bericht: bericht.trim(),
          ...(bemerkung.trim() && { bemerkung: bemerkung.trim() }),
        }
      : null;
  let ergebnis: Ergebnis | null = null;
  if (kopf && ausgang === "erledigt" && angaben) ergebnis = { ausgang, ...kopf, angaben };
  if (kopf && ausgang === "gescheitert" && grund && (grund !== "sonstiges" || kopf.bemerkung))
    ergebnis = { ausgang, ...kopf, grund };

  return (
    <SendeSchritt
      schluessel={schluessel(o)}
      handlung={feldHandlung("ergebnis")}
      darfNicht={w.darfNicht.melden}
      titel={k.wahl}
      knopf={k.senden}
      vorgemerkt={k.vorgemerkt}
      senden={wenn(ergebnis, (body) => ({ tuer: "ergebnis", body }), o.id)}
      onGesendet={() => onGesendet("ergebnis")}
    >
      <Umschalter
        label={k.seite}
        value={ausgang}
        onChange={setAusgang}
        wahl={[
          { id: "erledigt", text: k.erledigt },
          { id: "gescheitert", text: k.gescheitert },
        ]}
      />
      {ausgang === "gescheitert" && (
        <>
          <p className="m-0 text-caption text-text-2">{k.grund}</p>
          <Umschalter
            label={k.grund}
            value={grund}
            onChange={setGrund}
            wahl={GRUENDE.map((id) => ({ id, text: k.gruende[id] }))}
          />
        </>
      )}
      {ausgang === "erledigt" && <Fragen o={o} onChange={setAngaben} />}
      {ausgang && (
        <>
          <div className="flex flex-wrap gap-3">
            <Eingabefeld
              type="date"
              label={k.besuch}
              value={besuch}
              onChange={setBesuch}
              breite="kurz"
              min={(o.process_id && o.fenster.fruehestens_am) || undefined}
              max={heuteBerlin()}
            />
            <Eingabefeld label={k.bericht} value={bericht} onChange={setBericht} />
          </div>
          <Textfeld
            label={
              grund === "sonstiges" && ausgang === "gescheitert" ? k.bemerkungPflicht : k.bemerkung
            }
            value={bemerkung}
            onChange={setBemerkung}
            maxLength={2000}
          />
        </>
      )}
      {ausgang === "gescheitert" && (
        <p className="m-0 text-body text-text-2">
          {k.nochmal} {o.process_id && k.markt}
        </p>
      )}
    </SendeSchritt>
  );
}

interface FragenProps<A extends ProcessdArt = ProcessdArt> {
  o: ProcessdFeldauftrag;
  /** What the fields hold, or null while something is missing. */
  onChange: (a: Angaben[A] | null) => void;
}

/** The fields each kind of work asks for; a kind without an entry does not compile. */
const FRAGEN: { [A in ProcessdArt]: (p: FragenProps) => React.JSX.Element } = {
  zaehlereinbau: ({ o, onChange }) => <Einbau o={o} onChange={onChange} />,
  zaehlerwechsel: ({ o, onChange }) => <Wechsel o={o} onChange={onChange} />,
  imsys_einbau: ({ o, onChange }) => <Imsys o={o} onChange={onChange} />,
  inbetriebsetzung: ({ o, onChange }) => <InBetrieb o={o} onChange={onChange} />,
  technikaenderung: ({ o, onChange }) => <Technik o={o} onChange={onChange} />,
};

function Einbau({ o, onChange }: FragenProps<"zaehlereinbau">) {
  const k = useWorte(FELDAUFTRAEGE).melden;
  return (
    <ZaehlerFelder
      titel={k.eingebaut}
      sparte={o.sparte}
      onChange={(eingebaut) => onChange(eingebaut && { eingebaut })}
    />
  );
}

function Wechsel({ o, onChange }: FragenProps<"zaehlerwechsel">) {
  const k = useWorte(FELDAUFTRAEGE).melden;
  const [aus, setAus] = useState<Zaehler | null>(null);
  const [ein, setEin] = useState<Zaehler | null>(null);
  const melde = (ausgebaut: Zaehler | null, eingebaut: Zaehler | null) =>
    onChange(ausgebaut && eingebaut && { ausgebaut, eingebaut });
  return (
    <>
      <ZaehlerFelder
        titel={k.ausgebaut}
        sparte={o.sparte}
        nummer={o.einsatzort.geraetenummer}
        onChange={(z) => {
          setAus(z);
          melde(z, ein);
        }}
      />
      <ZaehlerFelder
        titel={k.eingebaut}
        sparte={o.sparte}
        onChange={(z) => {
          setEin(z);
          melde(aus, z);
        }}
      />
    </>
  );
}

function Imsys({ o, onChange }: FragenProps<"imsys_einbau">) {
  const k = useWorte(FELDAUFTRAEGE).melden;
  const [s, setS] = useState({
    ein: null as Zaehler | null,
    aus: null as Zaehler | null,
    mitAusbau: Boolean(o.einsatzort.geraetenummer),
    smgw: "",
    erreichbar: null as boolean | null,
  });
  const setze = (teil: Partial<typeof s>) => {
    const n = { ...s, ...teil };
    setS(n);
    onChange(
      n.ein && n.smgw.trim() && n.erreichbar !== null && (!n.mitAusbau || n.aus)
        ? {
            eingebaut: n.ein,
            smgw_id: n.smgw.trim(),
            gateway_erreichbar: n.erreichbar,
            ...(n.mitAusbau && n.aus && { ausgebaut: n.aus }),
          }
        : null,
    );
  };
  return (
    <>
      <ZaehlerFelder titel={k.eingebaut} sparte={o.sparte} onChange={(ein) => setze({ ein })} />
      <Eingabefeld
        label={k.smgw}
        value={s.smgw}
        onChange={(smgw) => setze({ smgw })}
        maxLength={35}
      />
      <p className="m-0 text-caption text-text-2">{k.gateway}</p>
      <Umschalter
        label={k.gateway}
        value={s.erreichbar === null ? null : s.erreichbar ? "ja" : "nein"}
        onChange={(a) => setze({ erreichbar: a === "ja" })}
        wahl={[
          { id: "ja", text: k.ja },
          { id: "nein", text: k.nein },
        ]}
      />
      <Haken isSelected={s.mitAusbau} onChange={(mitAusbau) => setze({ mitAusbau, aus: null })}>
        {k.mitAusbau}
      </Haken>
      {s.mitAusbau && (
        <ZaehlerFelder
          titel={k.ausgebaut}
          sparte={o.sparte}
          nummer={o.einsatzort.geraetenummer}
          onChange={(aus) => setze({ aus })}
        />
      )}
    </>
  );
}

function InBetrieb({ onChange }: FragenProps<"inbetriebsetzung">) {
  const k = useWorte(FELDAUFTRAEGE).melden;
  const [tag, setTag] = useState("");
  return (
    <Eingabefeld
      type="date"
      label={k.inBetrieb}
      value={tag}
      onChange={(t) => {
        setTag(t);
        onChange(t ? { in_betrieb_seit: t as BusinessDate } : null);
      }}
      breite="kurz"
    />
  );
}

function Technik({ onChange }: FragenProps<"technikaenderung">) {
  const k = useWorte(FELDAUFTRAEGE).melden;
  const [text, setText] = useState("");
  const [geraete, setGeraete] = useState("");
  const melde = (t: string, g: string) => {
    const geraetenummern = g
      .split("\n")
      .map((x) => x.trim())
      .filter(Boolean);
    onChange(
      t.trim()
        ? { ausgefuehrt: t.trim(), ...(geraetenummern.length > 0 && { geraetenummern }) }
        : null,
    );
  };
  return (
    <>
      <Textfeld
        label={k.ausgefuehrt}
        value={text}
        maxLength={2000}
        onChange={(t) => {
          setText(t);
          melde(t, geraete);
        }}
      />
      <Textfeld
        label={k.neueGeraete}
        value={geraete}
        onChange={(g) => {
          setGeraete(g);
          melde(text, g);
        }}
      />
    </>
  );
}

/** The register a household meter always has; the person corrects any other. */
const ERSTES_ZAEHLWERK: Record<ProcessdSparte, string> = {
  STROM: "1-0:1.8.0",
  GAS: "7-20:3.0.0",
};
const OBIS = /^\d-\d{1,2}:\d{1,3}\.\d{1,3}\.\d{1,3}(\*\d{1,3})?$/;
const MEISTENS = 20;

interface Zeile {
  id: number;
  obis: string;
  stand: string;
}

/** A Zählerstand holds up to 13 digits before and 5 behind the comma. */
const standWert = (s: string): Decimal | null => {
  const wert = parseDezimal(s, 5);
  return wert && /^\d{1,13}(\.|$)/.test(wert) ? wert : null;
};

/** A meter's number and where each of its registers stands. */
function ZaehlerFelder({
  titel,
  sparte,
  nummer,
  onChange,
}: {
  titel: string;
  sparte: ProcessdSparte;
  nummer?: string | null | undefined;
  onChange: (z: Zaehler | null) => void;
}) {
  const w = useWorte(FELDAUFTRAEGE);
  const k = w.melden;
  const [geraet, setGeraet] = useState(nummer ?? "");
  const [zeilen, setZeilen] = useState<Zeile[]>([
    { id: 0, obis: ERSTES_ZAEHLWERK[sparte], stand: "" },
  ]);

  function setze(g: string, z: Zeile[]) {
    setGeraet(g);
    setZeilen(z);
    const staende = z.flatMap(({ obis, stand }) => {
      const wert = standWert(stand);
      return wert && OBIS.test(obis.trim()) ? [{ obis: obis.trim(), stand: wert }] : [];
    });
    onChange(
      g.trim() && staende.length === z.length
        ? { geraetenummer: g.trim(), zaehlerstaende: staende }
        : null,
    );
  }
  const aendere = (id: number, teil: Partial<Zeile>) =>
    setze(
      geraet,
      zeilen.map((z) => (z.id === id ? { ...z, ...teil } : z)),
    );

  return (
    <fieldset className="m-0 flex min-w-0 flex-col gap-3 border-0 border-t border-solid border-separator p-0 pt-3">
      <legend className="float-left p-0 text-body font-semibold text-text">{titel}</legend>
      <Eingabefeld
        label={k.geraetenummer}
        value={geraet}
        onChange={(g) => setze(g, zeilen)}
        maxLength={35}
      />
      {zeilen.map((z) => (
        <div key={z.id} className="flex flex-wrap items-end gap-3">
          <Eingabefeld
            label={k.obis}
            value={z.obis}
            onChange={(obis) => aendere(z.id, { obis })}
            breite="kurz"
            fehler={z.obis.trim() !== "" && !OBIS.test(z.obis.trim()) && k.keinObis}
          />
          <Eingabefeld
            label={k.stand}
            value={z.stand}
            onChange={(stand) => aendere(z.id, { stand })}
            breite="kurz"
            inputMode="decimal"
            einheit={w.einheit[sparte]}
            fehler={z.stand.trim() !== "" && !standWert(z.stand) && k.keinStand}
          />
          {zeilen.length > 1 && (
            <Button
              aria-label={k.entfernen(z.obis)}
              onPress={() =>
                setze(
                  geraet,
                  zeilen.filter((x) => x.id !== z.id),
                )
              }
            >
              <Icon name="close" size={14} />
            </Button>
          )}
        </div>
      ))}
      {zeilen.length < MEISTENS && (
        <div>
          <Button
            onPress={() =>
              setze(geraet, [
                ...zeilen,
                { id: Math.max(...zeilen.map((z) => z.id)) + 1, obis: "", stand: "" },
              ])
            }
          >
            {k.weiteres}
          </Button>
        </div>
      )}
    </fieldset>
  );
}
