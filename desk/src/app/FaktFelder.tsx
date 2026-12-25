// The facts a decision states beside its code — the Bilanzkreis,
// Versorgungsart or Abrechnungsintervall an E/G Bestätigung needs where the
// entry's own did not resolve. processd names each and the values its segment
// admits; the Desk offers exactly those, and a free field only where processd
// lists none.

import { useId, useRef, useState } from "react";
import { Input, Label, Radio, RadioGroup, TextArea, TextField } from "react-aria-components";
import type { Fakt } from "../data/gen/processd";
import { readMasterData } from "../format/fakt";
import { useT } from "../i18n";

const FELD = "h-9 rounded-control border border-separator bg-surface px-3 text-body text-text";

function MasterDataFile({
  disabled,
  onChange,
}: {
  disabled: boolean;
  onChange: (value: string) => void;
}) {
  const k = useT().freigabenAnsicht;
  const id = useId();
  const version = useRef(0);
  const [invalid, setInvalid] = useState(false);
  async function select(file?: File) {
    const current = ++version.current;
    onChange("");
    setInvalid(false);
    if (!file) return;
    const text = await file.text().catch(() => "");
    if (version.current !== current) return;
    if (readMasterData(text)) onChange(text);
    else setInvalid(true);
  }
  return (
    <div className="flex flex-col gap-1">
      <label htmlFor={id} className="text-caption text-text-2">
        {k.assignmentMasterFile}
      </label>
      <input
        id={id}
        type="file"
        accept=".json,application/json"
        disabled={disabled}
        className="text-body text-text"
        aria-invalid={invalid}
        aria-describedby={invalid ? `${id}-error` : undefined}
        onChange={(e) => void select(e.currentTarget.files?.[0])}
      />
      {invalid && (
        <span id={`${id}-error`} role="alert" className="text-caption text-text-2">
          {k.invalidMasterFile}
        </span>
      )}
    </div>
  );
}

export function FaktFelder({
  fakten,
  werte,
  onChange,
  isDisabled = false,
}: {
  fakten: Fakt[];
  werte: Record<string, string>;
  onChange: (feld: string, wert: string) => void;
  isDisabled?: boolean;
}) {
  const k = useT().freigabenAnsicht;
  return fakten.map((f) =>
    f.feld === "stammdaten" ? (
      <MasterDataFile
        key={f.feld}
        disabled={isDisabled}
        onChange={(value) => onChange(f.feld, value)}
      />
    ) : f.feld === "nachricht" ? (
      <TextField
        key={f.feld}
        value={werte[f.feld] ?? ""}
        onChange={(v) => onChange(f.feld, v)}
        isRequired
        isDisabled={isDisabled}
        className="flex flex-col gap-1"
      >
        <Label className="text-caption text-text-2">
          {f.bezeichnung === "IFTSTA" ? k.refusalDocument : k.quoteDocument}
        </Label>
        <TextArea
          rows={5}
          spellCheck={false}
          className="rounded-control border border-separator bg-surface p-2 font-mono text-body text-text"
        />
      </TextField>
    ) : f.werte.length ? (
      <RadioGroup
        key={f.feld}
        value={werte[f.feld] ?? null}
        onChange={(w) => onChange(f.feld, w)}
        isRequired
        isDisabled={isDisabled}
        orientation="horizontal"
        className="flex flex-col gap-1.5"
      >
        <Label className="text-caption text-text-2">{f.bezeichnung}</Label>
        <div className="flex flex-wrap gap-2">
          {f.werte.map((w) => (
            <Radio
              key={w.wert}
              value={w.wert}
              className="flex h-9 cursor-default items-center gap-2 rounded-control border border-separator bg-surface px-3 text-body text-text-2 data-[hovered]:bg-fill data-[selected]:border-accent data-[selected]:text-accent"
            >
              <span className="font-mono font-semibold">{w.wert}</span>
              <span>{w.bedeutung}</span>
            </Radio>
          ))}
        </div>
      </RadioGroup>
    ) : (
      <TextField
        key={f.feld}
        value={werte[f.feld] ?? ""}
        onChange={(w) => onChange(f.feld, w)}
        isRequired
        isDisabled={isDisabled}
        className="flex flex-col gap-1"
      >
        <Label className="text-caption text-text-2">{f.bezeichnung}</Label>
        <Input
          type={DATUM.has(f.feld) ? "date" : "text"}
          maxLength={64}
          spellCheck={false}
          inputMode={GANZZAHL.has(f.feld) ? "numeric" : undefined}
          className={`${FELD} font-mono`}
        />
      </TextField>
    ),
  );
}

/** The free facts that are a calendar day. */
const DATUM = new Set(["abweichender_termin", "bestaetigtes_ende"]);

/** The free facts that are a whole number (`SG9 QTY+Z09`: ≥ 0, no decimals). */
const GANZZAHL = new Set(["vorjahresverbrauch_kwh"]);

/** Every fact holds a value — one of its listed values where it lists any. */
export function faktenVollstaendig(fakten: Fakt[], werte: Record<string, string>): boolean {
  return fakten.every((f) => {
    const w = werte[f.feld]?.trim() ?? "";
    if (f.feld === "stammdaten") return readMasterData(w) !== null;
    if (GANZZAHL.has(f.feld)) return /^\d+$/.test(w);
    return f.werte.length ? f.werte.some((x) => x.wert === w) : w.length > 0;
  });
}
