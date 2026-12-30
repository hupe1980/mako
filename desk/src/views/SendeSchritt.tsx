import { useQueryClient } from "@tanstack/react-query";
import { type ReactNode, useId, useState } from "react";
import { useGehalten, useHold } from "../app/Holds";
import { useImDrift } from "../app/imDrift";
import { useRolle } from "../app/rollen";
import { RestAbgelehnt } from "../data/api/lesen";
import type { ProcessdHandlung } from "../data/senden";
import type { Versand } from "../data/versand";
import { useVerweigert, Verweigert } from "../data/verweigert";
import { Button } from "../design/Button";
import { Gehalten } from "../design/Gehalten";
import { Refusal } from "../design/Refusal";
import { useT, useWorte } from "../i18n";
import { SCHRITT } from "../i18n/ansichten/schritt";

/** One step's frame: its fields, its send, the hold, and what the service said. */
export function SendeSchritt({
  schluessel,
  handlung,
  darf = true,
  darfNicht,
  titel,
  text,
  knopf,
  destruktiv = false,
  vorgemerkt,
  senden,
  onGesendet,
  children,
}: {
  /** The hold's key: one order has one decision on its way. */
  schluessel: string;
  handlung: ProcessdHandlung;
  /** The service said this person may not. */
  darf?: boolean;
  darfNicht: string;
  titel: string;
  text?: ReactNode;
  knopf: string;
  destruktiv?: boolean;
  vorgemerkt: string;
  /** Sends what the fields hold, or null while something is missing. */
  senden: ((v: Versand) => Promise<void>) | null;
  onGesendet: () => void;
  children: ReactNode;
}) {
  const t = useT();
  const w = useWorte(SCHRITT);
  const id = useId();
  const { rolle } = useRolle();
  const client = useQueryClient();
  const hold = useHold();
  const { dienst } = handlung;
  const drift = useImDrift(dienst);
  const gehalten = useGehalten(schluessel);
  const [sendet, setSendet] = useState(false);
  const [fehler, setFehler] = useState<unknown>(null);
  const verweigert = useVerweigert(handlung);
  const unklar =
    fehler !== null && !(fehler instanceof RestAbgelehnt) && !(fehler instanceof Verweigert);

  function merken(sende: (v: Versand) => Promise<void>) {
    setFehler(null);
    hold(
      schluessel,
      vorgemerkt,
      async (v) => {
        setSendet(true);
        try {
          await sende(v);
          onGesendet();
        } catch (error) {
          setFehler(error);
          // A lost reply says nothing about the write: the order itself does.
          if (!(error instanceof RestAbgelehnt) && !(error instanceof Verweigert)) throw error;
        } finally {
          await client.invalidateQueries({ queryKey: [rolle, "rest", dienst] });
          setSendet(false);
        }
      },
      () => undefined,
      rolle,
    );
  }

  return (
    <section
      aria-labelledby={id}
      className="squircle flex flex-col gap-3 rounded-panel border border-separator bg-surface px-5 py-4"
    >
      <h3 id={id} className="m-0 text-headline">
        {titel}
      </h3>
      {!darf || verweigert ? (
        <p className="m-0 text-body text-text-2">{darfNicht}</p>
      ) : drift ? (
        <p className="m-0 text-body text-text-2">
          {t.drift.keineEntscheidung(t.dienstNamen[dienst])}
        </p>
      ) : gehalten ? (
        <Gehalten text={gehalten.hold.label} />
      ) : sendet ? (
        <p role="status" className="m-0 text-body text-text-2">
          {w.sendet}
        </p>
      ) : (
        <>
          {text && <p className="m-0 text-body text-text-2">{text}</p>}
          {children}
          <div>
            <Button
              variant={destruktiv ? "destructive" : "primary"}
              isDisabled={senden === null}
              onPress={() => senden && merken(senden)}
            >
              {knopf}
            </Button>
          </div>
        </>
      )}
      {fehler !== null && !gehalten && !sendet && (
        <Refusal
          title={unklar ? w.unklar : w.abgelehnt}
          {...(unklar && { message: w.unklarText })}
          raw={fehler instanceof Error ? fehler.message : w.abgelehnt}
        />
      )}
    </section>
  );
}
