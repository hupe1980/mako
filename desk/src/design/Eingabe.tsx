import type { InputHTMLAttributes, ReactNode } from "react";
import { Input, Label, TextArea, TextField } from "react-aria-components";

const RAHMEN =
  "rounded-control border border-separator bg-surface px-3 text-body text-text data-[invalid]:border-critical data-[disabled]:opacity-40";

const BREITE = { zahl: "w-36", kurz: "w-44", mittel: "w-60", voll: "w-full" } as const;

/** One line a person types, with its label above and what is wrong with it below. */
export function Eingabefeld({
  label,
  value,
  onChange,
  breite = "mittel",
  fehler,
  maxLength = 200,
  type = "text",
  inputMode,
  min,
  max,
  einheit,
}: {
  label: string;
  value: string;
  onChange: (v: string) => void;
  breite?: keyof typeof BREITE;
  /** Why the value cannot stand; the field is marked while it is set. */
  fehler?: string | null | false;
  maxLength?: number;
  type?: "text" | "date" | "time" | "datetime-local";
  inputMode?: InputHTMLAttributes<HTMLInputElement>["inputMode"];
  min?: string | undefined;
  max?: string | undefined;
  /** Stands behind the field: `kWh`. */
  einheit?: ReactNode;
}) {
  return (
    <TextField
      value={value}
      onChange={onChange}
      isInvalid={Boolean(fehler)}
      className={`flex flex-col gap-1 ${breite === "voll" ? "w-full" : ""}`}
    >
      <Label className="text-caption text-text-2">{label}</Label>
      <span className="flex items-center gap-2">
        <Input
          type={type}
          {...(type === "text" && { maxLength })}
          {...(inputMode && { inputMode })}
          {...(min && { min })}
          {...(max && { max })}
          className={`${RAHMEN} h-9 ${BREITE[breite]} max-w-full tabular-nums`}
        />
        {einheit && <span className="text-body text-text-2">{einheit}</span>}
      </span>
      {fehler && <span className="text-caption text-critical">{fehler}</span>}
    </TextField>
  );
}

/** A few lines a person writes. */
export function Textfeld({
  label,
  value,
  onChange,
  maxLength = 512,
}: {
  label: string;
  value: string;
  onChange: (v: string) => void;
  maxLength?: number;
}) {
  return (
    <TextField value={value} onChange={onChange} className="flex flex-col gap-1">
      <Label className="text-caption text-text-2">{label}</Label>
      <TextArea rows={2} maxLength={maxLength} className={`${RAHMEN} py-2`} />
    </TextField>
  );
}
