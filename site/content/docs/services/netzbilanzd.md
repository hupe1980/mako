+++
title = "netzbilanzd Operator Guide"
description = "Settle network charges and Redispatch Ausfallarbeit with netzbilanzd, and file MaBiS Summenzeitreihen, profile Marktlokationen included, with the BIKO."
weight = 25
+++
`netzbilanzd` settles, checks and dispatches every invoice a network operator owes its
counterparties, carries the Redispatch 2.0 cost sheets, and files the MaBiS Summenzeitreihen
(MSCONS 13003) with the BIKO.

**Port:** `:8680` · **Role:** NB / GNB (and MSB for PID 31009) ·
**Storage:** PostgreSQL — `invoice_drafts`, `invoice_number_seq`, `abschlag_verrechnungen`,
`kostenblatt_records`, `fremdkosten_records`, `submission_runs`, `submission_series`,
`submission_malo_log`, `pruefmitteilung`

1. TOC
{:toc}

---

## How do I review a hydrogen balance? {#hydrogen-balances}

Configure the WMGV sender and the BKV recipient for this tenant under `[hydrogen]`.
For example, the published fixtures use these participant codes.

```toml
[hydrogen]
sender = "9700600000000"
recipient = "9700100000000"
```

Both are 13-digit hydrogen market partner codes. Use production OIDC and grant the reviewer the `BKV` role.
Set `"hydrogenBalances": true` in the Desk runtime `config.json` to show **Wasserstoffbilanz**.

Open **Wasserstoffbilanz**, choose the operator-supplied ContinuousBalancing v0.9 JSON file (UTF-8, up to 1 MiB)
and bookmark the resulting receipt. Each series shows the quantities, periods and quality
reported by the sender. The service checks the declared parties against its configuration. For offline Rust integrations, `hydrogen_market_messages::MarketMessage::parse` also reads preliminary and final post-monthly differences. The Desk import accepts ContinuousBalancing. Its provenance is a local
file supplied by the operator.

Reimporting a valid file opens the same receipt. A later data timestamp creates a new revision. If two files
disagree for the same cluster, account and data timestamp, the first receipt remains available.
Check the conflicting file with the sender. If the sender marks a zero cumulative balance as **Causer**, request a corrected file. An existing receipt still shows the recorded designation. [BALANCING v0.9, section 3](https://github.com/H2-Market-Specifications/h2-market-message-specifications/blob/5d26d1d139a0de54950c53400e05c53a14e7c390/schemas/messages/balancing/v0.9/README.md)

Account identifiers may use up to 512 UTF-8 bytes. Numeric literals accept up to 128 characters and exponents from −128 to 128.
[THE guide, § 9.3, p. 62](https://tradinghub.eu/Portals/0/Leitfaden_Wasserstoff_v0.9.pdf) ·
[Versioned message specification and examples](https://github.com/H2-Market-Specifications/h2-market-message-specifications/tree/5d26d1d139a0de54950c53400e05c53a14e7c390/schemas/messages/balancing/v0.9)

## Architecture

### The billing lifecycle

```mermaid
sequenceDiagram
    participant ERP as ERP / Operator
    participant nd as netzbilanzd :8680
    participant marktd as marktd :8180
    participant chk as invoic-checker
    participant makod as makod :8080
    participant LF as LF / MSB / LFG

    ERP->>nd: POST /api/v1/billing/run
    nd->>marktd: MMM prices · Lastprofil (only what the request left open)
    nd->>nd: grid_billing::settle_{nne,mmm,msb,gas_awh}
    nd->>nd: allocate rechnungsnummer (row-locked, in-transaction)
    nd->>chk: check the rendered Rechnung (periods · arithmetic · totals · Umsatzsteuer)
    chk-->>nd: CheckReport { outcome, findings }
    nd->>nd: INSERT invoice_drafts + outbox event (one transaction)
    nd-->>ERP: 201 { drafts: [{ rechnungsnummer, check_outcome, findings, warnings }] }

    ERP->>nd: PUT /api/v1/billing/drafts/{id}/dispatch
    nd->>nd: merge Fremdkosten into Rechnung.fremdkosten
    nd->>chk: re-check the document as amended
    alt outcome ≠ Dispute
        nd->>makod: ForwardCommand (marktrolle NB, or MSB for 31009)
        makod->>makod: build + validate the INVOIC, spawn the issuing process
        makod->>LF: INVOIC 31001 / 31002 / 31004 / 31005 / 31006 / 31009 / 31011 (EDIFACT over AS4)
        makod-->>nd: { process_id }
        nd->>nd: status = dispatched
    else outcome = Dispute
        nd-->>ERP: 422 with the disputing findings
    end

    LF->>makod: REMADV
    makod-)nd: POST /api/v1/webhooks/remadv (HMAC-verified)
    alt 33001 — Zahlungsbestätigung
        nd->>nd: status = paid
    else 33002 / 33003 / 33004 — Abweisung
        nd->>nd: status = disputed, ERC code recorded
    end
```

### Integration topology

```mermaid
graph LR
    ERP([ERP / Operator])
    nd[netzbilanzd :8680]
    marktd[(marktd :8180)]
    edmd[(edmd :8380)]
    makod[makod :8080]
    agent[netzbilanz-agent<br/>agentd :9580]

    ERP -->|settle · dispatch · correct| nd
    nd -->|MMM prices · Lastprofil| marktd
    nd -->|imbalance · Lastgang| edmd
    nd -->|INVOIC · MSCONS 13003| makod
    nd -.->|CloudEvents via outbox| ERP
    nd -.->|CloudEvents| agent
```

---

## What it issues

| PID | Document | Direction | `billing_type` | Regulatory basis |
|---|---|---|---|---|
| 31001 | Abschlagsrechnung Netznutzung (payment on account) | NB → LF | `abschlag` | INVOIC AHB 1.0b · §14 Abs. 5 UStG |
| 31002 | NN-Rechnung (Netznutzungsentgelt + Konzessionsabgabe) | NB → LF | `nne` | StromNEV §§17/21 · GasNEV §15 · KAV §2 |
| 31005 | Mindermenge — the NB's Forderung | NB → LF | `mmm` | GPKE (BK6-24-174) Teil 1 Kap. 8.4 · GaBi Gas 2.1 (BK7-24-01-008) |
| 31006 | Mehrmenge — the NB's selbst ausgestellte Rechnung, the LF's Guthaben, stated positive | NB → LF | `mmm` | INVOIC AHB 1.0b Kap. 3 · BDEW-AWH Mehr-/Mindermengen V2.1 Kap. 6.5.2 |
| 31009 | MSB-Rechnung (Messstellenbetrieb) | **MSB → NB / LF / ESA** | `msb` | §30 MsbG |
| 31011 | Rechnung sonstige Leistung (AWH Sperrprozesse) | GNB → LFG | `gas_awh` | GeLi Gas 3.0 (BK7-24-01-009) Kap. 5.4 |

Every document is an INVOIC; the [PID](@/docs/architecture/domain-model.md#prufidentifikator-pid)
names which kind. Two properties cost money when missed:

- **The Sparte is not in the PID.** Strom and Gas share 31002 and 31005, so every settlement
  states its `sparte`. It decides whether the Arbeit position cites StromNEV §21 or GasNEV §15,
  whether the EnFG levies are billed, and what `Rechnung.sparte` says on the wire.
- **PID 31009 runs MSB → NB / LF / ESA** in all seven Anwendungsfälle (*Anwendungsübersicht der
  Prüfidentifikatoren* 4.0, pp. 46–68). Use the configured Strom MSB’s MP-ID as `sender_mp_id`.

makod builds the INVOIC from the dispatched `Rechnung` and refuses one the AHB cannot carry —
`422 invoic_nicht_darstellbar`, the MIG places in `places` ([makod: Issuing the
INVOIC](@/docs/services/makod.md#issuing-the-invoic)). What the AHB requires beyond the
settlement comes from three places:

| Fact | INVOIC place | Source |
|---|---|---|
| Firmenname, Anschrift, USt-ID of both parties | `NAD+MS` / `NAD+MR`, `SG3 RFF` | marktd's partner record (`geschaeftspartner`), read at dispatch |
| Lieferanschrift, MaLo-ID, Energierichtung | `NAD+DP`, `LOC+172`, `IMD` DE 7009 | marktd's Marktlokation (`data`), read at dispatch |
| Rechnungstyp | `IMD` DE 7081 | `cadence` — required on an NN-Rechnung |
| Artikel-ID per charge (Strom) | `LIN` DE 7140 `Z09` | `artikel_ids` on the `nne` settlement, keyed by position kind |
| Lieferschein-MSCONS (Strom) | `SG1 RFF+ACE` | `lieferschein_ref` on the `nne` settlement |
| Preise des Netzbetreibers (Strom, period from 01.01.2026) | `SG1 RFF+Z56` | `preise_mp_id`, else `nb_mp_id` |
| Sperrauftrag (31011) | `SG1 RFF+ACE`, `IMD++Z43` | `auftrag_ref` on the `gas_awh` settlement |
| Ausführungsdatum (31011) | `DTM+203` | `ausfuehrungsdatum` on the `gas_awh` settlement |
| Angebot or Bestellung (31009 to a LF / an ESA) | `SG1 RFF+ACE` | `bezugsdokument` on the `msb` settlement |
| Day prices and Artikel-IDs (31009, period from 01.01.2024) | `PRI` `DAY`, `LIN` `Z09` | `tagespreise` and `artikel_ids` on the `msb` settlement |

Gas NNE, Abschlag and MMM positions carry their BDEW-Artikelnummer (`Z01`) from the
settlement, an AWH position the Artikel-ID its input states. A fact the table names as
required and the request omits is refused at drafting, each named; a party or a Marktlokation
marktd does not record is refused at dispatch, naming the record. A Stornorechnung goes out
with its original's Rechnungstyp and Rechnungsdatum (`DTM+171`), a Rechnung für Sperren
without a Zeitraum (the 31011 column lists one only on the Blindarbeitrechnung).

The settlement states what the INVOIC carries:

- **A position's net is in cents**, rounded once, kaufmännisch, from the stated quantity
  and unit price, and the totals are the sum of those nets: `MOA+203` DE 5004 carries `[930]`
  „max. 2 Nachkommastellen" (INVOIC AHB 1.0b, S. 20).
- **A charge priced per month or day** states the count `1` `H87` at `QTY+47` and the time at
  `QTY+136` (MIG 2.8e 00035/00036, S. 42 f.), with the price per that unit.
- **A Mehr-/Mindermenge is whole kWh** (`QTY+47` `[937]`, S. 40), rounded kaufmännisch
  before it is priced, and one leg per document: the MMM is a Lieferung, so the Mindermenge
  goes out as 31005 and the Mehrmenge as 31006 (INVOIC AHB 1.0b Kap. 3, S. 5), both from
  the NB to the LF (PID-Übersicht 4.0). A period before 01.07.2018 is refused.

---

## Regulatory baseline (2026)

**StromNZV and GasNZV ceased to apply with the end of 31.12.2025** (Art. 15 Abs. 4 resp.
Abs. 6 of the Gesetz v. 22.12.2023, BGBl. 2023 I Nr. 405). The successor competence is
§20 Abs. 3 EnWG, exercised through BNetzA Festlegungen — for MMM Strom that is
**GPKE (BK6-24-174) Teil 1 Kap. 8.4**, for MMM Gas **GaBi Gas 2.1 (BK7-24-01-008)**.

Consequently MMM prices come from the VNB (GPKE Kap. 8.4 Nr. 3: *"Der Betreiber von
Elektrizitätsverteilernetzen berechnet für Jahresmehr- und Jahresmindermengen auf Grundlage der
monatlichen Marktpreise einen einheitlichen Preis."*), and the Konzessionsabgabe is KAV §2, its
rate bands keyed on the municipality's inhabitant count.

### The network levies (EnFG)

Three levies ride on the Strom Netzentgelt; `netzbilanzd` adds them to every Strom NNE
settlement and to no Gas settlement:

| Levy | 2026 (A′) | 2027 (A′) | Basis |
|---|---|---|---|
| Aufschlag für besondere Netznutzung (§19 StromNEV-Umlage) | 1.559 ct/kWh | 2.027 ct/kWh | §19 Abs. 2 StromNEV |
| Offshore-Netzumlage | 0.941 ct/kWh | 1.143 ct/kWh | §17f EnWG until 31.12.2026, §17i EnWG after |
| KWKG-Umlage | 0.446 ct/kWh | 0.451 ct/kWh | §26 KWKG |

Corrections use the delivery year's published rates back to 2023. The final 2027 Aufschlag für besondere Netznutzung is 2.027 ct/kWh for group A′. [ÜNB rate for 2027](https://www.netztransparenz.de/de-de/Erneuerbare-Energien-und-Umlagen/Sonstige-Umlagen/Aufschlag-f%C3%BCr-besondere-Netznutzung-19-StromNEV-Umlage/%C3%9Cbersicht-Aufschlag-f%C3%BCr-besondere-Netznutzung/Aufschlag-f%C3%BCr-besondere-Netznutzung-2027)

The §19 StromNEV levy has an A′/B′/C′ schedule (B′ capped at 0.050, C′ at 0.025 ct/kWh); set
`letztverbrauchergruppe` to bill a privileged band. Offshore- and KWKG-Umlage are published at
the non-privileged rate only; a privilege under §§ 21 ff. EnFG is granted per Entnahmestelle, so
supply it via `offshore_umlage_ct_per_kwh` / `kwkg_umlage_ct_per_kwh`.

B′ and C′ apply „für Strommengen über 1 000 000 kWh" at one Entnahmestelle, so the year's first
GWh carries A′. Supply `enfg_jahresvorverbrauch_kwh` (kWh consumed there earlier in the year); a
period straddling the boundary bills **two** §19 positions. Omitted, the period is billed as if
it opened the year, with `ENFG_VORVERBRAUCH_MISSING`.

Each calendar year of a period is priced at its own year's rates: a period crossing 1 January
carries every levy as one position per year, the quantity split by days, and the new year's
1-GWh threshold opens at zero. A levy with neither a tabled rate nor an override for a year of
the period refuses the settlement, naming each missing levy and year — the ÜNB publish the next
year's rates „bis zum 25. Oktober eines Kalenderjahres" (§ 11 EnFG), and until a year is tabled
its rates are supplied as overrides. An override is one rate, so a period crossing 1 January
that carries one is refused and has to be split at the year boundary.

### The §30 MsbG Preisobergrenze is derived, not asserted

§30 Abs. 1 MsbG states five Nummern, each a disjunction over facts about the metering point
(Jahresstromverbrauch, installierte Leistung, a §14a EnWG Vereinbarung). `messstellen_kategorie`
carries those **facts**, not a band:

```json
{
  "messstellen_kategorie": {
    "Pflichteinbau": {
      "jahresverbrauch_kwh": "18000",
      "steuerbare_verbrauchseinrichtung": true
    }
  },
  "entgeltschuldner": "Letztverbraucher"
}
```

The engine walks the Nummern top down, so a point meeting several takes the highest and a request
cannot pick its ceiling. `{"OptionalerEinbau": null}` is §30 Abs. 3 (30 EUR each side). With no
fact supplied, Nr. 5 applies — a Pflichteinbaufall exists only above 6 000 kWh (§29 Abs. 1).

### Umsatzsteuer

Every invoice states its tax (§14 Abs. 4 Nr. 8 UStG). The treatment follows what is supplied:

| Settlement | Nature | Treatment |
|---|---|---|
| NNE, MSB, Gas AWH | *sonstige Leistung* | 19 %. UStAE 13b.3a excludes "die Bereitstellung und Unterhaltung des Netzes" from §13b |
| MMM Strom / Gas | **Lieferung** of the commodity | 19 %, or reverse-charged under §13b Abs. 2 Nr. 5 Buchst. b |

§13b Abs. 5 is asymmetric: for Elektrizität supplier **and** recipient must hold §3g status, for
Gas über das Erdgasnetz the recipient alone (evidenced by a *USt 1 TH*, UStAE 13b.3a). An MMM
settlement therefore carries both facts:

```jsonc
"wiederverkaeufer": { "leistender": true, "empfaenger": true }
```

Tax shown on a reverse-charge invoice is owed under §14c Abs. 1 UStG and gives the recipient no
Vorsteuerabzug. The pre-dispatch gate refuses an invoice with no tax block and a reverse-charge
invoice that states tax.

**Rate windows.** The departures from 19 % the engine knows:

| Window | Rate | Applies to | Basis |
|---|---|---|---|
| 01.07.2020 – 31.12.2020 | 16 % | every supply | §28 Abs. 1–3 UStG a. F. |
| 01.10.2022 – 31.03.2024 | 7 % | gas through the Erdgasnetz | §28 Abs. 5 UStG |

The gas reduction reached the Lieferung, not the network: a Gas MMM in that window is 7 %, a
Netznutzung Gas invoice 19 %. A delivery period straddling a rate change is refused.

### Mehr-/Mindermengen sign convention

Named from the network operator's side, which inverts the intuitive reading:

| Measurement vs profile | Quantity | Money |
|---|---|---|
| measured **<** profiled | ungewollte **Mehrmenge** | NB vergütet → credit |
| measured **>** profiled | ungewollte **Mindermenge** | NB stellt in Rechnung → charge |


---

## Settling an invoice

A billing run carries an issue date, an optional due date, an optional Rechnungskreis and up to **1 000
positions** (one MaLo, one period, one settlement each), all in **one transaction**. The
settlement is a **tagged union** on `billing_type`; a field belonging to another kind is a `422`.

```bash
curl -X POST http://localhost:8680/api/v1/billing/run \
  -H "Content-Type: application/json" \
  -d '{
    "invoice_date": "2026-02-01",
    "due_date": "2026-03-03",
    "rechnungskreis": "NNE",
    "positions": [{
      "malo_id": "51238696012",
      "period_from": "2026-01-01",
      "period_to": "2026-01-31",
      "cadence": "Monatsrechnung",
      "settlement": {
        "billing_type": "nne",
        "nb_mp_id": "9900357000004",
        "lf_mp_id": "9900012345678",
        "sparte": "Strom",
        "arbeitspreis": { "Einheitlich": { "menge_kwh": "1500", "preis_ct_per_kwh": "3.5" } },
        "leistungspreis": {
          "spitzenleistung_kw": "40",
          "preis_eur_per_kw": "12.50",
          "system": { "MONAT": { "monate": "1" } }
        },
        "konzessionsabgabe": {
          "satz_ct_per_kwh": "0.11",
          "klasse": "Sondervertragskunde",
          "durchschnittspreis_ct_per_kwh": "24.80"
        },
        "netzebene": "Niederspannung",
        "jahresarbeit_kwh": "18000",
        "tariff_sheet_id": "Preisblatt-NNE-2026-Q1",
        "artikel_ids": {
          "NneArbeit": "1-03-7-005",
          "NneLeistung": "1-03-7-004",
          "Konzessionsabgabe": "1-08-3-001",
          "KwkgUmlage": "1-10-1-001",
          "OffshoreNetzumlage": "1-10-2-001",
          "Sect19StromNevUmlage": "1-10-4-001"
        },
        "lieferschein_ref": "LS-2026-000417"
      }
    }]
  }'
```

```jsonc
{
  "drafted": 1,
  "drafts": [{
    "draft_id": "550e8400-…",
    "malo_id": "51238696012",
    "rechnungsnummer": "NNE-2026-000001",
    "pid": 31002,
    "sparte": "STROM",
    "check_outcome": "Ok",
    "check_findings": [],
    "settlement_warnings": [],
    "netto_eur":     "598.35",
    "steuer_eur":    "113.69",
    "brutto_eur":    "712.04",
    // gross less the Abschläge this invoice settles — see "Abschläge" below
    "zu_zahlen_eur": "712.04"
  }]
}
```

The Artikel-IDs are the Netznutzungspreisblatt's (Codeliste der Artikelnummern und Artikel-ID
5.6): `1-03-7-005` / `1-03-7-004` Monatsleistungspreissystem Niederspannung, Arbeitspreis and
Leistungspreis for a month of 31 days (Kap. 3.1.3); `1-08-3-001` Höchstbetrag der
Konzessionsabgabe für Sondervertragskunden (Kap. 3.1.8); `1-10-1-001`, `1-10-2-001`,
`1-10-4-001` the KWKG-, Offshore- and § 19-Aufschläge for nicht privilegierte Letztverbraucher
(Kap. 3.1.10).

### `leistungspreis.system` — which Leistungspreissystem the Preisblatt states

§ 17 Abs. 2 StromNEV: „Das Jahresleistungsentgelt ist das Produkt aus dem jeweiligen
Jahresleistungspreis und der Jahreshöchstleistung", with no pro-rating. Abs. 8 presupposes a
Monatsleistungspreissystem, published in the Netzbetreiber's Preisblatt. `system` selects:

| Value | Billed as | Use on |
|---|---|---|
| `"JAHR"` (**default**) | Jahresleistungspreis × Jahreshöchstleistung (§ 17 Abs. 2 Satz 2) | a yearly settlement |
| `{ "MONAT": { "monate": "1" } }` | Höchstleistung × Monate × Monatsleistungspreis (§ 17 Abs. 8) | a monthly or quarterly settlement |

A monthly invoice that omits `system` bills the whole year's demand charge and raises
`JAHRESLEISTUNGSPREIS_UNTERJAEHRIG`; `MONATSLEISTUNGSPREIS_MONATE_MISMATCH` fires when `monate`
and the period length disagree by more than a month.

### The Zahlungsziel

The payment term is the Netzbetreiber's own: `zahlungsziel_werktage` counts Werktage from the
Rechnungsdatum and has **no default** — unset, or below 10, the boot is refused. A request may
state its own `due_date` instead. Either way the drafted invoice runs through `invoic-checker`
first, and a breach of a published bound is a `422` (`zahlungsziel_unzulaessig`) before an invoice
number is spent:

| Bound | Applies to | Source |
|---|---|---|
| at least 10 WT after receipt | 31001, 31002, 31003, 31009 with a fälliger Betrag ≥ 0 | „Das Zahlungsziel darf 10 WT nach Empfang der Rechnung nicht unterschreiten" — GPKE Teil 2 Kap. 3.3.2 Nr. 1 (S. 90) |
| at least 10 WT after the Rechnungsdatum | 31005 with a fälliger Betrag ≥ 0; 31007; 31001–31003 in Gas | INVOIC AHB 1.0b `SG8 DTM+265` `[24]` (S. 16, S. 39) |
| at most 10 WT after the Rechnungsdatum | a Rückerstattung on 31001, 31002, 31005, and on 31003 in Gas; 31006 and 31008 always | INVOIC AHB 1.0b `SG8 DTM+265` `[25]` (S. 16, S. 39); `E_0406` Prüfschritt 34, EBD 4.3 Kap. 6.10.1 (S. 108) |

The recipient's Sparte is the invoice's: it holds one MP-ID per Rolle and Sparte (BDEW-AWH
Identifikatoren V1.2, Kap. 2.1). A configured term longer than 10 WT does not reach a Rückerstattung: such an invoice
falls due on the tenth Werktag after its Rechnungsdatum. A Stornorechnung (31004 on the wire)
carries neither bound. The drafting check counts the receipt from the Rechnungsdatum; dispatch
counts it from the day the invoice leaves and refuses a draft that has since fallen short.

### Invoice numbers are allocated here

§14 Abs. 4 Nr. 4 UStG requires an *einmalig vergebene, fortlaufende* number, so the caller
supplies only the series (`rechnungskreis`). The number comes from `invoice_number_seq` under a
row lock inside the drafting transaction: a rolled-back run consumes none, a reused one is refused
by a unique index, and the counter restarts per tenant, series and calendar year. Numbers read
`NNE-2026-000001`, or `2026-000001` with no series.

### Read the warnings

`check_findings` come from `invoic-checker` (the library the receiving LF runs);
`settlement_warnings` record what the engine could not do. Both are stored on the draft. Watch
`KA_ABOVE_KAV_MAXIMUM` — KAV §2 rates are Höchstbeträge per group (ct/kWh):

| `klasse` | Strom | Gas |
|---|---|---|
| `Sondervertragskunde` (§2 Abs. 3) | 0.11 | 0.03 |
| `Schwachlast` (§2 Abs. 2) | 0.61 | — |
| `Tarifkunde`, Gemeinde ≤ 25 000 | 1.32 | 0.22 (0.51 nur Kochen/Warmwasser) |
| `Tarifkunde`, ≤ 100 000 | 1.59 | 0.27 (0.61) |
| `Tarifkunde`, ≤ 500 000 | 1.99 | 0.33 (0.77) |
| `Tarifkunde`, > 500 000 | 2.39 | 0.40 (0.93) |
| `Exempt` (§2 Abs. 4 Strom / Abs. 5 Gas) | — | — |

`Exempt` means no Konzessionsabgabe is due, so no position is billed. The rate and the group
travel in one value, so the ceiling check cannot be skipped.

#### The group is a consequence, not a label

KAV § 2 Abs. 7: a Niederspannungslieferung is a Tariflieferung „es sei denn, die gemessene
Leistung des Kunden überschreitet in mindestens zwei Monaten des Abrechnungsjahres 30 Kilowatt
**und** der Jahresverbrauch beträgt mehr als 30.000 Kilowattstunden". State the facts in
`konzessionsabgabe.niederspannung` and a disagreeing group raises
`KA_GRUPPE_WIDERSPRICHT_KAV_ABS7`:

```json
"konzessionsabgabe": {
  "satz_ct_per_kwh": "0.11",
  "klasse": "Sondervertragskunde",
  "niederspannung": { "monate_ueber_leistungsgrenze": 5, "jahresverbrauch_kwh": "90000" },
  "durchschnittspreis_ct_per_kwh": "24.80"
}
```

`leistungsgrenze_kw` / `verbrauchsgrenze_kwh` carry lower limits agreed under Satz 4 (default
30 kW / 30 000 kWh).

#### Two rules forbid a Konzessionsabgabe outright

Neither is a ceiling — a rate inside the Höchstbetrag is still unlawful:

| Warning | Rule | Fact it needs |
|---|---|---|
| `KA_UNTER_GRENZPREIS` | § 2 Abs. 4 (Strom) resp. Abs. 5 Nr. 2 (Gas) — a Sondervertragskunde whose Durchschnittspreis im Kalenderjahr lies **under** the Grenzpreis | `konzessionsabgabe.durchschnittspreis_ct_per_kwh`; the Grenzpreis from marktd (Strom) or `grenzpreis_ct_per_kwh` (Gas), ct/kWh ohne USt |
| `KA_GAS_UEBER_GRENZMENGE` | § 2 Abs. 5 Nr. 1 — Gas above **5 Millionen kWh** je Jahr und Abnahmefall | none — read off `jahresarbeit_kwh` |

The customer's Durchschnittspreis is the caller's (`durchschnittspreis_ct_per_kwh`, „unter
Einschluß des Netznutzungsentgelts"). The **Strom** Grenzpreis is read from marktd: KAV § 2
Abs. 4 makes „der in der amtlichen Statistik des Bundes jeweils für das vorletzte Kalenderjahr
veröffentlichte Wert ohne Umsatzsteuer" maßgeblich, so a 2027 settlement reads
`kav_grenzpreis_strom` for 2025 ([marktd Referenzreihen](@/docs/services/marktd.md#referenzreihen)).
With no value loaded the run is refused `422 referenzwert_fehlt`, naming the series and the
year; a period spanning 1 January is refused `grenzpreis_jahr_uneindeutig`. A
`grenzpreis_ct_per_kwh` stated for Strom is a Grenzpreis the Versorgungsunternehmen and the
Gemeinde agreed — Satz 3 admits only „höhere Grenzpreise", so one below the published value is
refused `grenzpreis_unter_veroeffentlichtem`. The **Gas** Grenzpreis (Abs. 5 Nr. 2: 1,50 ct/kWh
scaled by Durchschnittserlöse) is not derived here and stays the caller's
`grenzpreis_ct_per_kwh`. A Sondervertragskunde charged a Konzessionsabgabe without both figures
is refused (`GrenzpreisvergleichFehlt`): the prohibition cannot be ruled out without them.
`KA_UNTER_GRENZPREIS` is an `Error`.

### §14a EnWG

BK8-22/010-A numbers three modules; `ArbeitspreisModell` holds one at a time:

| Module | Mechanism | Shape |
|---|---|---|
| **Modul 1** | pauschale Reduzierung — a flat annual amount credited for the period's days (each calendar year at its own length), not a rate change; one position per year at the day rate, `NneModul1Pauschale` in `artikel_ids` (`1-02-0-015` €/Tag in the Grundpreis-/Arbeitspreissystem, Codeliste 5.6 Kap. 3.1.2) | `Modul1Pauschal { basis, pauschale_eur_pro_jahr }` |
| **Modul 2** | prozentuale Reduzierung of the controllable device's own Arbeitspreis; scales with consumption, and needs that device separately metered | `Modul2ProzentualeReduzierung { basis, reduktion }` |
| **Modul 3** | zeitvariable Netzentgelte in three Tarifstufen, opt-in since 01.04.2025 | `Modul3ZeitVariabel { ht, st, nt }` |

```jsonc
"arbeitspreis": { "Modul3ZeitVariabel": {
  "ht": { "menge_kwh": "600", "preis_ct_per_kwh": "4.20" },
  "st": { "menge_kwh": "100", "preis_ct_per_kwh": "3.00" },
  "nt": { "menge_kwh": "400", "preis_ct_per_kwh": "1.50" }
}}
```

All three bands are required; a band with no energy carries `menge_kwh: "0"`. The Modul-2
`reduktion` is **pinned to 0.40**: BK8-22/010-A Tenor 2. b) fixes the reduced Arbeitspreis at
40 % of the Niederspannungs-Arbeitspreis ohne Leistungsmessung, so every other value is refused.
Modul 1 + Modul 3, the one permitted pair, is not representable in one settlement.

**Data sources.** Band quantities come from `edmd GET /api/v1/billing-period/{malo_id}`
(HT/NT OBIS registers); band prices from the `PreisblattNetznutzung`
(`zeitvariable_preispositionen`) in `marktd`.

### A fifth Arbeitspreis shape that is not a §14a module

```jsonc
"arbeitspreis": { "SpotpreisNetzentgelt": { "intervalle": [
  { "period_from": "2026-01-15T11:00:00Z", "period_to": "2026-01-15T11:15:00Z",
    "menge_kwh": "1.25", "nne_rate_ct_per_kwh": "2.00",
    "epex_spot_ct_per_kwh": "1.10" }
] } }
```

`SpotpreisNetzentgelt` bills one rate per dispatch interval under the Netzbetreiber's own
`PreisblattNetznutzung` formula; the rates arrive already derived.

### §19 Abs. 2 StromNEV — individuelle Netzentgelte

Distinct from the §19 Umlage. An agreed individual charge (`sect19`) replaces Arbeits- and
Leistungspreis and touches neither the Konzessionsabgabe nor the levies:

| Form | Qualification | Floor, as a share of the published charge |
|---|---|---|
| `AtypischeNetznutzung` (Satz 1) | annual peak predictably in the low-load window | 20 % |
| `IntensiveNetznutzung` (Satz 2) | Benutzungsstundenzahl **≥** 7 000 h **and** consumption **>** 10 GWh | 20 % from 7 000 h · 15 % from 7 500 h · 10 % from 8 000 h |

Hours are inclusive („erreicht mindestens"), energy is not („übersteigt"): exactly 10 GWh does
not qualify. The agreed percentage is an input and may not fall below the floor.

### Positions by settlement type

| Settlement | Positions |
|---|---|
| NNE | Arbeit (flat, or one per §14a module) · Leistung (RLM) · Gas Grundpreis (§15 Abs. 7 GasNEV) · Gas Kapazitätsentgelt (§15 GasNEV, pro-rated by calendar days over the actual year length) · Konzessionsabgabe · the three EnFG levies (Strom only) · Blindmehrarbeit |
| MMM | Mehrmengen (Gutschrift, negated) · Mindermengen |
| MSB | Grundgebühr Messstellenbetrieb · Messdienstleistung, together capped by the §30 Abs. 1 MsbG Preisobergrenze (with `messstellen_kategorie`, periods ending from 01.01.2025) · Steuerungseinrichtung am Netzanschlusspunkt, capped separately at 50 EUR brutto/Jahr (§30 Abs. 2) |
| NNE (privileged) | the §19 Aufschlag splits into two positions where the period straddles the EnFG 1-GWh boundary |
| Gas AWH | one per chargeable action: `anzahl × preis_eur` |

---

## Abschläge and the invoice that settles them

An **Abschlagsrechnung** (PID 31001) is a payment on account. It prices no energy and carries
**exactly one** Positionszeile (INVOIC AHB 1.0b, Änd-ID 26817: *"Eine Abschlagsrechnung kann und
muss genau eine Positionszeile enthalten"*). How the amount was arrived at is recorded:

| `grundlage` | Meaning |
|---|---|
| `Vorjahresverbrauch` | a share of the previous settled period's invoice |
| `Prognose` | a forecast of the period being paid for |
| `Vereinbarung` | a figure fixed in the Lieferantenrahmenvertrag |

### The deduction

The invoice that closes the period lists the Abschläge it settles, by draft ID:

```jsonc
{
  "malo_id": "51238696012",
  "period_from": "2026-01-01", "period_to": "2026-12-31",
  "cadence": "Abschlussrechnung",
  "abschlaege": ["550e8400-…", "6ba7b810-…"],
  "settlement": { "billing_type": "nne", … }
}
```

| Rule | Why |
|---|---|
| Only `zuZahlen` moves; `gesamtnetto` / `gesamtsteuer` stand | §14 Abs. 5 UStG taxed the Anzahlung on receipt; the AHB puts the deduction in `SG50 MOA+113` (*Vorausbezahlter Betrag inkl. USt.*) |
| The amount is the stored Abschlag's gross `MOA+77`, never the request's | AHB rule **[526]** |
| A storniertes or never-dispatched Abschlag is refused | AHB rule **[519]**; nothing was paid on it |
| Each deduction names its invoice (`SG51 RFF+AFL`, `SG51 DTM+3`) | the counterparty can break the total down |
| One Abschlag per MaLo, period and **Rechnungsdatum** (`409` on a same-day duplicate) | a replayed run would otherwise be deducted twice; the double-billing guard itself excludes 31001 |

`zu_zahlen_eur_units` is stored beside the three amounts, so summary, overdue alert and audit
export answer *what are we owed*. A CHECK keeps the deduction directional but lets it pass zero:
settling for less than the Anzahlungen leaves a Guthaben owed back.

### Billing cadence

`cadence` is `IMD+7081` on the wire — a document fact, omitted when unset:

| `cadence` | `IMD+7081` |
|---|---|
| `Abschlagsrechnung` | `ABS` |
| `Abschlussrechnung` | `ABR` |
| `Turnusrechnung` | `JVR` |
| `Monatsrechnung` | `MVR` |
| `Zwischenrechnung` | `ZVR` |

---

## Dispatching

```bash
# Optional: attach typed external costs first.
curl -X PUT http://localhost:8680/api/v1/billing/fremdkosten/{draft_id} -d @fremdkosten.json

curl -X PUT http://localhost:8680/api/v1/billing/drafts/{draft_id}/dispatch
```

Dispatch runs five steps in one transaction:

1. **Name the parties and the Marktlokation** from marktd — see the table above.
2. **Merge the Fremdkosten** into `Rechnung.fremdkosten` (BO4E's first-class field). They are
   informational and change no total; costs the counterparty owes belong in the settlement.
   `PUT /fremdkosten/{draft_id}` answers `409` once the invoice has left `draft`.
3. **Run the outbound BO4E gate** over the merged document
   ([`ensure_conformant`](@/docs/architecture/domain-model.md#the-bo4e-gate)) — this is the one
   document netzbilanzd assembles at runtime from two stored parts.
4. **Re-check the amended document** with `invoic-checker`; `Dispute` blocks the send and returns
   the findings.
5. **Hand it to `makod`** under the idempotency key `netzbilanzd-invoic-{draft_id}`:

   | Field | Value |
   |---|---|
   | `command` | `invoic.nne-abschlag.stellen` (31001) · `invoic.nne.stellen` (31002) · `invoic.mmm.stellen` (31005, 31006) · `wim.msb-rechnung.stellen` (31009) · `invoic.sonstige-leistung.stellen` (31011) |
   | `marktrolle` | `MSB` for PID 31009, `GNB` for 31011 and any gas invoice, `NB` otherwise — checked by `makod` against the licensed roles |
   | `invoice_ref` | the invoice number — what the inbound REMADV correlates on |
   | `sender_mp_id` / `recipient_mp_id` | as the settlement resolved them |
   | `rechnung` | the document, with the parties and the Marktlokation; `makod` reads the PID and the Sparte from it |
   | `payer_role` | on 31009 alone — whom the MSB bills (NB, LF or ESA) |
   | `zugehoeriges_dokument`, `preise_mp_id`, `rechnungstyp`, `ausfuehrungsdatum`, `original_rechnungsdatum` | `RFF+ACE`, `RFF+Z56`, `IMD` where BO4E has no code, `DTM+171` of a Storno |

The commands are Sparte-neutral. Every PID has an issuer-side process in `makod`, 31011 included.

`POST /api/v1/billing/drafts/dispatch-batch` runs the same sequence per draft, each in its
own transaction, and reports `207 Multi-Status` when some refused: one rejection never rolls
back the invoices that already went out.

---

## Correcting

```bash
curl -X POST .../drafts/{id}/storno    -d '{"grund": "Messwertkorrektur"}'
curl -X POST .../drafts/{id}/korrektur -d '{"grund": "Messwertkorrektur", "settlement": { … }}'
```

| Rule | Behaviour |
|---|---|
| A Storno is **recomputed** | the stored settlement input is replayed and negated by `grid_billing::reverse`; the document sets `ist_storno` + `original_rechnungsnummer`, the fields `invoic-checker` stage 0 reads (INVOIC AHB 1.0b Kap. 3.1.2: `SG1 RFF+OI` is Muss on a Stornorechnung) |
| Only a dispatched invoice can be reversed or corrected | `draft` and `rejected` answer `409`; reject a draft and bill again |
| A Korrektur needs the Storno first | it carries the whole corrected amount; `409` until the original is reversed |
| A Korrektur corrects the **same** invoice | changing `settlement_type`, `sparte`, `sender_mp_id` or `recipient_mp_id` is a `422` naming the field |
| The recomputation must match the original | net, Umsatzsteuer **and** gross; a mismatch (a tabled rate corrected since issue) is a `409` naming both figures |
| One Storno per invoice | unique index; Korrekturrechnungen are not limited |

A Korrekturrechnung is a new settlement from corrected inputs through the same engine and checks.
Both carry a `grund` (`grid_billing::KorrekturGrund`: `Rechenfehler`, `Stammdatenkorrektur`,
`RegulatorischeAenderung`, …) and inherit the original's Rechnungskreis. The original is never
mutated; a CHECK requires `original_draft_id` and `korrektur_grund` on corrections only.

---

## Draft lifecycle

```mermaid
stateDiagram-v2
    direction LR
    [*] --> draft : POST /billing/run

    draft --> dispatched : PUT /dispatch<br/>(re-check ≠ Dispute)
    draft --> rejected   : PUT /reject
    draft --> draft      : dispatch blocked<br/>(Dispute)

    dispatched --> paid     : REMADV 33001
    dispatched --> disputed : REMADV 33002 / 33003 / 33004
    disputed   --> paid     : objection resolved, paid without correction

    rejected --> [*] : period reopened for a new run
    paid     --> [*]
```

**REMADV 33001 is the only Zahlungsbestätigung**; 33002–33004 are Abweisungen (33003/33004 the
itemised Strom rejections). A dispute has its own columns (`dispute_erc_code`, `dispute_reason`)
and leaves `check_outcome` — the NB's pre-dispatch evidence — untouched. Rejecting a draft reopens
the period for a new run. REMADV ingest is idempotent: a replay matching the current state answers
`204`. The closing transitions are also reachable directly (Cedar `record-payment`):

| Method | Path | Body | Effect |
|---|---|---|---|
| `PUT` | `/api/v1/billing/drafts/{id}/mark-paid` | `remadv_ref` | `dispatched` or `disputed` → `paid` |
| `PUT` | `/api/v1/billing/drafts/{id}/mark-disputed` | `erc_code`, `reason` | `dispatched` → `disputed` |


---

## Mehr-/Mindermengen

```bash
curl -X POST http://localhost:8680/api/v1/billing/mmm-run/51238696012 \
  -d '{"nb_mp_id":"9900357000004","lf_mp_id":"9900012345678","sparte":"Gas",
       "period_year":2026,"period_month":1,"bilanziert_kwh":"1000.000"}'
```

`bilanziert_kwh` is **required**: it is what the Bilanzkreis was charged from the load profile,
which `edmd` does not hold. `sparte` selects the price series (Trading Hub Europe for Gas, the
BDEW series for Strom) and is passed to `edmd` as the aggregation basis — Gas balances on the
06:00 Gastag.

The cited basis follows the delivery period: to 31.12.2025 `StromNZV §13 Abs. 3` / `GasNZV §25`,
from 01.01.2026 `§20 Abs. 3 EnWG` with BK6-24-174 (Strom) or GaBi Gas 2.1 (BK7-24-01-008) (Gas),
resolved by `grid_billing::regulatory::RegulatoryRegime`; a straddling period warns. Prices are
fetched only when the request leaves them open, memoised per run per `(Sparte, year, month)`, and
stored on the draft so an audit replays the same numbers.

---

## §42b EnWG Gemeinschaftliche Gebäudeversorgung

```bash
curl -X POST http://localhost:8680/api/v1/billing/ggv-nne/{ggv_malo_id} \
  -d '{"nb_mp_id":"…","lf_mp_id":"…",
       "period_from":"2026-01-01","period_to":"2026-01-31",
       "arbeitspreis_ct_per_kwh":"5.50",
       "tenant_consumption":{"51238696781":"450.000","51238696129":"550.000"}}'
```

`tenant_consumption` is required: §42b attributes the Netzentgelt to each tenant Marktlokation,
and an equal split is not an attribution. The building settles in one transaction; the response
reports each tenant's share (summing to 100 %).

---

## Redispatch 2.0

BK6-20-061 §4.2 — the VNB submits a monthly Kostenblatt to the ÜNB by the **15th of the
following month**.

| Method | Path | Description |
|---|---|---|
| `PUT` | `/api/v1/redispatch/kostenblatt/{activation_id}` | Create or update a record |
| `GET` | `/api/v1/redispatch/kostenblatt/{activation_id}` | Every TechnischeRessource under the activation |
| `GET` | `/api/v1/redispatch/kostenblatt?year=&month=&status=` | List a month |
| `POST` | `/api/v1/redispatch/kostenblatt/{activation_id}/compute` | Quantify from `edmd`'s projected feed-in series |
| `GET` | `/api/v1/redispatch/kostenblatt/gaps/{year}/{month}` | Activations registered but never quantified |
| `POST` | `/api/v1/redispatch/kostenblatt/submit/{year}/{month}` | Submit the month's pending records |
| `POST` | `/api/v1/redispatch/verguetung/{activation_id}/compute` | §13a Abs. 2 EnWG compensation |

The stored `kosten_json` is a BO4E `Kosten` built as a struct and passed through
[the outbound gate](@/docs/architecture/domain-model.md#the-bo4e-gate); an operator-supplied
`kosten_json` or `fremdkosten_json` crosses the inbound gate as `Bo4e<Kosten>` and is stored as its
canonical round-trip.

`compute` resolves the dispatched energy in one order and records it in `dispatch_source`:

1. `manual_override` — a verified operator figure;
2. `lastgang_sum` — `edmd`'s projected feed-in series
   (`GET /api/v1/energy/{malo_id}?direction=EINSPEISUNG`) over the exact window `[start, end)`;
3. `einspeisung_tag` — the same series over the whole Europe/Berlin day, only when the window has
   none. For a 15-minute activation this is wrong by up to two orders of magnitude: check
   `dispatch_source` and supply `dispatch_kwh_override`. No Einspeisung that day → `404`.

`coverage_pct` from the projection is logged; a partial window still
yields a figure. `Einsatzkosten = dispatch_kwh × arbeitspreis_eur_per_kwh` is a generated column.

### The redispatch case selects the §13a counterfactual

§13a Abs. 2 measures the curtailed energy differently in the two cases, and the two produce
different figures for the same activation:

| `abwicklung` | Counterfactual | Ausfallarbeit source |
|---|---|---|
| `DULDUNGSFALL` | The NB steered the resource, so what the plant would have produced was never transmitted | the measured `edmd` feed-in series over the window |
| `AUFFORDERUNGSFALL` | The EIV steered to a transmitted schedule, and that schedule *is* the counterfactual | `ausfallarbeit_kwh_override` from that schedule — **required**; the request is refused `422` without it |

The chosen basis travels into the result and its calculation trace.

### Redispatch Ausfallarbeit

Send decimal quantities as strings and quarter-hour timestamps with an explicit UTC offset. All operations below are `POST /api/v1/redispatch/ausfallarbeit/<operation>` and require the tenant’s `compute-ausfallarbeit` permission.

| Operation | Input | Result |
|---|---|---|
| `compute` | `case` (measure, plant, method, rows), `facts`, optional `elections` and `weather` | Selected basis, per-quarter calculation, ignored late reports and total kWh |
| `location` | `trs` of `{tr_id, settlement}`, `connection_kw`, `fed_in_kwh` pairs of timestamp and kWh | TR IDs in result order and the capped location |
| `compare` | `basis` as `{"tr": <compute input>}` or `{"location": {"location": <location input>, "tr_id": "…"}}`, plus `theirs_kwh` timestamp/kWh pairs | Differences, missing quarters, agreement and clearing threshold |
| `kf-bin` | Certified curve points, cut-in/out speeds, measured SCADA samples, sample duration and farm energy | Selected bin, source, loss factor and composite correction |
| `malo-split` | `value`, `key` (`reference_yield`, `site_yield` or `installed_capacity`) and `weights` | Shares in input order |

For `kf-bin`, supply at most one `twelve_month_mean` pair per bin, for example `[[10,"0.8"]]` for 5 m/s. Use bin indices from 0 to 4,294,967,295 and nonnegative factors. Sample duration must be positive. HTTP 422 with code `redispatch_invalid_wind_bin_mean` names the offending `bin`, including when monthly samples supply the correction.

For example, this planned-value TR loses 200 kWh in one quarter hour:

```json
{
  "case": {
    "measure": {"start": "2026-07-14T10:00+02:00", "end": "2026-07-14T10:15+02:00", "direction": "negative"},
    "plant": {"kind": "non_fluctuating", "rated_kw": "1000"},
    "method": "exact",
    "rows": [{"quarter": "2026-07-14T08:00Z", "planned_kw": "800", "limit": {"case": "toleration", "actual_kw": "0"}}]
  },
  "facts": {
    "kind": "non_fluctuating", "model": "planned_value", "metering": {"since": "2020-01-01"},
    "flat_rate_at_publication": false, "weather_measured_at_tr": false,
    "wind_bin_factors_agreed": false, "exact_on_request": false
  }
}
```

Repeated elections of the same effective method are accepted. Conflicting methods for the effective date return HTTP 422.

For fluctuating TRs using an exact, simplified or Wind-Bin method, supply one weather record per Berlin month of the measure, including ramps. Use the first day of the month, for example `{"month":"2026-07-01","evidence":{"origin":"operator","delivered_on":"2026-08-03"}}`. Grid-operator substitute values use `{"origin":"substitute"}` after the delivery deadline. A 422 response explains a method or evidence refusal. Row errors list the affected quarter hours under `issues`. On `location` and location-based `compare`, a member-specific refusal names the affected `tr_id`. A shared feed-in error applies to the whole location. [Settlement rules](@/docs/reference/redispatch.md)

### Redispatch without bilanzieller Ausgleich

From 01.01.2027 to 31.12.2031 a VNB pays the Anlagenbetreiber an **Aufwendungsersatz** for a measure it does not balance itself, that is for a plant in the Prognosemodell. This claim is separate from the §13a compensation above. [BNetzA BK8-26-001-A, Tenor 1–6, pp. 2–5](https://www.bundesnetzagentur.de/DE/Beschlusskammern/1_GZ/BK8-GZ/2026/2026_3-Steller/BK8-26-001/BK8-26-0001-A_Festlegung_DL_BA.pdf)

| Method | Path | Result |
|---|---|---|
| `POST` | `/api/v1/redispatch/aufwendungsersatz/compute` | The payment for one plant, per quarter hour and in total. Stores nothing |
| `PUT` | `/api/v1/redispatch/vorab-information/{year}/{quarter}` | Forms and records the quarter's Ausfallarbeit and its share with a timely Vorab-Information |
| `GET` | `/api/v1/redispatch/vorab-information` | Every recorded version, with its date and publication deadline |
| `GET` | `/api/v1/redispatch/vorab-information/{year}/{quarter}` | The quarter's versions with the adjustments that prove them |
| `POST` | `/api/v1/redispatch/kostenanerkennung/{year}/compute` | The Selbstbehalt and the cost the Erlösobergrenze recognises |

#### How do I calculate the Aufwendungsersatz?

`Ausfallarbeit × (72.5 % ID-AEP + 27.5 % reBAP + 1.35 EUR/MWh)`, summed over the quarter hours and rounded once to the cent. A positive `betrag_eur` goes to the Anlagenbetreiber. A negative one goes to the VNB.

```json
{
  "anwendungsbereich": {
    "am_verteilernetz": true, "bilanzieller_ausgleich_durch_vnb": false,
    "vermarktung_durch_uenb": false, "nur_bahnstromnetz": false
  },
  "viertelstunden": [
    {"beginn": "2027-07-14T10:00+02:00", "ausfallarbeit_kwh": "200",
     "intraday": {"index": "ID_AEP", "eur_mwh": "80"}, "rebap_eur_mwh": "100"},
    {"beginn": "2027-07-14T10:15+02:00", "ausfallarbeit_kwh": "200",
     "intraday": {"index": "ID1_WEIL_ID_AEP_NICHT_BESTIMMBAR", "eur_mwh": "100"}, "rebap_eur_mwh": "-20"}
  ]
}
```

This pays 17.37 + 13.67 = 31.04 EUR.

- Use the ID1 only when too little was traded to form an ID-AEP. If the ID-AEP is merely not published yet, wait for it.
- A missing price is refused with HTTP 422, code `bilanzausgleich_refused`, and the quarter hours are named. So is a plant outside the ruling's scope.
- `ausfallarbeit_kwh` is net of every Nichtbeanspruchbarkeit, and of a marktbedingte Abregelung that was reported before that quarter hour began. `ausfallarbeit/compute` ignores both when the report came after the start of the measure, and lists them under `ignored`. Correct those quarter hours before you send them here.
- A positive measure has negative Ausfallarbeit and is refused, because the ruling does not state how the 1.35 EUR/MWh apply to it.

#### How do I record a quarter?

Send one entry per adjustment of a TR, after the quarter has ended:

```json
{
  "anpassungen": [{
    "tr_id": "D0000000010", "von": "2027-02-01T10:00+01:00", "bis": "2027-02-01T12:00+01:00",
    "ausfallarbeit_kwh": "5000", "vom_vorgelagerten_nb_angefordert": false,
    "vorab_informationen": ["2027-02-01T08:15:00Z"]
  }]
}
```

- `vorab_informationen` holds when each notice **reached** the operator, not when it was created. The last one before the start decides, and it must be at least 30 minutes ahead.
- Adjustments of a TR that follow each other without a gap are one measure, judged at its first quarter hour. Also send the adjustment from the previous quarter if a measure runs over the boundary. It is read for the start only.
- Set `vom_vorgelagerten_nb_angefordert` when an upstream Netzbetreiber requested the measure. Its energy counts in neither figure.
- `veroeffentlichungspflichtig` is true from 10 GWh. Publish by `veroeffentlichung_bis` and keep the figures on your website for at least three years. mako does not publish them for you.
- To correct a quarter, send all its adjustments again. The correction becomes a new version and the first values stay. Publish both with their dates.

#### What does a late notice cost?

Up to 20 % of the year's own Ausfallarbeit may be announced late at no cost. Above that, 3.90 EUR/MWh of the excess are not recognised, for the first time for 2028. `kostenanerkennung` reads the latest version of all four quarters and refuses the year while one is missing, so record a quarter below 10 GWh too. Send the year's paid `aufwendungsersatz_eur`, including payments for measures an upstream Netzbetreiber requested: they are recognised in full.

## MaBiS Summenzeitreihen

**MaBiS** settles electricity Bilanzkreise after the fact. The Netzbetreiber owes the BIKO
(Bilanzkoordinator) one **BK-SZR (Kategorie A)** per Bilanzierungsgebiet, Bilanzkreis and
Zeitreihentyp and month: a ¼-h series summed over its
[MaLos](@/docs/architecture/domain-model.md#malo-vs-melo-the-critical-distinction),
from the Lastgang or a normiertes Profil (BK6-24-174 Anlage 3 Tabelle 1, S. 8). The BIKO forwards it to the BKV
(Kap. 10.9.2 Nr. 3), so nothing goes to the BKV from here. The BG-SZR exists only as
Kategorie B and C and is the ÜNB's. The `mabis` module of `netzbilanzd` files the BK-SZR
when the configuration carries a `[mabis]` section; without one the
`/api/v1/mabis/*` routes are not mounted and no submission is scheduled. Metering comes from
[`edmd`](@/docs/services/edmd.md), master data from
[`marktd`](@/docs/services/marktd.md), and the message leaves through
[`makod`](@/docs/services/makod.md). Strom only — Gas balances under GaBi Gas.

A Summenzeitreihe is an **MSCONS** message, Prüfidentifikator **13003**
("Übertragung Summenzeitreihe", MSCONS AHB 3.2 Kap. 8.3.1). Submission goes out through `makod` as
`mabis.summenzeitreihe.uebermitteln` (Marktrolle `NB`); the BIKO's Datenstatus and the
BKV's Prüfmitteilung it forwards (both IFTSTA 21003) are recorded here, where the
version history lives. The wire message carries the identifying 3-tuple as `LOC`
(MaBiS-Zählpunkt), `DTM+492` (Bilanzierungsmonat, `CCYYMM`) and `DTM+293`
(Versionsangabe, `CCYYMMDDHHMMSSZZZ`), the OBIS-Kennzahl in `SG9 PIA+5` —
`1-1:1.29.0` for Entnahme, `1-1:2.29.0` for Einspeisung (Codeliste der
OBIS-Kennzahlen 2.5c Kap. 3.2) — and one `QTY+220` per settlement slot
bounded by `DTM+163`/`DTM+164`; how `makod` renders the other MSCONS
Anwendungsfälle is in its [operator guide](@/docs/services/makod.md).

```mermaid
flowchart LR
    edmd["edmd :8380<br/>per-MaLo Lastgang<br/>(¼-h register projection)"]
    nd["netzbilanzd :8680<br/>mabis module"]
    marktd["marktd :8180<br/>Bilanzierungen<br/>MaBiS-Zählpunkte"]
    makod["makod :8080<br/>MSCONS command API"]
    biko["BIKO<br/>(Bilanzkoordinator)"]

    subgraph pg["PostgreSQL"]
        runs["submission_runs · submission_series<br/>submission_malo_log · pruefmitteilung<br/>normprofile"]
    end

    edmd -->|"GET /api/v1/energy/{malo_id}"| nd
    marktd -->|"GET /api/v1/bilanzierungen<br/>GET /api/v1/mabis-zp"| nd
    nd -->|"POST /api/v1/commands<br/>mabis.summenzeitreihe.uebermitteln"| makod
    makod -->|"MSCONS 13003 via AS4"| biko
    nd --> pg

    sched["Scheduler<br/>(12. Werktag at 05:00 UTC)"] -->|triggers| nd
    operator["Operator / agentd"] -->|"POST /api/v1/mabis/sync"| nd
```

### One series per Bilanzierungsgebiet, Bilanzkreis and Zeitreihentyp

A run reads every Bilanzierung of the month from `marktd` and assigns each day of each
MaLo to its series. A MaLo that changes its Bilanzkreis on the 11th contributes ten days
to the old one and the rest to the new one.

| Aggregationsverantwortung in `marktd` | What the run does |
|---|---|
| Netzbetreiber | sums the MaLo into its series |
| ÜNB (Kap. 3.9.1.1) | leaves it out and counts it in `uenb_malo_count` |
| ruhend, in Modell 2 (BDEW AWH Modell 2 V1.3 Kap. 1.6.2) | leaves it out and counts it in `ruhend_malo_count` |
| not stated | fails the run and names the MaLo |

A MaLo in another Netzbetreiber's grid, which a tenant that also supplies holds readings of, is
left out and counted in `fremdnetz_malo_count`: the `nb_mp_id` of its grid record in `marktd` is
not `[mabis] sender_mp_id`.

A run files nothing and names what is in the way when:

- a MaLo has no Bilanzkreis, Bilanzierungsgebiet or Zeitreihentyp, or its Bilanzierung changes inside a day
- `edmd` has readings for a MaLo or a day `marktd` has no Bilanzierung for
- a combination has no active MaBiS-Zählpunkt
- a profile MaLo names no Lastprofil or more than one, lacks the quantity its profile is multiplied with, or states it in another unit
- a profile holds no values for the month, or a synthetic one not all twelve months of the year
- a MaLo is balanced as `SLS_TLS` or `SES_TES` (gemeinsam gemessen), which mako does not form

The MSCONS names the series by its **MaBiS-Zählpunkt** alone (`SG6 LOC+172`), so a wrong
one bills another Bilanzkreis. Every combination has its own (Kap. 3.6). Record in `marktd`
each activation the BIKO confirmed; it begins and ends on the first of a month (Kap. 3.7):

```
PUT /api/v1/bilanzierungsgebiete/{eic}/mabis-zp   (NB role, Cedar `write-mabis-zp`)
    { "bilanzkreis": "11XSUEDWESTSTRO8", "zeitreihentyp": "LGS",
      "mabis_zp_id": "DE0004030099000000000000000012345", "aktiviert_ab": "2026-01-01" }
GET /api/v1/mabis-zp?stichtag=2026-05-01          → the Zählpunkte active on that day
```

An active Zählpunkt no MaLo sums into gets a series of zeros (Kap. 3.8.1).

#### Profile Marktlokationen

A MaLo without a Lastgang (`SLS`, `TLS`, `SES`, `TES`) is filed at its agreed quantity times the
normiertes Profil over the divisor of the procedure (Kap. 6.1.1, S. 60–65). Its `Bilanzierung` in
`marktd` names the `lastprofil` and the quantity; the profile's values are yours to form and store,
as you sent them to the Lieferanten:

| `normierung` | For | Quantity in `marktd` | Divisor |
|---|---|---|---|
| `SYNTHETISCH` | SLS, SES | `jahresverbrauchsprognose`, `KWH` | the profile's sum over the calendar year |
| `ANALYTISCH` | SLS, SES | `jahresverbrauchsprognose`, `KWH` | 1 000 000 |
| `PROFILSCHAR` | TLS, TES | `temperaturArbeit`, `KWHK` | 300 |
| `ANHANG_D` | TLS, TES | `temperaturArbeit`, `KWH` | 1 000 000 |
| `REFERENZ_LEISTUNG` | TES | `temperaturArbeit`, `KW` | 1 000 000 |
| `REFERENZ_ARBEIT` | TES | `temperaturArbeit`, `KWH` | 1 000 000 |

```
PUT /api/v1/mabis/profile/{bezeichnung}   (NB role, Cedar `write-mabis-profil`)
    { "zeitreihentyp": "SLS", "normierung": "SYNTHETISCH",
      "version": "2025-11-01T00:00:00Z", "ab": "2026-01-01",
      "werte": ["28.5", …] }              ← one per quarter-hour, whole months on end
GET /api/v1/mabis/profile                 → each profile, its months and the sum of each year
```

A month is read in its highest version. Another procedure or Zeitreihentyp needs a new
Bezeichnung (`409 profile_redefined`), new values a higher version (`409 version_not_higher`),
and a synthetic year sums to 1 000 000 kWh ± 1 % (`422 year_not_normalised`) (Kap. 6.1, S. 58–59).

#### Not filed: DBA and VZR

The BK-SZR (Kategorie A) also contains the Differenzzeitreihe (DBA) and the
Verlustzeitreihe (VZR) (Tabelle 1, S. 8–9). **mako files neither.** Every run says so in
`nicht_enthalten: ["DBA", "VZR"]`: file both with the BIKO from the system that forms
them. The LF-SZR (Kategorie A), which the Netzbetreiber owes each Lieferant, is not filed
either.

### Aggregation is quarter-hourly

MaBiS settles on a **¼-h grid**, so each Lastgang is read from
`GET /api/v1/energy/{malo_id}` — `edmd`'s register projection in the direction of the
Zeitreihentyp, one entry per slot. The BO4E `/api/v1/lastgang` export is not used: on a
dual-tariff MaLo `1-0:1.8.0` and its `1.8.1`/`1.8.2` decomposition would all be
summed. An interval that is not 15 minutes long, a second value for one slot and a negative
value (Kap. 3.8.1) each fail the run.

A slot without a wahrer Wert or an Ersatzwert is filed as zero, as Kap. 3.8.1 (S. 18) orders. The
run counts them in `nullwert_count` and lists the MaLos with the most in `malos_mit_nullwerten`: a
meter that stopped sending reads there, before the BKV objects.

Discovery reads `edmd`'s billing periods for `sparte=STROM` — every MaLo with
readings in the period, 5 000 a page until `weiter` is `null`, so a grid area of
any size is filed whole. An answer that does not say whether it is complete fails
the run. The month's series are read 16 at a time; a MaLo whose read fails is
named in the run's error and nothing is filed. Quality flags map conservatively: anything not
plainly `ABGELESEN` counts as non-measured.

### Versionierung and Datenstatus

A Summenzeitreihe is identified by **(MaBiS-Zählpunkt, Bilanzierungsmonat,
Version)**, and Kap. 3.8.2 requires only that the version ascend: *"Die Version einer
Summenzeitreihe ist jeweils aufsteigend zu vergeben und ist über die gesamte BKA
beizubehalten."* A correction is the same series under a higher version. The
version is a timestamp (`SG6 DTM+293`, format 304); `BGM 1225` is always `9`.

**Datenstatus** is the separate, inbound axis. It is assigned exclusively by the
BIKO (Kap. 3.8.3: *"Der Datenstatus wird ausschließlich vom BIKO vergeben"*) and
arrives via IFTSTA `SG7 STS+Z04`:

| Datenstatus | Meaning |
|---|---|
| `Prüfdaten` | received, not yet accepted for settlement |
| `Abrechnungsdaten` | accepted for the ordinary BKA |
| `Abrechnungsdaten KBKA` | accepted for the Korrekturbilanzkreisabrechnung |
| `abgerechnete Daten` | settled in the BKA |
| `abgerechnete Daten KBKA` | settled in the KBKA |

Settlement uses the **highest version carrying `Abrechnungsdaten`** (or
`Abrechnungsdaten KBKA`). `netzbilanzd` only records what the BIKO sent.

### Fristen (Kap. 3.10, Tabelle 2)

Werktage after the end of the Bilanzierungsmonat, measured at **arrival at the
BIKO**; executable as `mako_mabis::Bilanzierungsmonat`. `netzbilanzd` files the
**BK-SZR (Kategorie A)**:

| Zeitreihe | BKA Erstaufschlag | BKA Clearing | KBKA |
|---|---|---|---|
| **BK-SZR (Kategorie A und B)** | **1.–12. WT** | **13.–30. WT** | 31. WT – end of month 7 |
| BG-SZR (Kategorie B) · NZR | 1.–10. WT | 11.–30. WT | 31. WT – end of month 7 |
| DZÜ | — | 31.–34. WT | 1.–8. WT of month 8 |

| Abrechnungsstichtag | BKA | KBKA |
|---|---|---|
| Vorläufige Bilanzierung | 18. WT, Datenstand 15. WT | 8. WT of month 5, Datenstand end of month 4 |
| Abrechnungsrelevante Bilanzierung | 42. WT, Datenstand 30. WT | end of month 8, Datenstand end of month 7 |

The Redispatch-Ausfallarbeit series have their own windows (Kap. 17.3.1.3);
`netzbilanzd` files none of them.

Within the Erstaufschlag a new version is assigned `Abrechnungsdaten`
automatically; after it a new version starts as `Prüfdaten` and needs a positive
Prüfmitteilung (Kap. 3.8.3). The scheduler submits on the **12. Werktag** by default, at
`run_hour_utc`. A month whose KBKA window has closed, or that is not over, is refused.

**There is no Prüfmitteilung deadline.** Kap. 10.10.2 leaves the Frist cell
empty — the receiving party „kann" answer — and Kap. 13.8.2 defines no answer at
all; its two rows are the BIKO's own dispatch dates above. What bounds a
Prüfmitteilung is the clearing window. The two genuine 1-Werktag Fristen are the
BIKO's: forwarding a Prüfmitteilung (Kap. 10.10.2) and dispatching the
Datenstatus (Kap. 10.11).

The MaBiS-Hub (BK6-24-210-1, in production from 01.10.2031) does not change this filing:
the Netzbetreiber's series stay addressed to the BIKO
([BNetzA](@/docs/regulatory/bnetza.md#mabis-hub)).

### Routes and run lifecycle

| Route | Cedar action | Purpose |
|---|---|---|
| `POST /api/v1/mabis/sync` | `trigger-mabis-run` | file a Bilanzierungsmonat, or correct series of a run; refuses a second first filing |
| `GET /api/v1/mabis/runs` · `/runs/{id}` | `read-mabis-run` | recent runs; one run with its `series`, each with its Bilanzkreis, Zeitreihentyp and Datenstatus, and the MaLos with zero-filled slots |
| `PUT /api/v1/mabis/profile/{bezeichnung}` | `write-mabis-profil` | store a version of a normiertes Profil |
| `GET /api/v1/mabis/profile` | `read-mabis-run` | the profiles and the months each holds |
| `PUT /api/v1/mabis/runs/{id}/retry` | `trigger-mabis-run` | retry a failed run |
| `POST /api/v1/mabis/datenstatus` | `record-biko-response` | record the BIKO's Datenstatus for one series (IFTSTA 21003) |
| `POST /api/v1/mabis/pruefmitteilung` | `record-biko-response` | record a Prüfmitteilung to one series, forwarded by the BIKO (IFTSTA 21003) |
| `GET /api/v1/mabis/korrekturbedarf` | `read-mabis-run` | negative Prüfmitteilungen not yet corrected (Kap. 10.10) |

```
pending ──► acked      (terminal — every series filed)
   │
   └──────► failed     (retry allowed)
```

One run at a time works on a month; a second request answers `409 run_under_way`. A run whose
process died reads `pending` until the next run or retry of its month, which marks it failed and
takes over.

A run stays `pending` until its filing's outcome is known; `submitted_at` is
stamped with the `acked` transition.

A run may be **partly filed**: `submission_series` records each series' `message_ref` or
failure, a retry files only the ones that did not go out, and the run still fails as a
whole.

The BIKO names a series by its MaBiS-Zählpunkt, month and version, so both inbound bodies
carry those three; a version that was never filed is a `404`. A Prüfmitteilung requires
`sender_mp_id` and the `pid` `21003`.

A **correction** files a new version of single series of a run and leaves the others as
they are. `corrects_run_id` alone corrects the series with an open negative
Prüfmitteilung and is a `409` when there is none. To send a new version on your own
initiative (Kap. 10.9.2), name the series in `series_ids`.

An unknown key or an unparseable value in the three write bodies is a `422`
naming the field, never a default: a dropped `corrects_run_id` would turn a
correction into a first filing.

```bash
# Trigger a submission for May 2026. The version is assigned by the service —
# it must ascend (Kap. 3.8.2) — and the phase follows from the Werktag calendar.
curl -X POST http://netzbilanzd:8680/api/v1/mabis/sync \
  -H "Content-Type: application/json" \
  -d '{ "period_from": "2026-05-01", "period_to": "2026-05-31" }'

# Record the Datenstatus the BIKO assigned (IFTSTA 21003)
curl -X POST http://netzbilanzd:8680/api/v1/mabis/datenstatus \
  -H "Content-Type: application/json" \
  -d '{ "mabis_zp_id": "DE0004030099000000000000000012345",
        "period_from": "2026-05-01", "period_to": "2026-05-31",
        "version": "2026-06-15T05:00:00Z", "datenstatus": "Abrechnungsdaten" }'

# Record a Prüfmitteilung the BIKO forwarded (IFTSTA 21003). A negative one is
# answered by a corrected version of that series.
curl -X POST http://netzbilanzd:8680/api/v1/mabis/pruefmitteilung \
  -H "Content-Type: application/json" \
  -d '{ "mabis_zp_id": "DE0004030099000000000000000012345",
        "period_from": "2026-05-01", "period_to": "2026-05-31",
        "version": "2026-06-15T05:00:00Z", "positiv": false,
        "sender_mp_id": "9900077000006", "pid": 21003,
        "begruendung": "Abweichung MaLo 51238696012" }'

# Send the correction, naming the run it corrects; the period is that run's
curl -X POST http://netzbilanzd:8680/api/v1/mabis/sync \
  -H "Content-Type: application/json" \
  -d '{ "corrects_run_id": "550e8400-e29b-41d4-a716-446655440000" }'
```

### Monitoring

| Metric / Alert | Target |
|---|---|
| `submission_runs.status = failed` older than 24 h | Immediate escalation — regulatory deadline at risk |
| `submission_series.status <> 'acked'` on an otherwise finished run | A Bilanzkreis was not filed; the month is settled short |
| `netzbilanzd_mabis_months_overdue` above 0 | The Erstaufschlag of a month closed without a filing. The scheduler leaves it: file it with `POST /api/v1/mabis/sync`, and it starts as `Prüfdaten` (Kap. 3.10). `get_submission_status` names the months |
| `nullwert_count` of a run | Read `malos_mit_nullwerten` before the BKV does |
| Open Korrekturbedarf after the 30. Werktag | Clearingphase for the ordinary BKA closing (Kap. 3.10) |
| `uenb_malo_count` changes without a known switch of the Aggregationsverantwortung | Check the Bilanzierungen in `marktd` |

---

## Calculation audit trail

Every position carries a `CalculationTrace` — inputs, arithmetic, paragraphs and rate source —
and the draft stores the replayable settlement input beside the document:

```
GET /api/v1/billing/drafts/{id}
→ rechnung.rechnungspositionen[0]
    positionstext = "Netznutzung Arbeit HT (§14a Modul 3)"
    zusatzAttribute["mako:calculation_trace"]
      explanation   = "600.000 kWh × 0.042000 EUR/kWh = 25.20000 EUR"
      legal_refs    = ["StromNEV §21", "§14a EnWG Modul 3", "BNetzA BK8-22/010-A"]
      tariff_source = { sheet_id: "Preisblatt-NNE-2026-Q1" }
→ rechnung.zusatzAttribute
    "mako:legal_references"   — every paragraph the settlement rests on, deduplicated
    "mako:settlement_warnings" — what the engine could not do
→ settlement_input            — the request the figure was computed from, replayable
```

```mermaid
flowchart LR
    req["SettlementRequest<br/>(sparte, arbeitspreis,<br/>konzessionsabgabe, …)"]
    calc["grid_billing::<br/>settle_*()"]
    res["SettlementResult<br/>positions[n].trace<br/>warnings"]
    doc["InvoiceDocument<br/>+ rechnungsnummer, dates, PID"]
    bo4e["rubo4e::Rechnung"]
    db[("invoice_drafts<br/>settlement_input + rechnung")]

    req --> calc --> res --> doc --> bo4e --> db
    req --> db
```

### BDEW Artikelnummern

`grid-billing` decides which code applies to which position; the BO4E bridge looks it up.
Source: BDEW Codeliste Artikelnummern und Artikel-ID v5.6 (valid 01.09.2025).

| Position | `BdewArtikelnummer` | Code |
|---|---|---|
| NNE Arbeit **(Gas only, all variants)** | `Wirkarbeit` | `9990001 00026 9` |
| NNE Leistung **(Gas only)** · Gas Kapazitätsentgelt | `Leistung` | `9990001 00005 3` |
| Gas Grundpreis | `Grundpreis` | `9990001 00008 7` |
| Konzessionsabgabe | `Konzessionsabgabe` | `9990001 00041 7` |
| Mehrmengen | `Mehrmenge` | `9990001 00074 8` |
| Mindermengen | `Mindermenge` | `9990001 00075 6` |
| MSB Grundgebühr | `EntgeltEinbauBetriebWartungMesstechnik` | `9990001 00061 5` |
| Messdienstleistung | `EntgeltMessungAblesung` | `9990001 00062 3` |
| Blindmehrarbeit | `Blindmehrarbeit` | `9990001 00047 5` |
| §19 StromNEV-Umlage | `Paragraf19StromNevUmlage` | — |
| Offshore-Netzumlage | `OffshoreHaftungsumlage` (wire value `OFFSHORE_HAFTUNGSUMLAGE`) | — |
| KWKG-Umlage | `AbgabeKwkg` | — |

No Artikelnummer: an Abschlag, Gas AWH positions (`2-01-7-xxx` Artikel-ID), a §19 Abs. 2
individuelles Entgelt and a dezentrale Einspeisung. NNE Strom carries the `artikel_id` from the
Netznutzungspreisblatt (BK6-20-160), supplied through the price sheet.

**Gas AWH (PID 31011)** codes come from section 3.2 of the codelist, set per
`AwhPositionInput.artikel_id`:

| Action | `artikel_id` |
|---|---|
| Unterbrechung (reguläre AZ) | `2-01-7-001` |
| Wiederherstellung (reguläre AZ) | `2-01-7-002` |
| Erfolglose Unterbrechung | `2-01-7-003` |
| Stornierung (bis Vortag) | `2-01-7-004` |
| Stornierung (am Sperrtag) | `2-01-7-005` |
| Wiederherstellung (außerhalb AZ) | `2-01-7-006` |

---

## Reporting and audit

| Method | Path | Description |
|---|---|---|
| `GET` | `/api/v1/billing/drafts` | Filter by MaLo, party, PID, **Sparte**, status, verdict, Rechnungsart |
| `GET` | `/api/v1/billing/drafts/{id}` | One invoice in full |
| `GET` | `/api/v1/billing/malo/{malo_id}` | Billing history for one MaLo |
| `GET` | `/api/v1/billing/summary?year=&month=` | Monthly net, Umsatzsteuer, gross **and `zu_zahlen`** by PID, Sparte, status, Rechnungsart |
| `GET` | `/api/v1/billing/audit?from=&to=&pid=&status=` | § 147 AO / § 14b UStG export, up to 50 000 rows per page |

Amounts are integers in 10⁻⁵ EUR. `sparte` is case-insensitive; anything but Strom/Gas is a
`400`. `/drafts` and `/audit` page by keyset: `next_cursor` is the `(created_at, id)` of the last
row, omitted on the last page.

```bash
curl '.../api/v1/billing/drafts?sparte=Gas&status=dispatched&limit=100'
# → { "count": 100, "next_cursor": "2026-02-01T08:30:00Z_550e8400-…", "drafts": [ … ] }
curl '.../api/v1/billing/drafts?limit=100&after=2026-02-01T08:30:00Z_550e8400-…'
```

Reconcile month-end against `zu_zahlen`, not the gross.

---

## Background workers

Both alerts stop promptly on shutdown:

| Worker | Interval | Emits |
|---|---|---|
| Undispatched-draft alert | 1 h (`dispatch_alert_interval_secs`) | `de.mako.netzbilanz.invoic.dispatch-overdue` — two clocks: a draft older than `dispatch_stale_hours`, **or** one whose own `due_date` falls inside that window |
| Kostenblatt deadline alert | 1 d (`kostenblatt_alert_interval_secs`) | `de.mako.netzbilanz.kostenblatt.deadline-approaching` on days 10–14 with pending records |

With `[mabis]`, the MaBiS scheduler runs as well. It files the previous Bilanzierungsmonat from
`run_hour_utc` on the `erstaufschlag_werktag` until the Erstaufschlag closes, so an instance that
was down at the hour catches up. A failed month is tried up to three times, an hour apart; after
that, and for every correction, an operator retries. An `erstaufschlag_werktag` below 12 leaves
whole days to catch up in.

The overdue alert skips drafts the checker disputed (blocked, not overdue).

## CloudEvents

Every event goes through `event_outbox`; the five business events are enqueued in the transaction
of the change they describe.

| Event | Trigger | Key `data` fields |
|---|---|---|
| `de.mako.netzbilanz.invoic.drafted` | a draft is settled | `draft_id`, `rechnungsnummer`, `pid`, `check_outcome`, `brutto_eur`, `zu_zahlen_eur` |
| `de.mako.netzbilanz.invoic.dispatched` | dispatch succeeds | `draft_id`, `dispatch_ref`, `rechnungsnummer` |
| `de.mako.netzbilanz.invoic.paid` | REMADV 33001 | `draft_id`, `remadv_ref` |
| `de.mako.netzbilanz.invoic.disputed` | REMADV Abweisung | `draft_id`, `erc_code`, `reason` |
| `de.mako.netzbilanz.invoic.dispatch-overdue` | hourly worker | `stale_hours`, `undispatched_count`, `drafts[]` (each with `due_date` and `zu_zahlen_eur`) |
| `de.mako.netzbilanz.kostenblatt.computed` | an activation is quantified | `record_id`, `einsatzkosten_eur`, `dispatch_source` |
| `de.mako.netzbilanz.kostenblatt.deadline-approaching` | daily worker | `period_year`, `period_month`, `pending_count`, `days_until_deadline` |
| `de.mako.mabis.submission.failed` | a MaBiS aggregation or BIKO submission failed | `run_id`, period, `abrechnungslauf`, `phase`, `attempt_count`, `error` |
| `de.mako.mabis.korrekturbedarf.opened` | a negative Prüfmitteilung was recorded | `pruefmitteilung_id`, `run_id`, `series_id`, `mabis_zp_id`, `bilanzierungsgebiet_id`, `bilanzkreis_id`, `zeitreihentyp`, period, `version` — the one series that is open for a corrected version |

## How do I apply a REMADV?

Send the ERP decision to `POST /api/v1/webhooks/remadv`. Use the draft UUID
and the invoice number from dispatch. An invoicd receipt describes an incoming
invoice and cannot settle an issued one.

```json
{
  "specversion": "1.0",
  "type": "remadv",
  "source": "urn:erp:payments",
  "id": "delivery-42",
  "tenantid": "stadtwerke-musterstadt",
  "time": "2026-12-01T10:00:00Z",
  "dataschema": "urn:mako:netzbilanzd:remadv:1",
  "dataclassification": "confidential",
  "data": {
    "draft_id": "73c66f07-e3b7-443e-8b5a-33227014a973",
    "invoice_ref": "NNE-2026-000001",
    "decision": { "paid": { "remadv_ref": "PAY-1" } }
  }
}
```

For a dispute, set `decision` to `{"disputed":{"erc_code":"Z32","reason":"Tarifabweichung"}}`.
Copy the evidence from the response. Blank values fail validation.

Sign the raw body with `inbound_secret` and set `webhook-id` to `id`. A mismatch
returns `400 webhook_id_mismatch`. Retry the same bytes with fresh signature
headers. A committed retry returns `204` without another transition. Changed
content under the same tenant, source and ID returns `409 remadv_id_conflict`.
A failed transaction leaves the ID available.

## Webhooks

netzbilanzd mounts the shared [webhook subscriptions](@/docs/architecture/erp-integration.md#webhook-subscriptions):
every event above reaches each endpoint registered through `/api/v1/webhooks/endpoints`
whose filter matches, and `erp_webhook_url` is the endpoint `default`. Managing endpoints and
reading `GET /api/v1/events` are the operator's (`ADMIN`) alone. Every `/api/v1` route,
these and the MaBiS ones included, is in `GET /api/v1/openapi.json`, committed as
`services/netzbilanzd/openapi.json`; the MaBiS routes answer only with `[mabis]`.

---

## MCP server

At `/mcp` (Streamable HTTP), behind OIDC (`use-mcp`) or `[mcp] api_key`. **Read-only**, fifteen
tools:

| Tool | Purpose |
|---|---|
| `get_policy` | the operator policy and posture, as `GET /api/v1/policy` serves it |
| `list_drafts` | filter by MaLo, party, PID, **Sparte**, status, Rechnungsart, checker verdict |
| `get_draft` | one invoice: BO4E document, settlement input, findings, warnings |
| `list_disputed` | REMADV Abweisungen with their ERC codes |
| `list_undispatched` | drafts past their dispatch window |
| `list_corrections` | the Storno / Korrektur chain, as one limited window |
| `get_billing_summary` | monthly totals by PID, Sparte, status, Rechnungsart |
| `list_pending_kostenblatt` | cost sheets awaiting the 15th |
| `list_kostenblatt_gaps` | activations registered but never quantified |
| `get_submission_status` | MaBiS: recent runs, the months overdue for filing, and failed / retry-exhausted / open-Korrekturbedarf counts |
| `list_failed_submissions` | MaBiS: failed runs, newest first, with `attempt_count` and `error_msg` |
| `get_submission_run` | MaBiS: one run by UUID with its series per Bilanzkreis and Zeitreihentyp |
| `list_korrekturbedarf` | MaBiS: open negative Prüfmitteilungen (Kap. 10.10), typed (`Korrekturbedarf`) |
| `list_webhook_endpoints` | the webhook endpoints — the twin of `GET /api/v1/webhooks/endpoints` |
| `list_webhook_deliveries` | one endpoint's deliveries — the twin of `GET /api/v1/webhooks/endpoints/{id}/deliveries` |

Settling, dispatching, rejecting, correcting and filing a Summenzeitreihe live on REST, where
the action is attributable to an operator. `agentd`'s `mabis-agent` reads the four MaBiS tools.

Seven prompts walk the common workflows: `nb-invoic-overview`, `run-nne-billing`,
`mmm-monthly-run`, `investigate-dispute`, `ggv-nne-billing`, `redispatch-monthly-submit`,
`submission-triage`.

---

## Authentication and authorization

`netzbilanzd` **refuses to boot** with any of three doors open, unless
`allow_insecure_no_auth = true`:

| Door | Guard | What it protects |
|---|---|---|
| REST | `[oidc]` — every route extracts `Claims` | dispatch, Storno, mark-paid, the § 147 AO export, Kostenblatt submission, the binding Summenzeitreihe filing |
| MCP | `[oidc]` or `[mcp] api_key` | the tenant's whole invoice register and its Redispatch cost sheets |
| `POST /api/v1/webhooks/remadv` | `inbound_secret` HMAC over the raw body | a forged REMADV marking an invoice paid, or disputing one that was not |

`services/netzbilanzd/policies/netzbilanzd.cedar` states these actions:

| Grant | Actions | Requires |
|---|---|---|
| Reads and the stateless calculators | `read-settlement`, `export-audit`, `read-kostenblatt`, `compute-ausfallarbeit` | a matching tenant only — so an auditor's role-less token reads the export and can change nothing |
| Invoicing | `run-settlement`, `amend-settlement`, `dispatch-settlement`, `correct-settlement`, `record-payment` | `NB` or `MSB` — the NB bills Netznutzung, the MMM-Saldo and the GeLi-Gas Handlungen; the MSB bills the Messstellenbetrieb (PID 31009) |
| Redispatch 2.0 | `compute-kostenblatt`, `submit-kostenblatt`, `compute-verguetung` | `NB` or `UENB` — the money moves between the NB that steered the resource and the ÜNB that asked for it |
| Vorab-Information figures | `record-vorab-information` | `NB` — the VNB's own publication |
| MaBiS — reading run state | `read-mabis-run` | a matching tenant — run history discloses each Bilanzkreis's energy |
| MaBiS — recording what the BIKO said | `record-biko-response` | a matching tenant — it states what arrived and files nothing, so the relaying ingest identity holds no filing power |
| MaBiS — filing a Summenzeitreihe | `trigger-mabis-run` | `NB` — the BK-SZR of Kategorie A is its own; an acked filing cannot be withdrawn |
| MaBiS — storing a normiertes Profil | `write-mabis-profil` | `NB` — it forms the profiles its filing is computed from |
| Webhook subscriptions | `manage-subscription`, `read-events` | `ADMIN` — an endpoint exports every matching invoice event, and its test delivery probes the target |
| Hydrogen balances | `review-hydrogen-balance` | `BKV` |
| MCP | `use-mcp` | a matching tenant; the tools are read-only by construction |
| Operator policy and configuration findings — `GET /api/v1/policy`, `GET /admin/einrichtung` | `read-policy`, `read-config` | a matching tenant; both read-only and free of secrets |

There is no four-eyes split: `mako_roles` carries market roles only, so "may settle" and "may
dispatch" are one grant. Denials are logged with `sub` and action.

---

## Configuration

```toml
# netzbilanzd.toml
tenant = "stadtwerke-musterstadt"

marktd_url     = "http://marktd:8180"
marktd_api_key = "env:NETZBILANZD_MARKTD_API_KEY"
makod_url      = "http://makod:8080"
makod_api_key  = "env:NETZBILANZD_MAKOD_API_KEY"
edmd_url       = "http://edmd:8380"
edmd_api_key   = "env:NETZBILANZD_EDMD_API_KEY"

# The webhook endpoint `default`; endpoints registered through the API join it.
erp_webhook_url    = "http://erp:9000/webhooks/mako"
erp_webhook_secret = "env:NETZBILANZD_WEBHOOK_SECRET"
inbound_secret     = "env:NETZBILANZD_INBOUND_SECRET"

# Werktage after the Rechnungsdatum an invoice falls due when its request states
# no due_date. Required, at least 10.
zahlungsziel_werktage = 14

dispatch_alert_interval_secs    = 3600
dispatch_stale_hours            = 48
kostenblatt_alert_interval_secs = 86400

[http]
addr = "0.0.0.0:8680"

[database]
url = "postgres://nb:secret@db:5432/netzbilanzd"

[oidc]
issuer    = "https://idp.example.com/realms/mako"
audience  = "netzbilanzd"

[mcp]
api_key = "env:NETZBILANZD_MCP_API_KEY"

# MaBiS Summenzeitreihen. Absent, no filing is scheduled and /api/v1/mabis/* is
# not mounted. Requires edmd_url above.
[mabis]
sender_mp_id   = "9900357000004"     # Netzbetreiber, MSCONS NAD+MS
receiver_mp_id = "9900077000006"     # BIKO, MSCONS NAD+MR

[mabis.schedule]
erstaufschlag_werktag = 12   # Werktag after the Bilanzierungsmonat to submit on
run_hour_utc          = 5    # 05:00 UTC = 06:00 CET / 07:00 CEST
```

Every key is refused when unknown, `[mabis]` included. Startup refuses an
`erstaufschlag_werktag` outside 1–12 (the Erstaufschlag of a BK-SZR, Kap. 3.10), a
`run_hour_utc` above 23, and a `[mabis]` without `edmd_url`.

All keys support a `_FILE` suffix for Kubernetes secrets
(`NETZBILANZD_MAKOD_API_KEY_FILE=/run/secrets/makod-key`); nested keys use a double
underscore (`NETZBILANZD_DATABASE__URL`).

---

## PostgreSQL schema

Migrations run at startup; every table is tenant-scoped. `invoice_drafts` enforces in SQL:

| Constraint | Rule |
|---|---|
| `pid` CHECK | `31001, 31002, 31005, 31006, 31009, 31011` |
| `id_totals_add_up` | `netto + steuer = brutto` (units of 10⁻⁵ EUR) |
| `id_zu_zahlen_within_brutto` | the Abschlag deduction never flips the sign or exceeds the gross |
| `id_reverse_charge_states_no_tax` | `AE` ⇒ zero tax and rate; `S` ⇒ rate > 0 |
| `id_correction_is_linked` | `RECHNUNG` has no `original_draft_id` / `korrektur_grund`; corrections have both |
| `id_rechnungsnummer_unique` | one invoice number, one invoice |
| `id_no_double_billing` | one live `RECHNUNG` per MaLo × period × PID (rejected rows and 31001 excluded) |
| `id_one_abschlag_per_invoice_date` | one 31001 per MaLo × period × `invoice_date` |
| `id_one_storno_per_original` | one Stornorechnung per original |
| `id_tenant_created` | the `(tenant, created_at, id)` index the keyset cursor walks |

`kostenblatt_records` is unique per `tenant, activation_id, tr_id` with a generated
`einsatzkosten_eur`; `fremdkosten_records` holds one row per draft.

The MaBiS tables:

| Table | Purpose |
|---|---|
| `submission_runs` | One row per aggregation + submission attempt: status, period, version, the MaLos left out, and for a correction the run and series it corrects. Unique per tenant × period × version. |
| `submission_series` | One row per **Bilanzierungsgebiet × Bilanzkreis × Zeitreihentyp** per run — the MSCONS that actually went out, with its `message_ref` or its failure reason, and the BIKO's Datenstatus; an `acked` row names its reference. |
| `submission_malo_log` | What each MaLo contributed to which series, one row per span. |
| `pruefmitteilung` | Prüfmitteilungen per filed series (IFTSTA 21003) and the series that corrected each. |

`just test-netzbilanzd-db` runs the invoice-draft store and the MaBiS schema suites against
PostgreSQL.

---

## Regulatory basis

| Regulation | Requirement handled |
|---|---|
| StromNEV §§17, 21 · GasNEV §15 | NNE Arbeits-, Leistungs-, Grund- and Kapazitätspreis; the §17 Abs. 6 Arbeitspreis-only check |
| KAV §2 | Konzessionsabgabe as its own position, with the Höchstbetrag checked per customer group |
| EnFG §§ 21 ff. · §19 Abs. 2 StromNEV · §17f EnWG (§17i from 01.01.2027) · §26 KWKG | the three network levies, per Letztverbrauchergruppe, Strom only |
| §14a EnWG (BK8-22/010-A) | Modul 1 pauschal, Modul 2 prozentual, Modul 3 zeitvariabel |
| GPKE (BK6-24-174) Teil 1 Kap. 8.4 | Mehr-/Mindermengensaldo Strom and its sign convention |
| GaBi Gas 2.1 (BK7-24-01-008) | Mehr-/Mindermengensaldo Gas, on the 06:00 Gastag |
| §30 MsbG | MSB-Rechnung and its Preisobergrenze |
| GeLi Gas 3.0 (BK7-24-01-009) Kap. 5.4 | AWH Sperrprozesse, billed per action |
| §42b EnWG | GGV: each tenant Marktlokation billed for its own metered Netzentgelt |
| §§13, 13a EnWG · BK6-20-061 §4.2 · BK6-23-241 | Redispatch Kostenblatt, angemessene Vergütung, BilAReM Ausfallarbeit |
| §14 Abs. 1b EnWG · BK8-26-001-A | Aufwendungsersatz without bilanzieller Ausgleich, Vorab-Information figures, cost recognition |
| BK6-24-174 Anlage 3 (MaBiS) Tabelle 1, Kap. 3.6–3.10, 10.9–10.11 | The BK-SZR (Kategorie A) per Bilanzierungsgebiet, Bilanzkreis and Zeitreihentyp, versioning, BIKO-assigned Datenstatus, the Tabelle 2 windows, the correction after a negative Prüfmitteilung |
| MSCONS AHB 3.2 Kap. 8.3.1 · IFTSTA AHB 2.1 | PID 13003 Summenzeitreihe; 21003 Datenstatus and forwarded Prüfmitteilung |
| §14 Abs. 4 Nr. 4 UStG | consecutive, single-use invoice numbering |
| § 147 Abs. 3 AO · § 14b UStG | invoices are Buchungsbelege — 8 years |

---

## Informatorisches Unbundling

`netzbilanzd` is an NB-side service: Cedar gates every write on `NB`/`MSB` (invoicing) or
`NB`/`UENB` (Redispatch), it is not in the LF `agentd` MCP server list, and `billingd` /
`invoicd` do not receive `de.mako.netzbilanz.*` events.

See [§ 6a EnWG Informatorisches Unbundling](@/docs/services/portald.md#informatorisches-unbundling-ss-6a-enwg).
