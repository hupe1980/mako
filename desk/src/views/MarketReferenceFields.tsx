import { useState } from "react";
import { Button as AriaButton } from "react-aria-components";
import type { MarketReference } from "../data/gen/processd";
import { Icon } from "../design/Icon";
import { Angabe } from "../design/ListDetail";
import { useT } from "../i18n";

function Copy({ value, label }: { value: string; label: string }) {
  const t = useT();
  const [done, setDone] = useState(false);
  return (
    <AriaButton
      aria-label={t.prozessAnsicht.kopieren(label)}
      onPress={() => {
        navigator.clipboard?.writeText(value).then(() => {
          setDone(true);
          setTimeout(() => setDone(false), 1500);
        });
      }}
      className="focus-ring inline-flex size-6 items-center justify-center rounded-[6px] text-text-2 data-[hovered]:bg-fill data-[hovered]:text-text"
    >
      <Icon name={done ? "check" : "copy"} size={14} />
    </AriaButton>
  );
}

export function Wert({ value, label, copy }: { value: string; label: string; copy?: boolean }) {
  return (
    <span className="flex min-w-0 items-center gap-1">
      <span className="min-w-0 truncate" title={value}>
        {value}
      </span>
      {copy && <Copy value={value} label={label} />}
    </span>
  );
}

export function MarketReferenceFields({ reference }: { reference: MarketReference }) {
  const t = useT();
  const k = t.prozessAnsicht;
  return (
    <>
      <Angabe name={k.vorabinfoRef}>
        <Wert value={reference.document} label={k.vorabinfoRef} copy />
      </Angabe>
      {reference.transaction && (
        <Angabe name={k.vorgangsnummer}>
          <Wert value={reference.transaction} label={k.vorgangsnummer} copy />
        </Angabe>
      )}
      <Angabe name={`${k.sendingParty} · ${reference.sender.role}`}>
        <Wert value={reference.sender.id} label={k.sendingParty} copy />
      </Angabe>
      <Angabe name={`${k.adressierteMpId} · ${reference.receiver.role}`}>
        <Wert value={reference.receiver.id} label={k.adressierteMpId} copy />
      </Angabe>
      <Angabe name={k.messageDirection}>
        {reference.direction === "inbound" ? t.verlauf.eingang : t.verlauf.ausgang}
      </Angabe>
      {reference.pruefidentifikator && (
        <Angabe name={t.fristen.feld.pid}>{reference.pruefidentifikator}</Angabe>
      )}
    </>
  );
}
