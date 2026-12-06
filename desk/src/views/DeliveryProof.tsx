import type { DeliveryReceipt } from "../data/gen/processd";
import { formatInstant } from "../format/date";
import { useT } from "../i18n";

export function DeliveryProof({ receipt }: { receipt: DeliveryReceipt | null | undefined }) {
  const t = useT().klaerfall.zustellbelege;
  if (!receipt) return <p className="m-0 mt-1 text-caption text-text-2">{t.ausstehend}</p>;
  return (
    <>
      <p className="m-0 mt-1 flex flex-wrap gap-x-2 text-callout">
        <span>{receipt.kind === "signed_as4" ? t.signiert : t.lokal}</span>
        <time dateTime={receipt.received_at} className="tabular-nums">
          {formatInstant(receipt.received_at)}
        </time>
      </p>
      <details className="mt-2 text-caption text-text-2">
        <summary className="focus-ring w-fit cursor-pointer">{t.details}</summary>
        <dl className="mt-1 grid grid-cols-[auto_minmax(0,1fr)] gap-x-3 gap-y-1 [overflow-wrap:anywhere]">
          <dt>{t.pid}</dt>
          <dd className="m-0">{receipt.pid}</dd>
          <dt>{t.outbox}</dt>
          <dd className="m-0">{receipt.outbox_id}</dd>
          <dt>{t.ereignis}</dt>
          <dd className="m-0">{receipt.cause_event_id}</dd>
          <dt>{t.nachricht}</dt>
          <dd className="m-0">{receipt.message_id}</dd>
          {receipt.receipt_id && (
            <>
              <dt>{t.quittung}</dt>
              <dd className="m-0">{receipt.receipt_id}</dd>
            </>
          )}
        </dl>
      </details>
    </>
  );
}
