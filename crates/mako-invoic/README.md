# mako-invoic

[![Crates.io](https://img.shields.io/crates/v/mako-invoic?label=mako-invoic&color=f59e0b&logo=rust)](https://crates.io/crates/mako-invoic)

The INVOIC settle/dispute state machine of German market communication, written
once and shared by every billing family. An invoice is issued; the recipient
settles or disputes it with a REMADV. A COMDIS 29001 identifies a previously
disputed invoice by issuer, payer and document number (COMDIS AHB 1.0h, pp. 7–8). GPKE, WiM, GaBi Gas and GeLi Gas each register a family here instead of
implementing the process; the checks an inbound invoice runs are
[`invoic-checker`](https://crates.io/crates/invoic-checker)'s.

If an NB disputes an iMS invoice or an ESA disputes its ordered service, the
issuer can send COMDIS 29001 by the second Werktag before the original
Zahlungsziel. The payer’s second REMADV is due on that date. Accepting the
objection and issuing a linked 31004 reversal closes the issuer’s notice
window. An unanswered open window records `FristAbgelaufen` (WiM Strom Teil 1
Kap. 6.2 Nr. 3–5, pp. 89–90 and Teil 2 Kap. 4.5.2 Nr. 3–5, pp. 79–80).

## Example

A family is a handful of constants; the workflow is generic over it:

```rust
use mako_invoic::{InvoicFamily, InvoicWorkflow};

pub const WORKFLOW_NAME: &str = "gpke-abrechnung";
pub const ABRECHNUNG_WINDOW_LABEL: &str = "invoic-settlement-deadline";
pub const GPKE_INVOIC_PIDS: &[u32] = &[31001, 31002, 31005, 31006];

pub struct GpkeAbrechnung;

impl InvoicFamily for GpkeAbrechnung {
    const WORKFLOW_NAME: &'static str = WORKFLOW_NAME;
    const DEADLINE_LABEL: &'static str = ABRECHNUNG_WINDOW_LABEL;
    const INVOIC_PIDS: &'static [u32] = GPKE_INVOIC_PIDS;
    const SENDS_INVOIC: bool = true;   // this deployment issues invoices
    const CORRECTNESS_INVOICE_PIDS: &'static [u32] = &[31001, 31002];
}

pub type GpkeAbrechnungWorkflow = InvoicWorkflow<GpkeAbrechnung>;
```

## What it covers

| Family | Crate | PIDs | Issuer | Originals accepting an inbound COMDIS 29001 |
|---|---|---|---|---|
| `GpkeAbrechnung` | `mako-gpke` | 31001, 31002, 31005, 31006 | ✅ | 31001, 31002 |
| `WimInvoic` | `mako-wim` | 31003, 31004, 31009 | ✅ | 31009 |
| `GaBiGasInvoic` | `mako-gabi-gas` | 31007, 31008, 31010 | — | — |
| `GeliGasSperrprozesseInvoic` | `mako-geli-gas` | 31011 | ✅ | 31011 |

```text
── Recipient (payer) ────────────────────────────────────────────────
New ──ReceiveInvoic──► InvoicReceived ──[valid]──► ValidationPassed
                                       ╰─[invalid]──► Rejected
ValidationPassed ──SettleInvoice──► Settled     ⇢ REMADV 33001 Zahlungsavis
                 ╰─DisputeInvoice──► Disputed   ⇢ REMADV 33002 / 33003 / 33004

── Issuer ───────────────────────────────────────────────────────────
New ──SendInvoic──► InvoicSent   ⇢ INVOIC (the message SendInvoic carries)
InvoicSent ──ReceiveRemadv 33001──► PaymentConfirmed
           ╰─ReceiveRemadv 33002/3/4──► PaymentDisputed

── Payer, after its REMADV was refused ──────────────────────────────
Disputed ──ReceiveComdis 29001──► ComdisRejected

InvoicReceived / ValidationPassed ──settlement window lapses──► FristAbgelaufen
```

- Settlement is all or nothing: only 33001 confirms, and 33002/33003/33004 are
  Abweisungen. A dispute carries a `RemadvAntwort` (`SG7 AJT`: code +
  Entscheidungsbaum) whose shape picks the PID.
- Deadlines are never cancelled: a window firing after the answer is absorbed;
  one firing on an unanswered invoice records `FristAbgelaufen`, and the invoice
  still accepts its REMADV.
- `SendInvoic` carries the INVOIC the transport boundary built and validated;
  the workflow builds nothing and enqueues it in the write that records
  `InvoicSent`.
- `InvoicData` keeps `bestellung_ref` (`SG1 RFF+ACE`) and `rechnungstyp`
  (`IMD+7081`) beside the BO4E `Rechnung`.

## Sources

The PID overview 4.0 identifies the original invoice types in rows 12760, 21530, 21650, 23630, 23740, 31260, 32600, 36240, 36350 and 38840.

- INVOIC AHB 1.0
- [REMADV AHB 1.0a, ch. 3](https://www.bdew-mako.de/api/downloadFile/11949)
- [COMDIS AHB 1.0h, pp. 7–8](https://www.bdew-mako.de/api/downloadFile/11920)

Operator reference: [invoicd](https://hupe1980.github.io/mako/docs/services/invoicd/) ·
API: <https://docs.rs/mako-invoic>

License: MIT OR Apache-2.0
