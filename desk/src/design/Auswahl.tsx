import type { ReactNode } from "react";
import { Label, Radio, RadioGroup } from "react-aria-components";

/** A few exclusive choices side by side: the outcome of a decision, a list's filter. */
export function Umschalter<T extends string>({
  label,
  wahl,
  value,
  onChange,
}: {
  label: string;
  wahl: readonly { id: T; text: string; isDisabled?: boolean }[];
  value: T | null;
  onChange: (id: T) => void;
}) {
  return (
    <RadioGroup
      aria-label={label}
      value={value}
      onChange={(v) => onChange(v as T)}
      orientation="horizontal"
      className="flex flex-wrap gap-2"
    >
      {wahl.map((w) => (
        <Radio
          key={w.id}
          value={w.id}
          isDisabled={w.isDisabled ?? false}
          className="flex h-9 cursor-default items-center rounded-control border border-separator px-4 text-body text-text-2 data-[disabled]:opacity-40 data-[hovered]:bg-fill data-[selected]:border-accent data-[selected]:bg-accent-fill data-[selected]:text-accent"
        >
          {w.text}
        </Radio>
      ))}
    </RadioGroup>
  );
}

/** One code of a published tree, chosen by its wording. */
export function CodeWahl({
  label,
  codes,
  value,
  onChange,
}: {
  label: ReactNode;
  /** `marke` stands behind the wording — a proposal the service made. */
  codes: readonly { code: string; bedeutung: string; marke?: string | null }[];
  value: string | null;
  onChange: (code: string) => void;
}) {
  return (
    <RadioGroup value={value} onChange={onChange} className="flex flex-col gap-1.5">
      <Label className="text-caption text-text-2">{label}</Label>
      {codes.map((c) => (
        <Radio
          key={c.code}
          value={c.code}
          className="flex cursor-default items-start gap-3 rounded-control border border-separator px-3 py-2 data-[hovered]:bg-fill data-[selected]:border-accent"
        >
          <span className="text-body font-semibold text-text">{c.code}</span>
          <span className="min-w-0 text-body text-text-2">
            <span lang="de">{c.bedeutung}</span>
            {c.marke && (
              <>
                {" "}
                <span className="ml-1 text-caption font-semibold text-info">{c.marke}</span>
              </>
            )}
          </span>
        </Radio>
      ))}
    </RadioGroup>
  );
}
