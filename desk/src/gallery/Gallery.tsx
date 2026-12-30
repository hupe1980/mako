import { Link, useSearch } from "@tanstack/react-router";
import { type ReactNode, useState } from "react";
import { GridList } from "react-aria-components";
import { LaufPill } from "../app/LaufPills";
import type { Lauf } from "../app/laeufe";
import { ROLLEN, type Rolle } from "../app/rollen";
import type { Answer, Bilanz, Schritt, Vorschlag } from "../data/agent";
import type { GeparkteBuchung } from "../data/gen/accountingd";
import { Abgelehnt } from "../data/rechnung";
import { AiNote } from "../design/AiNote";
import { CodeWahl, Umschalter } from "../design/Auswahl";
import { Button } from "../design/Button";
import { Eingabefeld, Textfeld } from "../design/Eingabe";
import { FristUhr } from "../design/FristUhr";
import { Gehalten } from "../design/Gehalten";
import { Haken } from "../design/Haken";
import { HaltRing } from "../design/HaltRing";
import { Icon, type IconName } from "../design/Icon";
import { Kbd } from "../design/Kbd";
import { Angabe, AngabenListe, ListDetail } from "../design/ListDetail";
import { ListRow } from "../design/ListRow";
import { Page } from "../design/Page";
import { EmptyState, Notice, Panel } from "../design/Panel";
import { Refusal } from "../design/Refusal";
import { SearchField } from "../design/SearchField";
import { Skeleton } from "../design/Skeleton";
import { SourceChip } from "../design/SourceChip";
import { Status, type StatusTon } from "../design/Status";
import { Table } from "../design/Table";
import { Tile } from "../design/Tile";
import type { BusinessDate, Instant } from "../format/brands";
import { epochMs } from "../format/date";
import { useT } from "../i18n";
import { DateiAnsicht } from "../views/Befragung";
import { GeparktEntscheiden } from "../views/Buchungen";
import { AmpelZeichen, BefundZeile, DienstChip } from "../views/Einrichtung";
import { SpurAnsicht } from "../views/Spur";
import { WarumAntwort } from "../views/Warum";
import { AktionenVorschau } from "./Aktionen";
import { mehrKontrast } from "./kontrast";

// Every control in every state, light and dark side by side, at the system's
// contrast or the raised one (`?kontrast=mehr`): the page a design change is
// reviewed on, and a page `just desk-axe` scans.

const at = (iso: string) => iso as Instant;
const NOW = epochMs(at("2026-11-03T09:00:00Z"));

const GEPARKT: GeparkteBuchung = {
  key: "rechnung:9900357000004:51238696012:R-2026-0815",
  art: "RECHNUNG",
  malo_id: "51238696012",
  mp_id: "9900357000028",
  betrag_ct: 900,
  buchungsdatum: "2026-10-31" as BusinessDate,
  beleg: "R-2026-0815",
  code: 301,
  meldung: "period sealed through 2026-10-31",
  hinweis: "Die Periode ist festgeschrieben. Auf ein Datum im ersten offenen Monat neu buchen.",
  vorschlag_datum: "2026-11-01" as BusinessDate,
  seit: at("2026-11-03T07:00:00Z"),
};

const BILANZ: Bilanz = {
  tage: 30,
  laeufe: 17,
  offen: 1,
  abgeschlossen: { succeeded: 16 },
  hilfreich: { ja: 6, nein: 1 },
  vorschlag: { sent: 14, edited: 2, dismissed: 1 },
};

/** A proposal agentd prepared, as `/vorschlaege` answers it. */
const wartend = (run: string, v: Vorschlag | null, status = "succeeded"): Answer => ({
  run,
  status,
  disclosure: "KI-generiert.",
  saetze: [],
  vorschlag: v,
  schritte: [],
  hilfreich: null,
});

const NEU_BUCHEN = wartend("r-g1", {
  aktion: "neu_buchen",
  buchungsdatum: "2026-11-01",
  grund: null,
  antwortcode: null,
  befund: null,
  begruendung: "Der Oktober ist festgeschrieben; der erste offene Tag ist der 01.11.2026.",
  quelle: "accountingd/get_parked_booking",
  belegt: true,
});

const VERWERFEN = wartend("r-g2", {
  aktion: "verwerfen",
  buchungsdatum: null,
  grund: "R-2026-0815 ist am 14.10.2026 bereits gebucht.",
  antwortcode: null,
  befund: null,
  begruendung: "Das Konto führt R-2026-0815 mit 9,00 € am 14.10.2026.",
  quelle: "accountingd/list_ledger",
  belegt: false,
});

const WARUM_ANTWORT = {
  ...wartend("r-w", null),
  saetze: [
    {
      text: "Das Hauptbuch hat die Rechnung R-2026-0815 für den 31.10.2026 abgelehnt.",
      quelle: "accountingd/get_parked_booking",
      belegt: true,
    },
    {
      text: "Neu gebucht werden kann sie ab dem 01.11.2026.",
      quelle: "accountingd/get_parked_booking",
      belegt: false,
    },
    { text: "Entscheide: neu buchen oder verwerfen.", quelle: null, belegt: false },
  ],
  schritte: [{ quelle: "accountingd/get_parked_booking", fertig: true }],
};

/**
 * A trail as agentd's stream sends it: three reads, the second one hidden
 * from the person (a forward case — agentd sends none hidden yet).
 */
const SPUR: Schritt[] = [
  {
    seq: 3,
    art: "lesen",
    was: "gelesen",
    objekt: "Buchung R-2026-0815",
    quelle: { dienst: "accountingd", werkzeug: "get_parked_booking", ref: "R-2026-0815" },
    verborgen: false,
    um: at("2026-11-03T09:00:00.300Z"),
  },
  {
    seq: 5,
    art: "lesen",
    was: "gelesen",
    objekt: "Kunde k-1",
    quelle: null,
    verborgen: true,
    um: at("2026-11-03T09:00:00.900Z"),
  },
  {
    seq: 7,
    art: "lesen",
    was: "aufgelistet",
    objekt: "MaLo 51238696012",
    quelle: { dienst: "accountingd", werkzeug: "list_ledger", ref: "51238696012" },
    verborgen: false,
    um: at("2026-11-03T09:00:02.400Z"),
  },
];

const LAUF: Lauf = {
  run: "r-p",
  frage: "Was ist hier offen?",
  anker: '{"malo":"51238696012"}',
  rolle: "netz",
  zurueck: "/prozess?key=51238696012",
  pille: true,
  nr: 1,
  schritte: SPUR.slice(0, 1),
  antwort: null,
  abgebrochen: null,
  unlesbar: false,
  stoppt: false,
  stoppFehler: null,
  gelesen: false,
  zuschauer: 0,
};

/** Every colour token a view may write (`design/stack.css`, `design/tokens.css`). */
const FARBEN = [
  "--bg",
  "--surface",
  "--surface-raised",
  "--sidebar",
  "--fill",
  "--fill-strong",
  "--separator",
  "--text",
  "--text-2",
  "--accent",
  "--accent-fill",
  "--critical",
  "--critical-fill",
  "--soon",
  "--soon-fill",
  "--info",
  "--info-fill",
  "--done",
  "--done-fill",
  "--ai",
  "--ai-fill",
  "--chart-1",
  "--chart-2",
  "--chart-3",
  "--chart-4",
  "--chart-5",
  "--chart-6",
] as const;

/** The macOS ramp, each step under its token's name. */
const RAMPE = [
  ["text-large-title font-semibold", "Large Title 26/32"],
  ["text-title1", "Title 1 22/26"],
  ["text-title2 font-semibold", "Title 2 17/22"],
  ["text-title3", "Title 3 15/20"],
  ["text-headline", "Headline 13/16"],
  ["text-body", "Body 13/18 — 51238696012 · PID 55001"],
  ["text-callout text-text-2", "Callout 12/15"],
  ["text-caption text-text-2", "Caption 11/14"],
] as const;

/** One word per tone, as the services' states read. */
const STATUS: [StatusTon, string][] = [
  ["critical", "Frist abgelaufen"],
  ["soon", "Fällig in 2 Std."],
  ["info", "Wartet auf Netzbetreiber"],
  ["done", "Bestätigt"],
  ["neutral", "beendet"],
];

/** Keyed by name, so an icon the stack adds is missing here until it is shown. */
const SYMBOLE: Record<IconName, true> = {
  back: true,
  bars: true,
  blocked: true,
  check: true,
  chevron: true,
  clock: true,
  close: true,
  copy: true,
  doc: true,
  download: true,
  external: true,
  flow: true,
  grid: true,
  info: true,
  lock: true,
  menu: true,
  person: true,
  renew: true,
  search: true,
  sparkle: true,
  stop: true,
  thumb: true,
  tray: true,
  tune: true,
  undo: true,
  unknown: true,
  warn: true,
};

function Specimen({ title, children }: { title: string; children: ReactNode }) {
  return (
    <section className="flex flex-col gap-3">
      <h2 className="m-0 text-caption font-semibold text-text-2">{title}</h2>
      <div className="flex flex-wrap items-center gap-3">{children}</div>
    </section>
  );
}

/** The choice controls, as they stand in a decision. */
function AuswahlProbe() {
  const [seite, setSeite] = useState<"ja" | "nein" | "gesperrt" | null>("nein");
  const [code, setCode] = useState<string | null>("A06");
  const [an, setAn] = useState(true);
  const [aus, setAus] = useState(false);
  return (
    <div className="squircle flex w-full max-w-xl flex-col gap-3 rounded-panel border border-separator bg-surface px-5 py-4">
      <Umschalter
        label="Antwort"
        value={seite}
        onChange={setSeite}
        wahl={[
          { id: "ja", text: "Bestätigen" },
          { id: "nein", text: "Ablehnen" },
          { id: "gesperrt", text: "Nicht möglich", isDisabled: true },
        ]}
      />
      <CodeWahl
        label="Antwortcode aus E_0470"
        value={code}
        onChange={setCode}
        codes={[
          { code: "A01", bedeutung: "Marktlokation ist bereits gesperrt (Prüfschritt 10)" },
          {
            code: "A06",
            bedeutung: "Fristverletzung bei einem termingebundenen Sperrauftrag (Prüfschritt 100)",
            marke: "vorgeschlagen",
          },
        ]}
      />
      <Haken isSelected={an} onChange={setAn}>
        Kein weiterer Besuch
      </Haken>
      <Haken isSelected={aus} onChange={setAus}>
        Ich habe die Antwort gelesen
      </Haken>
    </div>
  );
}

/** The fields of a step: empty, filled, refused, with a unit, and a few lines. */
function EingabeProbe() {
  const [nummer, setNummer] = useState("");
  const [stand, setStand] = useState("12.345,6");
  const [falsch, setFalsch] = useState("12.34");
  const [tag, setTag] = useState("2026-11-05");
  const [text, setText] = useState("Der Keller steht unter Wasser.");
  return (
    <div className="squircle flex w-full max-w-xl flex-col gap-3 rounded-panel border border-separator bg-surface px-5 py-4">
      <Eingabefeld label="Gerätenummer" value={nummer} onChange={setNummer} />
      <div className="flex flex-wrap gap-3">
        <Eingabefeld
          label="Zählerstand"
          value={stand}
          onChange={setStand}
          breite="kurz"
          einheit="kWh"
        />
        <Eingabefeld
          label="Zählerstand"
          value={falsch}
          onChange={setFalsch}
          breite="kurz"
          einheit="kWh"
          fehler="Das ist kein Zählerstand. Schreib zum Beispiel 12345,6."
        />
        <Eingabefeld type="date" label="Tag" value={tag} onChange={setTag} breite="kurz" />
      </div>
      <Textfeld label="Was war der Grund?" value={text} onChange={setText} />
    </div>
  );
}

/** The layout at the width the gallery gives it: one pane, or two. */
function ListeDetailProbe() {
  const [gewaehlt, setGewaehlt] = useState<string | null>("b");
  const zeilen = [
    { id: "a", malo: "51238696012", zustand: "läuft" },
    { id: "b", malo: "41203768152", zustand: "ohne Bestätigung" },
  ];
  const z = zeilen.find((r) => r.id === gewaehlt);
  return (
    <ListDetail
      hoehe="h-96"
      label="Beispiel"
      kopf={<h3 className="m-0 text-title2 font-semibold">Fristen überschritten</h3>}
      selected={gewaehlt}
      onSelect={setGewaehlt}
      liste={zeilen.map((r) => (
        <ListRow key={r.id} id={r.id} textValue={r.malo} title={r.malo} subtitle={r.zustand} />
      ))}
      detail={
        z ? (
          <div className="px-6 py-6">
            <h2 className="m-0 text-title2 font-semibold">{z.malo}</h2>
          </div>
        ) : null
      }
      angaben={
        z ? (
          <AngabenListe>
            <Angabe name="MaLo">{z.malo}</Angabe>
            <Angabe name="Zustand">{z.zustand}</Angabe>
            <Angabe name="Marktpartner-ID">{null}</Angabe>
            <Angabe name="Fundstelle">BK6-24-174 GPKE Teil 2</Angabe>
          </AngabenListe>
        ) : null
      }
    />
  );
}

function Specimens() {
  const t = useT();
  return (
    <div className="flex flex-col gap-8">
      <Specimen title="Schaltflächen">
        <Button variant="primary">Freigeben</Button>
        <Button>Zurückstellen</Button>
        <Button variant="ghost">Abbrechen</Button>
        <Button variant="primary" isDisabled>
          Gesperrt
        </Button>
        <Button variant="destructive">Ablehnen</Button>
        <span data-focus-visible className="squircle inline-flex rounded-control">
          <Button>Im Fokus</Button>
        </span>
      </Specimen>

      <Specimen title="Farben">
        {FARBEN.map((token) => (
          <span key={token} className="flex w-36 items-center gap-2 text-callout text-text-2">
            <span
              className="size-6 shrink-0 rounded-item border border-separator"
              style={{ background: `var(${token})` }}
            />
            {token}
          </span>
        ))}
      </Specimen>
      <Specimen title="Schrift">
        <div className="flex flex-col gap-1.5">
          {RAMPE.map(([klasse, name]) => (
            <p key={klasse} className={`m-0 ${klasse}`}>
              {name}
            </p>
          ))}
        </div>
      </Specimen>
      <Specimen title="Status">
        {STATUS.map(([ton, wort]) => (
          <Status key={ton} ton={ton}>
            {wort}
          </Status>
        ))}
        {STATUS.map(([ton, wort]) => (
          <Status key={ton} ton={ton} gross>
            {wort}
          </Status>
        ))}
      </Specimen>
      <Specimen title="Ablehnung">
        <Refusal
          title="Kein Prozess für „51238696782“"
          raw="process_not_found: No process for business key '51238696782'."
          action={<Button variant="primary">Neue Suche</Button>}
        />
      </Specimen>
      <Specimen title="Frist-Uhr">
        <FristUhr due={at("2026-11-03T07:00:00Z")} now={NOW} />
        <FristUhr due={at("2026-11-03T10:15:00Z")} now={NOW} />
        <FristUhr due={at("2026-11-03T16:00:00Z")} now={NOW} />
        <FristUhr due={at("2026-11-06T11:00:00Z")} now={NOW} />
      </Specimen>

      <Specimen title="Quelle">
        <span className="text-body">
          Antwort bis 11:00 Uhr am 1. WT{" "}
          <SourceChip
            quelle={{
              dokument: "GPKE Teil 2 (BK6-24-174 Anlage 1b)",
              kapitel: "3.1",
              seite: "41",
              regel:
                "Antwort auf die Anmeldung: spätester ÜT ist der 1. WT nach Eingang, 11:00 Uhr.",
            }}
          />
        </span>
      </Specimen>

      <Specimen title="Agent">
        <div className="w-full">
          <AiNote
            text={
              "KI-generiert. Die Anmeldung wurde abgelehnt; die Antwort des Netzbetreibers nennt den Grund. Vorschlag: die Anmeldung mit korrigiertem Lieferbeginn erneut senden."
            }
            footer={
              <div className="flex items-center gap-2 text-caption text-text-2">
                gelesen: <code className="font-mono">get_process</code>
                <span className="flex-1" />
                <Button variant="ghost">Erneut</Button>
                <Button variant="ghost">Ausblenden</Button>
              </div>
            }
          />
        </div>
      </Specimen>

      <Specimen title="Suchfeld">
        <div className="w-full">
          <SearchField
            aria-label={t.shell.suchen}
            placeholder="MaLo-ID, MeLo-ID oder Vorgangsnummer"
          />
        </div>
        <div className="w-64">
          <SearchField
            aria-label={t.shell.suchen}
            placeholder="Suchen"
            size="compact"
            defaultValue="51238696012"
          />
        </div>
      </Specimen>

      <Specimen title="Auswahl">
        <AuswahlProbe />
      </Specimen>

      <Specimen title="Eingabe">
        <EingabeProbe />
      </Specimen>

      <Specimen title="Tasten">
        <Kbd>⌘K</Kbd>
        <Kbd>J</Kbd>
        <Kbd>K</Kbd>
        <Kbd>Space</Kbd>
        <Kbd>⌃1</Kbd>
        <Kbd>?</Kbd>
      </Specimen>

      <Specimen title="Rollen">
        {(Object.keys(ROLLEN) as Rolle[]).map((r) => (
          <span
            key={r}
            data-rolle={r}
            className="inline-flex h-7 items-center gap-2 rounded-full bg-accent-fill px-3 text-body font-semibold text-accent"
          >
            <span className="size-2 rounded-full bg-accent" />
            {ROLLEN[r].label}
          </span>
        ))}
      </Specimen>

      <Specimen title="Kachel">
        <div className="grid w-full grid-cols-4 gap-3">
          <Tile
            label="Anmeldungen offen"
            source="Kundenverwaltung"
            href="/heute"
            state={{ kind: "count", n: 1284 }}
          />
          <Tile
            label="Fristen überschritten"
            source="Prozessüberwachung"
            href="/fristen"
            state={{ kind: "count", n: 500, atLeast: true, breach: true }}
          />
          <Tile
            label="Dead Letters"
            source="Marktkommunikation"
            href="/prozess"
            state={{ kind: "loading" }}
          />
          <Tile
            label="Dead Letters"
            source="Marktkommunikation"
            href="/prozess"
            state={{ kind: "failed", service: "Marktkommunikation" }}
          />
          <Tile
            label="Assistent"
            source="Assistent"
            href="/assistent"
            ziel="Beipackzettel öffnen"
            state={{
              kind: "wert",
              wert: "86 %",
              zeilen: ["hilfreich · 7 Bewertungen in 30 Tagen", "14 von 17 Vorschlägen übernommen"],
            }}
          />
          <Tile
            label="Assistent"
            source="Assistent"
            href="/assistent"
            ziel="Beipackzettel öffnen"
            state={{
              kind: "wert",
              zeilen: ["2 Bewertungen in 30 Tagen", "Noch kein Vorschlag entschieden"],
            }}
          />
        </div>
      </Specimen>

      <Specimen title="Warum?">
        <div className="grid w-full gap-3">
          <WarumAntwort stand={{ kind: "liest", schritte: [] }} />
          <WarumAntwort
            stand={{
              kind: "liest",
              schritte: [
                { quelle: "accountingd/get_parked_booking", fertig: true },
                { quelle: "accountingd/list_ledger", fertig: false },
              ],
            }}
          />
          <WarumAntwort stand={{ kind: "antwort", a: WARUM_ANTWORT }} />
          <WarumAntwort
            stand={{ kind: "antwort", a: { ...WARUM_ANTWORT, status: "failed" } }}
            onNochmal={() => undefined}
          />
          <WarumAntwort
            stand={{
              kind: "fehler",
              text: "Der Assistent ist nicht erreichbar. Alles andere im Desk funktioniert weiter.",
            }}
          />
        </div>
      </Specimen>
      <Specimen title="Spur des Assistenten">
        <div className="grid w-full gap-3">
          <WarumAntwort
            stand={{ kind: "liest", schritte: [], spur: SPUR.slice(0, 2) }}
            stopp={{ run: "r-g", lauf: undefined }}
          />
          <WarumAntwort
            stand={{ kind: "liest", schritte: [], spur: SPUR.slice(0, 1) }}
            stopp={{ run: "r-g", lauf: { ...LAUF, stoppt: true } }}
          />
          <WarumAntwort stand={{ kind: "antwort", a: WARUM_ANTWORT, spur: SPUR }} />
          <WarumAntwort
            stand={{
              kind: "abgebrochen",
              spur: [...SPUR.slice(0, 1), { ...(SPUR[2] as Schritt), art: "fehlgeschlagen" }],
            }}
          />
          <div className="rounded-panel border border-ai-border bg-ai-fill p-4">
            <SpurAnsicht schritte={SPUR} stand="beantwortet" anfangsOffen />
          </div>
        </div>
      </Specimen>

      <Specimen title="Laufende Frage in der Leiste">
        <LaufPill lauf={LAUF} onPress={() => undefined} />
        <LaufPill
          lauf={{ ...LAUF, schritte: SPUR, antwort: WARUM_ANTWORT }}
          onPress={() => undefined}
        />
        <LaufPill
          lauf={{ ...LAUF, abgebrochen: { durch: "sb", um: at("2026-11-03T09:00:01Z") } }}
          onPress={() => undefined}
        />
      </Specimen>

      <Specimen title="Aktionen in ⌘K">
        <AktionenVorschau bilanz={BILANZ} />
      </Specimen>

      <Specimen title="Geparkte Buchung">
        <div className="grid w-full gap-3">
          <GeparktEntscheiden
            b={GEPARKT}
            onDone={() => undefined}
            vorschlag={NEU_BUCHEN}
            bilanz={BILANZ}
          />
          <GeparktEntscheiden
            b={GEPARKT}
            onDone={() => undefined}
            vorschlag={VERWERFEN}
            bilanz={{ ...BILANZ, vorschlag: { sent: 2 } }}
          />
          <GeparktEntscheiden
            b={GEPARKT}
            onDone={() => undefined}
            vorschlag={wartend("r-g3", null, "running")}
            bilanz={BILANZ}
          />
          <GeparktEntscheiden b={GEPARKT} onDone={() => undefined} />
          <GeparktEntscheiden
            b={GEPARKT}
            onDone={() => undefined}
            anfang={{ aktion: "verwerfen", grund: "Doppelt erfasst", gehalten: true }}
          />
          <GeparktEntscheiden
            b={GEPARKT}
            onDone={() => undefined}
            anfang={{
              aktion: "buchen",
              fehler: new Abgelehnt("period sealed through 2026-11-30"),
            }}
          />
        </div>
      </Specimen>

      <Specimen title="Zeilen">
        <Panel className="w-full overflow-hidden">
          <GridList
            aria-label={t.liste.angaben}
            selectionMode="single"
            selectionBehavior="replace"
            defaultSelectedKeys={["gewaehlt"]}
          >
            <ListRow
              id="ruhe"
              textValue="51238696012"
              title="51238696012"
              subtitle="PID 55001 · läuft"
            />
            <ListRow
              id="gewaehlt"
              textValue="41203768152"
              title="41203768152"
              subtitle="PID 55004 · ohne Bestätigung"
              trailing={<FristUhr due={at("2026-11-03T08:00:00Z")} now={NOW} />}
            />
            <ListRow
              id="fuehrend"
              textValue="Erika Mustermann"
              leading={
                <span className="flex size-9 items-center justify-center rounded-full bg-fill-strong text-body font-semibold">
                  EM
                </span>
              }
              title="Erika Mustermann"
              subtitle="K-10001 · 2 Lieferstellen"
              trailing={<Icon name="chevron" size={16} className="text-text-2" />}
            />
          </GridList>
        </Panel>
      </Specimen>

      <Specimen title="Tabelle">
        <Panel className="w-full overflow-hidden">
          <Table
            label="Dead Letters"
            spalten={[
              {
                id: "z",
                titel: "Zeitpunkt",
                zelle: (r: string[]) => r[0],
                className: "w-36 text-text-2",
              },
              { id: "w", titel: "Was geschah", rowHeader: true, zelle: (r: string[]) => r[1] },
              {
                id: "k",
                titel: "Kategorie",
                zelle: (r: string[]) => r[2],
                className: "font-mono text-text-2",
              },
            ]}
            zeilen={[
              ["07.11.2026, 10:15", "PID 99999 is not registered", "unknown_pid"],
              ["06.11.2026, 18:02", "delivery failed after 12 attempts", "delivery"],
            ]}
            zeilenId={(_, i) => `${i}`}
          />
        </Panel>
        <Panel className="w-full overflow-hidden">
          <Table
            label="Leere Tabelle"
            spalten={[{ id: "w", titel: "Was geschah", rowHeader: true, zelle: (r: string) => r }]}
            zeilen={[]}
            zeilenId={(r) => r}
            leer={<p className="m-0 px-5 py-6 text-body text-text-2">Keine Zeilen.</p>}
          />
        </Panel>
      </Specimen>

      <Specimen title="Liste, Detail, Angaben">
        <Panel className="w-full overflow-hidden">
          <ListeDetailProbe />
        </Panel>
      </Specimen>

      <Specimen title="Gehaltene Entscheidung">
        <Gehalten text="Anmeldung bestätigen" />
        <HaltRing ms={10_000} label="wird in 10 Sekunden gesendet" />
      </Specimen>

      <Specimen title="Lädt">
        <Skeleton className="h-16 w-80" />
      </Specimen>

      <Specimen title="Seite">
        <Panel className="w-full overflow-hidden">
          <Page width="reading">
            <h3 className="m-0 text-large-title font-semibold">Titel der Ansicht</h3>
            <p className="measure m-0 text-body">
              Fließtext hält sein Zeilenmaß, in jeder Seitenbreite.
            </p>
          </Page>
        </Panel>
      </Specimen>

      <Specimen title="Zustände">
        <div className="grid w-full gap-3">
          <Notice tone="refusal" title="Kein Prozess für „51238696012“">
            process_not_found: No process for business key '51238696012'.
          </Notice>
          <Notice tone="info" title="Der Assistent liest nur.">
            Keine Fähigkeit kann eine Marktnachricht senden.
          </Notice>
          <Notice tone="failure" title="Marktkommunikation ist nicht erreichbar">
            <code className="font-mono">just dev</code> startet die Dienste mit dem Desk.
          </Notice>
          <Panel>
            <EmptyState title="Alles erledigt.">
              Die nächste Frist läuft morgen um 11:00 Uhr ab.
            </EmptyState>
          </Panel>
        </div>
      </Specimen>

      <Specimen title="Einrichtung">
        <div className="flex w-full flex-col gap-3">
          <div className="flex flex-wrap gap-4">
            {["gruen", "gelb", "rot", "unbekannt"].map((a) => (
              <AmpelZeichen key={a} ampel={a} />
            ))}
          </div>
          <ul className="m-0 flex list-none flex-wrap gap-2 p-0">
            <DienstChip zeile={{ dienst: "makod", url: "", status: "bereit", version: "0.31.0" }} />
            <DienstChip
              zeile={{ dienst: "processd", url: "", status: "blockiert", version: "0.31.0" }}
            />
            <DienstChip zeile={{ dienst: "edmd", url: "", status: "unerreichbar" }} />
            <DienstChip zeile={{ dienst: "billingd", url: "", status: "unlesbar" }} />
          </ul>
          <ul className="m-0 flex list-none flex-col gap-2 p-0">
            <BefundZeile
              befund={{
                dienst: "makod",
                schwere: "blockiert",
                bereich: "identitaeten",
                text: '"9900001000001" ist eine BDEW-Codenummer (Strom), aber die Rollen ["GNB"] gehören zur anderen Sparte',
                pfad: "party[0].mp_id",
                quelle: "BDEW-AWH Identifikatoren V1.2 Kap. 2.2",
              }}
            />
            <BefundZeile
              befund={{
                dienst: "makod",
                schwere: "warnung",
                bereich: "konfiguration",
                text: "as4.unbekannte_absender steht auf bdew_ou_zulassen",
                pfad: "policy.as4.unbekannte_absender",
                referenz: "@/docs/services/makod.md#policy-as4-unbekannte-absender",
              }}
            />
            <BefundZeile
              befund={{
                dienst: "edmd",
                schwere: "warnung",
                bereich: "erreichbarkeit",
                text: "nicht erreichbar: connection refused",
                pfad: "",
              }}
            />
          </ul>
        </div>
      </Specimen>

      <Specimen title="Vorschlag">
        <div className="w-full max-w-xl">
          <DateiAnsicht
            datei={{
              dienst: "processd",
              datei: "processd.toml",
              abgeglichen: false,
              aenderungen: 2,
              luecken: 1,
              toml: "",
              diff: "",
              zeilen: [
                { art: "abschnitt", text: "[identity]" },
                {
                  art: "neu",
                  text: 'lf_mp_ids = ["9900357000028"]',
                  quelle: "processd [identity] lf_mp_ids",
                  frage: "rollen",
                },
                {
                  art: "gleich",
                  text: "verbundene_lieferanten = []",
                  quelle: "BDEW-AWH Identifikatoren V1.2, Kap. 2.1",
                  frage: "verbundene_lieferanten",
                },
                {
                  art: "weg",
                  text: 'lf_mp_ids = ["9900001000001"]',
                  quelle: "processd [identity] lf_mp_ids",
                  frage: "rollen",
                },
                {
                  art: "fehlt",
                  text: '# FEHLT: [[lf.bilanzkreise]] sparte = "gas"',
                  quelle: "processd [[lf.bilanzkreise]]",
                  frage: "bilanzkreise.gas",
                },
              ],
            }}
          />
        </div>
      </Specimen>

      <Specimen title="Symbole">
        {(Object.keys(SYMBOLE) as IconName[]).map((n) => (
          <span key={n} className="flex w-20 flex-col items-center gap-1 text-caption text-text-2">
            <Icon name={n} size={20} className="text-text" />
            {n}
          </span>
        ))}
      </Specimen>
    </div>
  );
}

/** /dev/gallery — light and dark side by side; `?kontrast=mehr` raises the contrast. */
export function Gallery() {
  const { kontrast } = useSearch({ from: "/dev/gallery" });
  const mehr = kontrast === "mehr";
  return (
    <>
      <div className="flex flex-wrap items-center gap-3 px-8 py-4">
        <h1 className="m-0 flex-1 text-large-title font-semibold">Galerie</h1>
        <Link
          to="/dev/gallery"
          search={mehr ? {} : { kontrast: "mehr" }}
          className="rounded-item text-accent underline underline-offset-2"
        >
          {mehr ? "Kontrast des Systems zeigen" : "Mehr Kontrast zeigen"}
        </Link>
      </div>
      <div className="grid grid-cols-2" data-kontrast={mehr ? "mehr" : "system"}>
        {(["scheme-light", "scheme-dark"] as const).map((schema) => (
          <div
            key={schema}
            className={`${schema} min-w-0 bg-bg px-8 py-10 text-text`}
            style={mehr ? mehrKontrast() : undefined}
          >
            <p className="m-0 mb-6 text-caption font-semibold text-text-2">
              {schema === "scheme-light" ? "Hell" : "Dunkel"}
            </p>
            <Specimens />
          </div>
        ))}
      </div>
    </>
  );
}
