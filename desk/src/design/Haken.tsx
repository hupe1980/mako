import type { ReactNode } from "react";
import { Checkbox } from "react-aria-components";
import { Icon } from "./Icon";

/** A yes the person sets beside its sentence. */
export function Haken({
  isSelected,
  onChange,
  children,
}: {
  isSelected: boolean;
  onChange: (v: boolean) => void;
  children: ReactNode;
}) {
  return (
    <Checkbox
      isSelected={isSelected}
      onChange={onChange}
      className="group flex min-h-8 cursor-default items-center gap-2 rounded-control text-body text-text"
    >
      <span className="squircle flex size-4.5 shrink-0 items-center justify-center rounded-mark border border-separator bg-surface text-text-on-accent group-data-[selected]:border-accent group-data-[selected]:bg-accent">
        <Icon name="check" size={12} className="opacity-0 group-data-[selected]:opacity-100" />
      </span>
      {children}
    </Checkbox>
  );
}
