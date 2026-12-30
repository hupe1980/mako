+++
title = "PID Reference"
description = "Every Prüfidentifikator mako routes: BDEW PID 3.3 and 4.0 plus the DVGW gas transport codes, with the roles that exchange each and the crate that handles it."
weight = 11
+++
**Source documents:**
- BDEW EDI@Energy — *Anwendungsübersicht der Prüfidentifikatoren*:
  PID 3.3 (FV2025-10-01, Fehlerkorrektur 27.03.2026) · PID 4.0 (FV2026-10-01, published 01.04.2026)
- DVGW EDI-DVGW — Prüfidentifikatoren 70000–79999 for GaBi Gas transport

A Prüfidentifikator (PID) names one EDIFACT use case within a business process
([vocabulary](@/docs/reference/_index.md#vocabulary)); the
[process catalogue](@/docs/reference/processes.md) groups them into end-to-end
processes. `mako_engine::pid_router::PidRouter` dispatches inbound messages to
a workflow by PID.

**Legend — columns**

| Column | Meaning |
|--------|---------|
| **Von → An** | Communication direction from BDEW xlsx. Multi-occurrence PIDs (same PID, different process contexts) show all unique role pairs separated by ` · `. |
| **Reaktion** | PID that this message _reacts to_ (i.e. is a response/follow-up to). `—` if the column is empty in the source xlsx. |
| **⚡ / 🔥** | Sparte: ✅ = covered; — = not applicable. |
| **3.3 / 4.0** | ✅ = present in the BDEW PID overview for that format version; ⚠️ = absent. |
| **Crate / Workflow** | The `mako-*` crate and `workflow-name` that registers this PID in `PidRouter` — see below |

A blank **Reaktion** cell can still describe a reply. For example, 44008 and 44009 both require the 44007 transaction in SG6 RFF+TN. [UTILMD Gas AHB 1.2, ch. 5.4, p. 38](https://www.bdew-mako.de/api/downloadFile/12302#page=38)

The **Crate / Workflow** column names each receiver. For an unrouted PID, it explains which receiver is missing. Several entries separated by ` · ` mean more than one crate
registers the PID; makod loads the crates its `[deployment] rollen` name, and
when two loaded crates claim one PID, one module owns it and the engine
build logs a warning — unless the PID is registered per Sparte, in which case
it resolves by the Sparte of the interchange recipient's MP-ID.

`services/makod/tests/it/pid_reference_guard.rs` parses this column: a PID
credited to a workflow must be routed by the compiled modules, to the named
workflow, or be listed in the test's `NOT_ROUTED_BY_DESIGN` with a reason.

**Commodity isolation is per process family.** The Lieferantenwechsel is two
Festlegungen — GPKE (`mako-gpke`) and GeLi Gas (`mako-geli-gas`). WiM is one:
AWH WiM Gas 2.0 restates WiM Strom Teil 1 with the same Fristen, so `mako-wim`
runs both Sparten and `wim_sparte(pid)` reads which off the PID. The
differences are the Antwort-Codeliste (`S_00xx` / `G_00xx`), the APERAK regime
and the Zuordnungszeitpunkt (00:00 / **06:00 Uhr**).

**Multi-commodity PIDs:** several AHBs are Sparte-neutral, so the same PID carries
both — INSRPT 23001/23003/23004/23005/23008/23009 (23011/23012 Strom-only), the WiM ORDERS 17001/17002/17009 and their ORDRSP answers,
REQOTE 35001 / QUOTES 15001, the IFTSTA Statusmeldungen, and INVOIC 31003. The Sparte is
not in the message body: it is the Sparte of the **interchange recipient's MP-ID**
(BDEW Allgemeine Festlegungen Kap. 2.13), which the ingest layer resolves and passes
to the workflow.

---

## Table of contents

1. [UTILMD AHB Strom](#utilmd-ahb-strom)
2. [UTILMD AHB Gas](#utilmd-ahb-gas)
3. [ORDERS AHB](#orders-ahb)
4. [ORDRSP AHB](#ordrsp-ahb)
5. [ORDCHG AHB](#ordchg-ahb)
6. [IFTSTA AHB](#iftsta-ahb)
7. [MSCONS AHB](#mscons-ahb)
8. [INVOIC AHB](#invoic-ahb)
9. [REMADV AHB](#remadv-ahb)
10. [PARTIN AHB](#partin-ahb)
11. [REQOTE AHB](#reqote-ahb)
12. [QUOTES AHB](#quotes-ahb)
13. [PRICAT AHB](#pricat-ahb)
14. [INSRPT AHB](#insrpt-ahb)
15. [UTILTS AHB](#utilts-ahb)
16. [COMDIS AHB](#comdis-ahb)
17. [SSQNOT AHB](#ssqnot-ahb)
18. [DVGW Pruefidentifikatoren (range 70000–79999)](#dvgw-pruefidentifikatoren)

---

## DVGW Pruefidentifikatoren

DVGW EDIFACT messages **do** carry a Prüfidentifikator, and it is published, not
synthesised. `SG1 RFF+Z13` DE 1153 is named „Prüfidentifikator" in every DVGW
Nachrichtenbeschreibung, and DE 1154 holds the code:

```text
RFF+Z13:70001'      ← ALOCAT: Allokation anhand von SLP (NB an MGV)
```

DVGW allocates from **70000–79999**, which does not overlap the BDEW ranges, so a
single PID router serves both markets. `dvgw_edi::catalogue()` ships the
published Anwendungsfälle with description and direction; `mako-gabi-gas` pins
its routing lists to that catalogue by test.

These PIDs are governed by DVGW, not BDEW, and so do not appear in the BDEW PID
3.3 or 4.0 overviews.

| PID | Message | Anwendungsfall | Kommunikation |
|---|---|---|---|
| 70001 | ALOCAT | Allokation anhand von Standardlastprofilen (SLP) | NB an MGV |
| 70002 | ALOCAT | Korrigierte Mengenmeldung NKP je Netzkonto | NB an MGV |
| 70003 | ALOCAT | Tägliche Mengenmeldung NKP je Netzkonto | NB an MGV |
| 70004 | ALOCAT | Vorläufige Allokation (Intraday) | NB an MGV |
| 70005 | ALOCAT | Endgültige Allokation (Bilanzierungsbrennwert) | NB an MGV |
| 70006 | ALOCAT | Korrigierte Allokation (Bilanzierungsbrennwert) | NB an MGV |
| 70007 | ALOCAT | Korrigierte Allokation (Abrechnungsbrennwert) | NB an MGV |
| 70008 | ALOCAT | SLP Clearing | NB an MGV |
| 70009 | ALOCAT | RLM Clearing (Bilanzierungsbrennwert) | NB an MGV |
| 70010 | ALOCAT | RLM Clearing (Abrechnungsbrennwert) | NB an MGV |
| 70011 | ALOCAT | Korrigierte Mengenmeldung NKP je Netzkonto | ENB/ANB an NB |
| 70012 | ALOCAT | Tägliche Mengenmeldung NKP je Netzkonto | ENB/ANB an NB |
| 70013 | ALOCAT | Allokation anhand von Standardlastprofilen (SLP) | MGV an BKV |
| 70014 | ALOCAT | Untertägige Allokation (Intraday) | MGV an BKV |
| 70015 | ALOCAT | Endgültige Allokation (Bilanzierungsbrennwert) | MGV an BKV |
| 70016 | ALOCAT | Korrigierte Allokation (Bilanzierungsbrennwert) | MGV an BKV |
| 70017 | ALOCAT | Korrigierte Allokation (Abrechnungsbrennwert) | MGV an BKV |
| 70018 | ALOCAT | SLP Clearing | MGV an BKV |
| 70019 | ALOCAT | RLM Clearing (Bilanzierungsbrennwert) | MGV an BKV |
| 70020 | ALOCAT | RLM Clearing (Abrechnungsbrennwert) | MGV an BKV |
| 70021 | ALOCAT | Ersatzwertversand an NB | MGV an NB |
| 70022 | ALOCAT | Optional auf Wunsch tägliche SLP Allokation | NB an BKV |
| 70023 | ALOCAT | Optional auf Wunsch monatlicher Datenrückversand je Netzkonto | MGV an NB |
| 70030 | NOMINT | Nominierung an einem physikalischen Punkt (ungebündelt) | Transportkunde an NB |
| 70031 | NOMINT | Nominierung an einem virtuellen Handelspunkt | Transportkunde an MGV |
| 70032 | NOMINT | Flexibilitätsübertragung | Transportkunde an NB |
| 70033 | NOMINT | Gebündelte Nominierung | Transportkunde an NB |
| 70034 | NOMINT | Nominierungsweitergabe zwischen Netzbetreibern | NB an NB |
| 70035 | NOMRES | Matching Benachrichtigung | NB an Transportkunde |
| 70036 | NOMRES | Bestätigung | NB an Transportkunde |
| 70037 | NOMRES | VHP Matching Benachrichtigung | MGV an Transportkunde |
| 70038 | NOMRES | VHP Bestätigung | MGV an Transportkunde |
| 70039 | NOMRES | Bestätigung Flexibilitätsübertragung | NB an Transportkunde |

Sources: DVGW-Nachrichtenbeschreibungen ALOCAT 5.11a §3.3, NOMINT 4.6 §4,
NOMRES 4.7 §4. See [DVGW EDI](@/docs/reference/dvgw.md) for the parsing architecture.

---

## Reading the “Crate / Workflow” column

A named crate and workflow owns the PID; some credited PIDs are not routed
inbound, or not on every deployment:

| Situation | PIDs |
|---|---|
| **Outbound-only** — generated or dispatched by mako, never received | 19003, 19004 (the MSBA's answer to ORDERS 17002) |
| **Role-conditional** — registered only for a MSB role | 19001, 19002 (ORDRSP Bestellbestätigung/Ablehnung, answering ORDERS 17001) |
| **Role-conditional** — an `lf-strom` / `lf-gas` deployment registers only the MaBiS and GaBi Gas PIDs a Lieferant is party to | MaBiS 13003, 13010–13012, 13023, 17201, 17202, 17210, 17211, 21000, 55062, 55063, 55065, 55066, 55073, 55199–55202 (`mako_mabis::LF_PIDS`); GaBi Gas 13013 |
| **Role-conditional** — registered only when the deployment roles name a MSB (`MSB`, `NMSB`, `AMSB`) | 17004, 17102, 17113 (`gpke-datenabruf-msb`) and 17116 Strom (`gpke-sperrung-msb`) — the ORDERS a MSB Strom receives; a NB or LF deployment sends them and registers only their ORDRSP answers |

A PID the router does not register is dead-lettered as `UnknownPid` and
counted by `makod_dead_letter_recorded_total{reason="unknown_pid:N"}`.

### Meldepflichten — obligations nothing waits for

**55036 / 55037 / 55038**, their Gas twins **44036 / 44037 / 44038**, and
**55611** (owed by the SD „Lieferende von NB an LF" to the MSB / MSBZ) are
one-way: no Bestätigung, so a missing one raises no timeout and no dead letter.
They route to `gpke-zuordnungsmeldung` and `geli-gas-zuordnungsmeldung`;
`mako_fristen::meldung` catalogues their windows and Fundstellen, and
`meldepflicht_coverage.rs` cross-checks it against the `PidRouter`. A window
belongs to the Sequenzdiagramm, not to the PID: 55037 is also Nr. 8 of the
LF-Zuordnung bei EEG-/KWKG-Anlagen (opened by the NB's 55607; 17:00 Uhr am ÜT,
or of the 1. WT after it when the Zuordnungsbeginn does not lie in the future),
and 55038 Nr. 8 of „Lieferende von NB an LF" (opened by 55007; 07:00 Uhr of the
1. WT), so `meldung::meldepflichten_for` looks a window up by the message that
opened the process.

---

## UTILMD AHB Strom

> **Stammdatenänderung family (GPKE Teil 4).** The full band **55615–55694,
> 55109/55110** (Änderung + Rückmeldung per master-data object × direction, one
> abstract use-case) routes to `gpke-stammdatenaenderung`. Strom is quality
> feedback (A01 übernommen / A02 mit Korrektur), never a hard reject; the
> receiver applies the change regardless and a missing Rückmeldung is tacit
> acceptance (Frist: 2. Werktag).

| PID | Beschreibung | Prozess | Von → An | Reaktion | ⚡ | 🔥 | 3.3 | 4.0 | Crate / Workflow |
|-----|--------------|---------|----------|----------|---|---|-----|-----|------------------|
| 55001 | Anmeldung verb. MaLo | GPKE Teil 2 | LFN → NB | — | ✅ | — | ✅ | ✅ | `mako-gpke` `gpke-supplier-change` |
| 55002 | Bestätigung Anmeldung verb. MaLo | GPKE Teil 2 | NB → LFN | 55001 | ✅ | — | ✅ | ✅ | `mako-gpke` `gpke-lf-anmeldung` |
| 55003 | Ablehnung Anmeldung verb. MaLo | GPKE Teil 2 | NB → LFN | 55001 | ✅ | — | ✅ | ✅ | `mako-gpke` `gpke-lf-anmeldung` |
| 55004 | Abmeldung | GPKE Teil 2 | LF → NB | — | ✅ | — | ✅ | ✅ | `mako-gpke` `gpke-supplier-change` |
| 55005 | Bestätigung Abmeldung | GPKE Teil 2 | NB → LF | — | ✅ | — | ✅ | ✅ | `mako-gpke` `gpke-lf-anmeldung` |
| 55006 | Ablehnung Abmeldung | GPKE Teil 2 | NB → LF | — | ✅ | — | ✅ | ✅ | `mako-gpke` `gpke-lf-anmeldung` |
| 55007 | Abmeldung / Beendigung der Zuordnung | GPKE Teil 2 | NB → LF | — | ✅ | — | ✅ | ✅ | `mako-gpke` `gpke-lf-abmeldung` |
| 55008 | Bestätigung Abmeldung | GPKE Teil 2 | LF → NB | 55007 | ✅ | — | ✅ | ✅ | `mako-gpke` / `gpke-nb-lieferende` |
| 55009 | Ablehnung Abmeldung | GPKE Teil 2 | LF → NB | 55007 | ✅ | — | ✅ | ✅ | `mako-gpke` / `gpke-nb-lieferende` |
| 55010 | Anfrage zur Beendigung der Zuordnung | GPKE Teil 2 | NB → LFA | — | ✅ | — | ✅ | ✅ | `mako-gpke` / `gpke-beendigung-zuordnung` |
| 55011 | Bestätigung Beendigung der Zuordnung | GPKE Teil 2 | LFA → NB | 55010 | ✅ | — | ✅ | ✅ | `mako-gpke` / `gpke-beendigung-zuordnung` |
| 55012 | Ablehnung Beendigung der Zuordnung | GPKE Teil 2 | LFA → NB | 55010 | ✅ | — | ✅ | ✅ | `mako-gpke` / `gpke-beendigung-zuordnung` |
| 55013 | Anmeldung / Zuordnung EOG | GPKE Teil 2 | NB → LF | — | ✅ | — | ✅ | ✅ | `mako-gpke` / `gpke-eog` |
| 55014 | Bestätigung EOG Anmeldung | GPKE Teil 2 | LF → NB | 55013 | ✅ | — | ✅ | ✅ | `mako-gpke` / `gpke-eog` |
| 55015 | Ablehnung EOG Anmeldung | GPKE Teil 2 | LF → NB | 55013 | ✅ | — | ✅ | ✅ | `mako-gpke` / `gpke-eog` |
| 55016 | Kündigung | GPKE Teil 2 | LFN → LFA | — | ✅ | — | ✅ | ✅ | `mako-gpke` `gpke-kuendigung` |
| 55017 | Bestätigung Kündigung | GPKE Teil 2 | LFA → LFN | — | ✅ | — | ✅ | ✅ | `mako-gpke` `gpke-lf-anmeldung` |
| 55018 | Ablehnung Kündigung | GPKE Teil 2 | LFA → LFN | — | ✅ | — | ✅ | ✅ | `mako-gpke` `gpke-lf-anmeldung` |
| 55022 | Anfrage nach Stornierung | GPKE Teil 4 | orig. → orig. | — | ✅ | — | ✅ | ✅ | `mako-gpke` `gpke-stornierung` |
| 55023 | Bestätigung Anfrage Stornierung | GPKE Teil 4 | Empf. → Sender | — | ✅ | — | ✅ | ✅ | `mako-gpke` `gpke-lf-anmeldung` (the LF that sent the 55022) |
| 55024 | Ablehnung Anfrage Stornierung | GPKE Teil 4 | Empf. → Sender | — | ✅ | — | ✅ | ✅ | `mako-gpke` `gpke-lf-anmeldung` (the LF that sent the 55022) |
| 55035 | Antwort auf GDA verb. MaLo | GPKE Teil 4 | NB → LF | — | ✅ | — | ✅ | ✅ | `mako-gpke` `gpke-geschaeftsdatenanfrage` |
| 55036 | Existierende Zuordnung | GPKE Teil 2 | NB → LFN | — | ✅ | — | ✅ | ✅ | `mako-gpke` `gpke-zuordnungsmeldung` |
| 55037 | Beendigung der Zuordnung | GPKE Teil 2 | NB → LFA | — | ✅ | — | ✅ | ✅ | `mako-gpke` `gpke-zuordnungsmeldung` |
| 55038 | Aufhebung einer zuk. Zuordnung | GPKE Teil 2 | NB → LFZ | — | ✅ | — | ✅ | ✅ | `mako-gpke` `gpke-zuordnungsmeldung` |
| 55039 | Kündigung MSB | WiM Strom Teil 1 | MSBN → MSBA | — | ✅ | — | ✅ | ✅ | `mako-wim` `wim-device-change` |
| 55040 | Bestätigung Kündigung MSB | WiM Strom Teil 1 | MSBA → MSBN | — | ✅ | — | ✅ | ✅ | `mako-wim` `wim-device-change` |
| 55041 | Ablehnung Kündigung MSB | WiM Strom Teil 1 | MSBA → MSBN | — | ✅ | — | ✅ | ✅ | `mako-wim` `wim-device-change` |
| 55042 | Anmeldung MSB | WiM Strom Teil 1 | MSBN → NB | — | ✅ | — | ✅ | ✅ | `mako-wim` `wim-device-change` |
| 55043 | Bestätigung Anmeldung MSB | WiM Strom Teil 1 | NB → MSBN | — | ✅ | — | ✅ | ✅ | `mako-wim` `wim-device-change` |
| 55044 | Ablehnung Anmeldung MSB | WiM Strom Teil 1 | NB → MSBN | — | ✅ | — | ✅ | ✅ | `mako-wim` `wim-device-change` |
| 55051 | Ende MSB | WiM Strom Teil 1 | MSBA → NB | — | ✅ | — | ✅ | ✅ | `mako-wim` `wim-device-change` |
| 55052 | Bestätigung Ende MSB | WiM Strom Teil 1 | NB → MSBA | — | ✅ | — | ✅ | ✅ | `mako-wim` `wim-device-change` |
| 55053 | Ablehnung Ende MSB | WiM Strom Teil 1 | NB → MSBA | — | ✅ | — | ✅ | ✅ | `mako-wim` `wim-device-change` |
| 55060 | Antwort auf GDA | GPKE Teil 4 | NB → MSB | — | ✅ | — | ✅ | ✅ | `mako-gpke` `gpke-geschaeftsdatenanfrage` |
| 55062 | Aktivierung von ZP | MaBiS / AWH Modell 2 ladev.scharf. bila. Energie.zuord.möglichkeit | NB → NB · NB → BIKO · NB → LF · ÜNB → LF · ÜNB → BIKO · BIKO → NB · BIKO → BKV · BIKO → ÜNB · ÜNB → NB · ÜNB → BKV · NB → ÜNB | — | ✅ | — | ✅ | ✅ | `mako-mabis` `mabis-zp-lifecycle` |
| 55063 | Deaktivierung von ZP | MaBiS / AWH Modell 2 ladev.scharf. bila. Energie.zuord.möglichkeit | NB → NB · NB → BIKO · NB → LF · ÜNB → LF · ÜNB → BIKO · BIKO → NB · BIKO → BKV · BIKO → ÜNB · ÜNB → NB · ÜNB → BKV · NB → ÜNB | — | ✅ | — | ✅ | ✅ | `mako-mabis` `mabis-zp-lifecycle` |
| 55064 | Antwort | MaBiS | NB → NB · BIKO → NB · BIKO → ÜNB | — | ✅ | — | ✅ | ✅ | `mako-mabis` `mabis-zp-lifecycle` |
| 55065 | Lieferantenclearingliste | MaBiS | NB → LF · ÜNB → LF | — | ✅ | — | ✅ | ✅ | `mako-mabis` `mabis-listenabgleich` |
| 55066 | Korrekturliste zu Lieferantenclearingliste | MaBiS | LF → NB · LF → ÜNB | `E_0047` / `E_0049` (NB) · `E_0014` / `E_0004` (ÜNB) | ✅ | — | ✅ | ✅ | `mako-mabis` `mabis-listenabgleich` |
| 55067 | Bilanzkreiszuordnungsliste | MaBiS | NB → BKV · ÜNB → BKV | `E_0068` (NB) · `E_0039` (ÜNB) | ✅ | — | ✅ | ✅ | `mako-mabis` `mabis-clearingliste` |
| 55069 | Clearingliste DZR | MaBiS | BIKO → NB · BIKO → ÜNB | — | ✅ | — | ✅ | ✅ | `mako-mabis` `mabis-clearingliste` |
| 55070 | Clearingliste BAS | MaBiS | BIKO → BKV | — | ✅ | — | ✅ | ✅ | `mako-mabis` `mabis-clearingliste` |
| 55071 | Aktivierung der Zuordnungsermächtigung | MaBiS | BKV → NB | — | ✅ | — | ✅ | ✅ | `mako-mabis` `mabis-zp-lifecycle` |
| 55072 | Deaktivierung der Zuordnungsermächtigung | MaBiS | BKV → NB | — | ✅ | — | ✅ | ✅ | `mako-mabis` `mabis-zp-lifecycle` |
| 55073 | Übermittlung der Profildefinitionen | MaBiS | NB → MSB · NB → LF | — | ✅ | — | ✅ | ✅ | `mako-mabis` `mabis-clearingliste` |
| 55074 | Stammdaten auf eine ORDERS | HKN-R (NB↔UBA) | NB → HKN-R | — | ✅ | — | ✅ | ✅ | No HKN-R receiver for the requested Stammdaten. |
| 55075 | Stammdaten aufgrund einer Änderung | HKN-R (NB↔UBA) | NB → HKN-R | — | ✅ | — | ✅ | ✅ | No HKN-R receiver for the changed Stammdaten. |
| 55076 | Antwort auf Stammdatenänderung | HKN-R (NB↔UBA) | HKN-R → NB | — | ✅ | — | ✅ | ✅ | No NB workflow matches the HKN-R answer to its Stammdaten change. |
| 55077 | Anmeldung erz. MaLo | GPKE Teil 2 | LFN → NB | — | ✅ | — | ✅ | ✅ | `mako-gpke` `gpke-supplier-change` |
| 55078 | Bestätigung Anmeldung erz. MaLo | GPKE Teil 2 | NB → LFN | 55077 | ✅ | — | ✅ | ✅ | `mako-gpke` `gpke-lf-anmeldung` |
| 55080 | Ablehnung Anmeldung erz. MaLo | GPKE Teil 2 | NB → LFN | 55077 | ✅ | — | ✅ | ✅ | `mako-gpke` `gpke-lf-anmeldung` |
| 55095 | Antwort auf GDA erz. MaLo | GPKE Teil 4 | NB → LF | — | ✅ | — | ✅ | ✅ | `mako-gpke` `gpke-geschaeftsdatenanfrage` |
| 55109 | Änderung Daten der MaLo | GPKE Teil 4 | LF → NB | — | ✅ | — | ✅ | ✅ | `mako-gpke` / `gpke-stammdatenaenderung` |
| 55110 | Änderung Daten der MaLo | GPKE Teil 4 | LF → MSB | — | ✅ | — | ✅ | ✅ | `mako-gpke` / `gpke-stammdatenaenderung` |
| 55126 | Abr.-Daten BK-Abr. verb. MaLo | GPKE Teil 2 / AWH NBW | NB → LF · NBA → NBN | — | ✅ | — | ✅ | ✅ | `mako-gpke` `gpke-stammdatenaenderung` |
| 55136 | Rückmeldung/Anfrage Daten der MaLo | GPKE Teil 4 | MSB → LF | — | ✅ | — | ✅ | ✅ | `mako-gpke` / `gpke-stammdatenaenderung` |
| 55137 | Rückmeldung/Anfrage Daten der MaLo | GPKE Teil 4 | NB → LF | 55109 | ✅ | — | ✅ | ✅ | `mako-gpke` / `gpke-stammdatenaenderung` |
| 55156 | Rückmeldung/Anfrage Abr.-Daten BK-Abr. verb. MaLo | GPKE Teil 2 | LF → NB | 55126 | ✅ | — | ✅ | ✅ | `mako-gpke` `gpke-abrechnungsdaten` |
| 55168 | Verpflichtungsanfrage / Aufforderung | WiM Strom Teil 1 | NB → gMSB | — | ✅ | — | ✅ | ✅ | `mako-wim` `wim-device-change` |
| 55169 | Bestätigung Verpflichtungsanfrage | WiM Strom Teil 1 | gMSB → NB | — | ✅ | — | ✅ | ✅ | `mako-wim` `wim-device-change` |
| 55170 | Ablehnung Verpflichtungsanfrage | WiM Strom Teil 1 | gMSB → NB | — | ✅ | — | ✅ | ✅ | `mako-wim` `wim-device-change` |
| 55173 | Änderung der Lokationsbündelstruktur | GPKE Teil 4 | NB → MSB | — | ✅ | — | ✅ | ✅ | `mako-gpke` `gpke-stammdatenaenderung` |
| 55175 | Änderung der Lokationsbündelstruktur | GPKE Teil 4 | NB → LF | — | ✅ | — | ✅ | ✅ | `mako-gpke` `gpke-stammdatenaenderung` |
| 55177 | Rückmeldung/Anfrage Lokationsbündelstruktur | GPKE Teil 4 | MSB → NB | 55173 | ✅ | — | ✅ | ✅ | `mako-gpke` `gpke-stammdatenaenderung` |
| 55180 | Rückmeldung/Anfrage Lokationsbündelstruktur | GPKE Teil 4 | LF → NB | 55175 | ✅ | — | ✅ | ✅ | `mako-gpke` `gpke-stammdatenaenderung` |
| 55194 | Antowrt auf GDA (Strom an Gas) | GPKE Teil 4 | NB → MSB | — | ✅ | — | ✅ | ✅ | `mako-geli-gas` `geli-gas-datenabruf` |
| 55195 | Bilanzierungsgebietsclearingliste | MaBiS | ÜNB → NB | — | ✅ | — | ✅ | ✅ | `mako-mabis` `mabis-listenabgleich` |
| 55196 | Antwort auf Bilanzierungsgebietsclearingliste | MaBiS | NB → ÜNB | — | ✅ | — | ✅ | ✅ | `mako-mabis` `mabis-listenabgleich` |
| 55197 | Aktivierung ZP tägliche AAÜZ | MaBiS | ANB → ÜNB | — | ✅ | — | ✅ | ✅ | `mako-mabis` `mabis-zp-lifecycle` |
| 55198 | Deaktivierung tägliche AAÜZ | MaBiS | ANB → ÜNB | — | ✅ | — | ✅ | ✅ | `mako-mabis` `mabis-zp-lifecycle` |
| 55199 | Aktivierung ZP LF-AASZR | MaBiS | ANB → LF | — | ✅ | — | ✅ | ✅ | `mako-mabis` `mabis-zp-lifecycle` |
| 55200 | Deaktivierung ZP LF-AASZR | MaBiS | ANB → LF | — | ✅ | — | ✅ | ✅ | `mako-mabis` `mabis-zp-lifecycle` |
| 55201 | LF-AACL | MaBiS | NB → LF | — | ✅ | — | ✅ | ✅ | `mako-mabis` `mabis-listenabgleich` |
| 55202 | Korrekturliste LF-AACL | MaBiS | LF → NB | `E_0097` / `E_0096` | ✅ | — | ✅ | ✅ | `mako-mabis` `mabis-listenabgleich` |
| 55203 | Aktivierung ZP monatliche AAÜZ | MaBiS | ANB → BIKO | — | ✅ | — | ✅ | ✅ | `mako-mabis` `mabis-zp-lifecycle` |
| 55204 | Antwort auf Aktivierung ZP | MaBiS | BIKO → ANB | — | ✅ | — | ✅ | ✅ | `mako-mabis` `mabis-zp-lifecycle` |
| 55205 | Weiterleitung Aktivierung ZP | MaBiS | BIKO → BKV | — | ✅ | — | ✅ | ✅ | `mako-mabis` `mabis-zp-lifecycle` |
| 55206 | Deaktivierung ZP monatliche AAÜZ | MaBiS | ANB → BIKO | — | ✅ | — | ✅ | ✅ | `mako-mabis` `mabis-zp-lifecycle` |
| 55207 | Antwort auf Deaktivierung ZP | MaBiS | BIKO → ANB | — | ✅ | — | ✅ | ✅ | `mako-mabis` `mabis-zp-lifecycle` |
| 55208 | Weiterleitung Deaktivierung ZP | MaBiS | BIKO → BKV | — | ✅ | — | ✅ | ✅ | `mako-mabis` `mabis-zp-lifecycle` |
| 55209 | Aktivierung ZP monatliche AAÜZ | MaBiS | ANB → BIKO | — | ✅ | — | ✅ | ✅ | `mako-mabis` `mabis-zp-lifecycle` |
| 55210 | Antwort auf Aktiveirung ZP | MaBiS | BIKO → ANB | — | ✅ | — | ✅ | ✅ | `mako-mabis` `mabis-zp-lifecycle` |
| 55211 | Weiterleitung Aktivierung ZP | MaBiS | BIKO → BKV | — | ✅ | — | ✅ | ✅ | `mako-mabis` `mabis-zp-lifecycle` |
| 55212 | Deaktivierung ZP monatliche AAÜZ | MaBiS | ANB → BIKO | — | ✅ | — | ✅ | ✅ | `mako-mabis` `mabis-zp-lifecycle` |
| 55213 | Antwort auf Deaktivierung ZP | MaBiS | BIKO → ANB | — | ✅ | — | ✅ | ✅ | `mako-mabis` `mabis-zp-lifecycle` |
| 55214 | Weiterleitung Deaktivierung ZP | MaBiS | BIKO → BKV | — | ✅ | — | ✅ | ✅ | `mako-mabis` `mabis-zp-lifecycle` |
| 55218 | Abr.-Daten NNA | GPKE Teil 2 / AWH NBW | NB → LF · NBA → NBN | — | ✅ | — | ✅ | ✅ | `mako-gpke` `gpke-stammdatenaenderung` |
| 55220 | Rückmeldung/Anfrage Abr.-Daten NNA | GPKE Teil 2 | LF → NB | 55218 | ✅ | — | ✅ | ✅ | `mako-gpke` `gpke-abrechnungsdaten` |
| 55223 | DZÜ-Liste | MaBiS | ÜNB → NB | — | ✅ | — | ✅ | ✅ | `mako-mabis` `mabis-listenabgleich` |
| 55224 | Antwort auf DZÜ-Liste | MaBiS | NB → ÜNB | — | ✅ | — | ✅ | ✅ | `mako-mabis` `mabis-listenabgleich` |
| 55225 | Änderung Blindabr.-Daten der NeLo | GPKE Teil 4 / AWH NBW | NB → LF · NBA → NBN | — | ✅ | — | ✅ | ✅ | `mako-gpke` `gpke-stammdatenaenderung` |
| 55227 | Rückmeldung/Anfrage Blindabr.-Daten der NeLo | GPKE Teil 4 | LF → NB | 55225 | ✅ | — | ✅ | ✅ | `mako-gpke` `gpke-stammdatenaenderung` |
| 55230 | Änderung Blindabr.-Daten der NeLo | GPKE Teil 4 | LF → NB | — | ✅ | — | ✅ | ✅ | `mako-gpke` / `gpke-stammdatenaenderung` |
| 55232 | Rückmeldung/Anfrage Blindabr.-Daten der NeLo | GPKE Teil 4 | NB → LF | 55230 | ✅ | — | ✅ | ✅ | `mako-gpke` / `gpke-stammdatenaenderung` |
| 55235 | Zuordnung ZP der NGZ zur NZR | AWH MaBiS-Ergänzung | NB → NB · NB → ÜNB | — | ✅ | — | ✅ | ✅ | `mako-mabis` `mabis-zp-lifecycle` |
| 55236 | Beendigung Zuordnung ZP der NGZ zur NZR | AWH MaBiS-Ergänzung | NB → NB · NB → ÜNB | — | ✅ | — | ✅ | ✅ | `mako-mabis` `mabis-zp-lifecycle` |
| 55237 | Antwort | AWH MaBiS-Ergänzung | NB → NB | 55235 · 55236 | ✅ | — | ✅ | ✅ | `mako-mabis` `mabis-zp-lifecycle` |
| 55238 | Anmeldung in Modell 2 | AWH Modell 2 ladev.scharf. bila. Energie.zuord.möglichkeit | NB → VNB | — | ✅ | — | ✅ | ✅ | `mako-emob` `emob-anmeldung` |
| 55239 | Antwort auf Anmeldung | AWH Modell 2 ladev.scharf. bila. Energie.zuord.möglichkeit | VNB → NB | 55238 | ✅ | — | ✅ | ✅ | `mako-emob` `emob-anmeldung` |
| 55240 | Beendigung der Zuordnung zur Marktlokation | AWH Modell 2 ladev.scharf. bila. Energie.zuord.möglichkeit | VNB → LF | — | ✅ | — | ✅ | ✅ | `mako-emob` `emob-zuordnungsende` |
| 55241 | Antwort auf Beendigung | AWH Modell 2 ladev.scharf. bila. Energie.zuord.möglichkeit | LF → VNB | 55240 | ✅ | — | ✅ | ✅ | `mako-emob` `emob-zuordnungsende` |
| 55242 | Abmeldung aus dem Modell 2 | AWH Modell 2 ladev.scharf. bila. Energie.zuord.möglichkeit | NB → VNB | — | ✅ | — | ✅ | ✅ | `mako-emob` `emob-abmeldung` |
| 55243 | Antwort auf Abmeldung | AWH Modell 2 ladev.scharf. bila. Energie.zuord.möglichkeit | VNB → NB | 55242 | ✅ | — | ✅ | ✅ | `mako-emob` `emob-abmeldung` |
| 55553 | Daten auf individuelle Bestellung | GPKE Teil 4 | MSB → NB · MSB → LF · MSB → MSB | — | ✅ | — | ✅ | ✅ | `mako-gpke` `gpke-stammdatenaenderung` |
| 55555 | Anfrage Daten der individuellen Bestellung | GPKE Teil 4 | NB → MSB · LF → MSB · MSB → MSB | 55553 | ✅ | — | ✅ | ✅ | `mako-gpke` `gpke-anfrage-bestellung` |
| 55557 | Änderung MSB-Abr.-Daten der MaLo | GPKE Teil 4 | MSB → NB | — | ✅ | — | ✅ | ✅ | `mako-gpke` `gpke-stammdatenaenderung` |
| 55559 | Rückmeldung/Anfrage MSB-Abr.-Daten der MaLo | GPKE Teil 4 | NB → MSB | 55557 | ✅ | — | ✅ | ✅ | `mako-gpke` / `gpke-stammdatenaenderung` |
| 55600 | Anmeldung neuer verb. MaLo | GPKE Teil 2 | LF → NB | — | ✅ | — | ✅ | ✅ | `mako-gpke` `gpke-neuanlage` |
| 55601 | Anmeldung neuer erz. MaLo | GPKE Teil 2 | LF → NB | — | ✅ | — | ✅ | ✅ | `mako-gpke` `gpke-neuanlage` |
| 55602 | Bestätigung Anmeldung neuer verb. MaLo | GPKE Teil 2 | NB → LF | 55600 | ✅ | — | ✅ | ✅ | `mako-gpke` `gpke-lf-anmeldung` |
| 55603 | Bestätigung Anmeldung neuer erz. MaLo | GPKE Teil 2 | NB → LF | 55601 | ✅ | — | ✅ | ✅ | `mako-gpke` `gpke-lf-anmeldung` |
| 55604 | Ablehnung Anmeldung neuer verb. MaLo | GPKE Teil 2 | NB → LF | 55600 | ✅ | — | ✅ | ✅ | `mako-gpke` `gpke-lf-anmeldung` |
| 55605 | Ablehnung Anmeldung neuer erz. MaLo | GPKE Teil 2 | NB → LF | 55601 | ✅ | — | ✅ | ✅ | `mako-gpke` `gpke-lf-anmeldung` |
| 55607 | Ankündigung Zuordnung / Zuordnung des LF zur MaLo/ Tranche | GPKE Teil 2 | NB → LFN (Notiz "LF des Unternehmens Netzbetreiber") · NB → LFN | — | ✅ | — | ✅ | ✅ | `mako-gpke` `gpke-ankuendigung-zuordnung-lf` (LFN), `gpke-generation-assignment` (NB, cases 2–4) |
| 55608 | Bestätigung Zuordnung des LF zur MaLo/ Tranche | GPKE Teil 2 | LFN (Notiz "LF des Unternehmens Netzbetreiber") → NB · LFN → NB | — | ✅ | — | ✅ | ✅ | `mako-gpke` / `gpke-generation-assignment` |
| 55609 | Ablehnung Zuordnung des LF zur MaLo/ Tranche | GPKE Teil 2 | LFN (Notiz "LF des Unternehmens Netzbetreiber") → NB · LFN → NB | — | ✅ | — | ✅ | ✅ | `mako-gpke` / `gpke-generation-assignment` |
| 55611 | Beendigung der Zuordnung des MSB zur MaLo / MeLo | GPKE Teil 2 | NB → MSB · NB → MSBZ | — | ✅ | — | ✅ | ✅ | `mako-gpke` `gpke-zuordnungsmeldung` |
| 55613 | Abr.-Daten BK-Abr. verb. MaLo | GPKE Teil 2 | NB → ÜNB | — | ✅ | — | ✅ | ✅ | — (NB → ÜNB; the receiver is a ÜNB, which mako does not deploy) |
| 55614 | Rückmeldung/Anfrage Abr.-Daten BK-Abr. verb. MaLo | GPKE Teil 2 | ÜNB → NB | 55613 | ✅ | — | ✅ | ✅ | `mako-gpke` `gpke-abrechnungsdaten` (answered on 21047 out of `E_0618` / `E_0613`) |
| 55615 | Änderung Daten der NeLo | GPKE Teil 4 / AWH NBW | NB → LF · NBA → NBN | — | ✅ | — | ✅ | ✅ | `mako-gpke` / `gpke-stammdatenaenderung` |
| 55616 | Änderung Daten der MaLo | GPKE Teil 4 / AWH NBW | NB → LF · NBA → NBN | — | ✅ | — | ✅ | ✅ | `mako-gpke` / `gpke-stammdatenaenderung` |
| 55617 | Änderung Daten der TR | GPKE Teil 4 / AWH NBW | NB → LF · NBA → NBN | — | ✅ | — | ✅ | ✅ | `mako-gpke` / `gpke-stammdatenaenderung` |
| 55618 | Änderung Daten der SR | GPKE Teil 4 / AWH NBW | NB → LF · NBA → NBN | — | ✅ | — | ✅ | ✅ | `mako-gpke` / `gpke-stammdatenaenderung` |
| 55619 | Änderung Daten der Tranche | GPKE Teil 4 / AWH NBW | NB → LF · NBA → NBN | — | ✅ | — | ✅ | ✅ | `mako-gpke` / `gpke-stammdatenaenderung` |
| 55620 | Änderung Daten der MeLo | GPKE Teil 4 / AWH NBW | NB → LF · NBA → NBN | — | ✅ | — | ✅ | ✅ | `mako-gpke` / `gpke-stammdatenaenderung` |
| 55621 | Rückmeldung/Anfrage Daten zur NeLo | GPKE Teil 4 | LF → NB | 55615 | ✅ | — | ✅ | ✅ | `mako-gpke` / `gpke-stammdatenaenderung` |
| 55622 | Rückmeldung/Anfrage Daten der MaLo | GPKE Teil 4 | LF → NB | 55616 | ✅ | — | ✅ | ✅ | `mako-gpke` / `gpke-stammdatenaenderung` |
| 55623 | Rückmeldung/Anfrage Daten der TR | GPKE Teil 4 | LF → NB | 55617 | ✅ | — | ✅ | ✅ | `mako-gpke` / `gpke-stammdatenaenderung` |
| 55624 | Rückmeldung/Anfrage Daten der SR | GPKE Teil 4 | LF → NB | 55618 | ✅ | — | ✅ | ✅ | `mako-gpke` / `gpke-stammdatenaenderung` |
| 55625 | Rückmeldung/Anfrage Daten der Tranche | GPKE Teil 4 | LF → NB | 55619 | ✅ | — | ✅ | ✅ | `mako-gpke` / `gpke-stammdatenaenderung` |
| 55626 | Rückmeldung/Anfrage Daten der MeLo | GPKE Teil 4 | LF → NB | 55620 | ✅ | — | ✅ | ✅ | `mako-gpke` / `gpke-stammdatenaenderung` |
| 55627 | Änderung Daten der NeLo | GPKE Teil 4 | NB → MSB | — | ✅ | — | ✅ | ✅ | `mako-gpke` / `gpke-stammdatenaenderung` |
| 55628 | Änderung Daten der MaLo | GPKE Teil 4 | NB → MSB | — | ✅ | — | ✅ | ✅ | `mako-gpke` / `gpke-stammdatenaenderung` |
| 55629 | Änderung Daten der TR | GPKE Teil 4 | NB → MSB | — | ✅ | — | ✅ | ✅ | `mako-gpke` / `gpke-stammdatenaenderung` |
| 55630 | Änderung Daten der SR | GPKE Teil 4 | NB → MSB | — | ✅ | — | ✅ | ✅ | `mako-gpke` / `gpke-stammdatenaenderung` |
| 55632 | Änderung Daten der MeLo | GPKE Teil 4 | NB → MSB | — | ✅ | — | ✅ | ✅ | `mako-gpke` / `gpke-stammdatenaenderung` |
| 55633 | Rückmeldung/Anfrage Daten zur NeLo | GPKE Teil 4 | MSB → NB | 55627 | ✅ | — | ✅ | ✅ | `mako-gpke` / `gpke-stammdatenaenderung` |
| 55634 | Rückmeldung/Anfrage Daten der MaLo | GPKE Teil 4 | MSB → NB | 55628 | ✅ | — | ✅ | ✅ | `mako-gpke` / `gpke-stammdatenaenderung` |
| 55635 | Rückmeldung/Anfrage Daten der TR | GPKE Teil 4 | MSB → NB | 55629 | ✅ | — | ✅ | ✅ | `mako-gpke` / `gpke-stammdatenaenderung` |
| 55636 | Rückmeldung/Anfrage Daten der SR | GPKE Teil 4 | MSB → NB | 55630 | ✅ | — | ✅ | ✅ | `mako-gpke` / `gpke-stammdatenaenderung` |
| 55638 | Rückmeldung/Anfrage Daten der MeLo | GPKE Teil 4 | MSB → NB | 55632 | ✅ | — | ✅ | ✅ | `mako-gpke` / `gpke-stammdatenaenderung` |
| 55639 | Änderung Daten der NeLo | GPKE Teil 4 | MSB → NB | — | ✅ | — | ✅ | ✅ | `mako-gpke` / `gpke-stammdatenaenderung` |
| 55640 | Änderung Daten der MaLo | GPKE Teil 4 | MSB → NB | — | ✅ | — | ✅ | ✅ | `mako-gpke` / `gpke-stammdatenaenderung` |
| 55641 | Änderung Daten der SR | GPKE Teil 4 | MSB → NB | — | ✅ | — | ✅ | ✅ | `mako-gpke` / `gpke-stammdatenaenderung` |
| 55642 | Änderung Daten der Tranche | GPKE Teil 4 | MSB → NB | — | ✅ | — | ✅ | ✅ | `mako-gpke` / `gpke-stammdatenaenderung` |
| 55643 | Änderung Daten der MeLo | GPKE Teil 4 | MSB → NB | — | ✅ | — | ✅ | ✅ | `mako-gpke` / `gpke-stammdatenaenderung` |
| 55644 | Rückmeldung/Anfrage Daten der NeLo | GPKE Teil 4 | NB → MSB | 55639 | ✅ | — | ✅ | ✅ | `mako-gpke` / `gpke-stammdatenaenderung` |
| 55645 | Rückmeldung/Anfrage Daten der MaLo | GPKE Teil 4 | NB → MSB | 55640 | ✅ | — | ✅ | ✅ | `mako-gpke` / `gpke-stammdatenaenderung` |
| 55646 | Rückmeldung/Anfrage Daten der SR | GPKE Teil 4 | NB → MSB | 55641 | ✅ | — | ✅ | ✅ | `mako-gpke` / `gpke-stammdatenaenderung` |
| 55647 | Rückmeldung/Anfrage Daten der Tranche | GPKE Teil 4 | NB → MSB | 55642 | ✅ | — | ✅ | ✅ | `mako-gpke` / `gpke-stammdatenaenderung` |
| 55648 | Rückmeldung/Anfrage Daten der MeLo | GPKE Teil 4 | NB → MSB | 55643 | ✅ | — | ✅ | ✅ | `mako-gpke` / `gpke-stammdatenaenderung` |
| 55649 | Änderung Daten der NeLo | GPKE Teil 4 | MSB → LF | — | ✅ | — | ✅ | ✅ | `mako-gpke` / `gpke-stammdatenaenderung` |
| 55650 | Änderung Daten der MaLo | GPKE Teil 4 | MSB → LF | — | ✅ | — | ✅ | ✅ | `mako-gpke` / `gpke-stammdatenaenderung` |
| 55651 | Änderung Daten der SR | GPKE Teil 4 | MSB → LF | — | ✅ | — | ✅ | ✅ | `mako-gpke` / `gpke-stammdatenaenderung` |
| 55652 | Änderung Daten der Tranche | GPKE Teil 4 | MSB → LF | — | ✅ | — | ✅ | ✅ | `mako-gpke` / `gpke-stammdatenaenderung` |
| 55653 | Änderung Daten der MeLo | GPKE Teil 4 | MSB → LF | — | ✅ | — | ✅ | ✅ | `mako-gpke` / `gpke-stammdatenaenderung` |
| 55654 | Rückmeldung/Anfrage Daten der NeLo | GPKE Teil 4 | LF → MSB | 55649 | ✅ | — | ✅ | ✅ | `mako-gpke` / `gpke-stammdatenaenderung` |
| 55655 | Rückmeldung/Anfrage Daten der MaLo | GPKE Teil 4 | LF → MSB | 55650 | ✅ | — | ✅ | ✅ | `mako-gpke` / `gpke-stammdatenaenderung` |
| 55656 | Rückmeldung/Anfrage Daten der SR | GPKE Teil 4 | LF → MSB | 55651 | ✅ | — | ✅ | ✅ | `mako-gpke` / `gpke-stammdatenaenderung` |
| 55657 | Rückmeldung/Anfrage Daten der Tranche | GPKE Teil 4 | LF → MSB | 55652 | ✅ | — | ✅ | ✅ | `mako-gpke` / `gpke-stammdatenaenderung` |
| 55658 | Rückmeldung/Anfrage Daten der MeLo | GPKE Teil 4 | LF → MSB | 55653 | ✅ | — | ✅ | ✅ | `mako-gpke` / `gpke-stammdatenaenderung` |
| 55659 | Änderung Daten der NeLo | GPKE Teil 4 | MSB → MSB | — | ✅ | — | ✅ | ✅ | `mako-gpke` / `gpke-stammdatenaenderung` |
| 55660 | Änderung Daten der MaLo | GPKE Teil 4 | MSB → MSB | — | ✅ | — | ✅ | ✅ | `mako-gpke` / `gpke-stammdatenaenderung` |
| 55661 | Änderung Daten der SR | GPKE Teil 4 | MSB → MSB | — | ✅ | — | ✅ | ✅ | `mako-gpke` / `gpke-stammdatenaenderung` |
| 55662 | Änderung Daten der Tranche | GPKE Teil 4 | MSB → MSB | — | ✅ | — | ✅ | ✅ | `mako-gpke` / `gpke-stammdatenaenderung` |
| 55663 | Änderung Daten der MeLo | GPKE Teil 4 | MSB → MSB | — | ✅ | — | ✅ | ✅ | `mako-gpke` / `gpke-stammdatenaenderung` |
| 55664 | Rückmeldung/Anfrage Daten der NeLo | GPKE Teil 4 | MSB → MSB | 55659 | ✅ | — | ✅ | ✅ | `mako-gpke` / `gpke-stammdatenaenderung` |
| 55665 | Rückmeldung/Anfrage Daten der MaLo | GPKE Teil 4 | MSB → MSB | 55660 | ✅ | — | ✅ | ✅ | `mako-gpke` / `gpke-stammdatenaenderung` |
| 55666 | Rückmeldung/Anfrage Daten der SR | GPKE Teil 4 | MSB → MSB | 55661 | ✅ | — | ✅ | ✅ | `mako-gpke` / `gpke-stammdatenaenderung` |
| 55667 | Rückmeldung/Anfrage Daten der Tranche | GPKE Teil 4 | MSB → MSB | 55662 | ✅ | — | ✅ | ✅ | `mako-gpke` / `gpke-stammdatenaenderung` |
| 55669 | Rückmeldung/Anfrage Daten der MeLo | GPKE Teil 4 | MSB → MSB | 55663 | ✅ | — | ✅ | ✅ | `mako-gpke` / `gpke-stammdatenaenderung` |
| 55670 | Stammdaten BK-Treue | GPKE Teil 4 | NB → ÜNB | — | ✅ | — | ✅ | ✅ | `mako-gpke` / `gpke-stammdatenaenderung` |
| 55671 | Rückmeldung auf Stammdaten BK-Treue | GPKE Teil 4 | ÜNB → NB | 55670 | ✅ | — | ✅ | ✅ | `mako-gpke` / `gpke-stammdatenaenderung` |
| 55672 | Abr.-Daten BK-Abr. erz. Malo | GPKE Teil 2 / AWH NBW | NB → LF · NBA → NBN | — | ✅ | — | ✅ | ✅ | `mako-gpke` `gpke-stammdatenaenderung` |
| 55673 | Rückmeldung/Anfrage Abr.-Daten BK-Abr. erz. Malo | GPKE Teil 2 | LF → NB | 55672 | ✅ | — | ✅ | ✅ | `mako-gpke` `gpke-abrechnungsdaten` |
| 55674 | Abr.-Daten BK-Abr. erz. Malo | GPKE Teil 2 | NB → ÜNB | — | ✅ | — | ✅ | ✅ | — (NB → ÜNB; the receiver is a ÜNB, which mako does not deploy) |
| 55675 | Rückmeldung/Anfrage Abr.-Daten BK-Abr. erz. Malo | GPKE Teil 2 | ÜNB → NB | 55674 | ✅ | — | ✅ | ✅ | `mako-gpke` `gpke-abrechnungsdaten` (answered on 21047 out of `E_0618` / `E_0613`) |
| 55684 | Änderung Daten der MaLo | GPKE Teil 4 | MSB → ÜNB | — | ✅ | — | ✅ | ✅ | `mako-gpke` / `gpke-stammdatenaenderung` |
| 55685 | Rückmeldung/Anfrage Daten der MaLo | GPKE Teil 4 | ÜNB → MSB | 55684 | ✅ | — | ✅ | ✅ | `mako-gpke` / `gpke-stammdatenaenderung` |
| 55686 | Änderung Daten der Tranche | GPKE Teil 4 | MSB → ÜNB | — | ✅ | — | ✅ | ✅ | `mako-gpke` / `gpke-stammdatenaenderung` |
| 55687 | Rückmeldung/Anfrage Daten der Tranche | GPKE Teil 4 | ÜNB → MSB | 55686 | ✅ | — | ✅ | ✅ | `mako-gpke` / `gpke-stammdatenaenderung` |
| 55688 | Änderung Daten der MaLo | GPKE Teil 4 | NB → ÜNB | — | ✅ | — | ✅ | ✅ | `mako-gpke` / `gpke-stammdatenaenderung` |
| 55689 | Rückmeldung/Anfrage Daten der MaLo | GPKE Teil 4 | ÜNB → NB | — | ✅ | — | ✅ | ✅ | `mako-gpke` / `gpke-stammdatenaenderung` |
| 55690 | Lokationsbündelstruktur und DB | AWH NBW | NBA → NBN | — | — | — | ✅ | ✅ | — (makod has no receiver for the NBN; UTILMD AHB Strom 2.2, ch. 9.1.10, pp. 371, 381) |
| 55691 | Änderung Paket-ID der MaLo | GPKE Teil 4 / AWH NBW | NB → LF · NB → MSB · NB → ÜNB · NBA → NBN | — | ✅ | — | ✅ | ✅ | `mako-gpke` / `gpke-stammdatenaenderung` |
| 55692 | Rückmeldung/Anfrage Paket-ID der MaLo | GPKE Teil 4 | LF → NB · MSB → NB · ÜNB → NB | 55691 | ✅ | — | ✅ | ✅ | `mako-gpke` / `gpke-stammdatenaenderung` |
| 55693 | Änderung Daten der TR | GPKE Teil 4 | LF → NB | — | — | ✅ | ⚠️ | ✅ | `mako-gpke` / `gpke-stammdatenaenderung` |
| 55694 | Rückmeldung/ Anfrage Daten der TR | GPKE Teil 4 | NB → LF | 55693 | — | ✅ | ⚠️ | ✅ | `mako-gpke` / `gpke-stammdatenaenderung` |

## UTILMD AHB Gas

> **„GeLi Gas 2.0" in the Festlegung column is not stale.** The two names belong
> to different documents and neither supersedes the other: **GeLi Gas 3.0** is
> the BNetzA Anlage zu BK7-06-067 in der Fassung **BK7-24-01-009** (Tenor ab
> 01.01.2026), while **GeLi Gas 2.0** is the BDEW/VKU/GEODE/FNB Gas
> *Anwendungshilfe* (V1.2, 26.03.2026), which still carries its BK7-19-001 title.
> This table is generated from the Anwendungsübersicht Prüfidentifikatoren, which
> indexes the AWH — so a Prüfidentifikator cites „GeLi Gas 2.0" and its Frist
> cites „GeLi Gas 3.0", and both are right.


| PID | Beschreibung | Prozess | Von → An | Reaktion | ⚡ | 🔥 | 3.3 | 4.0 | Crate / Workflow |
|-----|--------------|---------|----------|----------|---|---|-----|-----|------------------|
| 44001 | Anmeldung NN | GeLi Gas 2.0 | LFN → NB | — | — | ✅ | ✅ | ✅ | `mako-geli-gas` `geli-gas-supplier-change` |
| 44002 | Bestätigung Anmeldung | GeLi Gas 2.0 | NB → LFN | — | — | ✅ | ✅ | ✅ | `mako-geli-gas` `geli-gas-lf-anmeldung` |
| 44003 | Ablehnung Anmeldung | GeLi Gas 2.0 | NB → LFN | — | — | ✅ | ✅ | ✅ | `mako-geli-gas` `geli-gas-lf-anmeldung` |
| 44004 | Abmeldung NN | GeLi Gas 2.0 | LF → NB | — | — | ✅ | ✅ | ✅ | `mako-geli-gas` `geli-gas-supplier-change` |
| 44005 | Bestätigung Abmeldung | GeLi Gas 2.0 | NB → LF | — | — | ✅ | ✅ | ✅ | `mako-geli-gas` `geli-gas-lf-anmeldung` |
| 44006 | Ablehnung Abmeldung | GeLi Gas 2.0 | NB → LF | — | — | ✅ | ✅ | ✅ | `mako-geli-gas` `geli-gas-lf-anmeldung` |
| 44007 | Abmeldung NN vom NB | GeLi Gas 2.0 | NB → LF | — | — | ✅ | ✅ | ✅ | `mako-geli-gas` `geli-gas-supplier-change` |
| 44008 | Bestätigung Abmeldung vom NB | GeLi Gas 2.0 | LF → NB | — | — | ✅ | ✅ | ✅ | `mako-geli-gas` `geli-gas-supplier-change` |
| 44009 | Ablehnung Abmeldung vom NB | GeLi Gas 2.0 | LF → NB | — | — | ✅ | ✅ | ✅ | `mako-geli-gas` `geli-gas-supplier-change` |
| 44010 | Abmeldungsanfrage des NB | GeLi Gas 2.0 | NB → LFA | — | — | ✅ | ✅ | ✅ | `mako-geli-gas` `geli-gas-supplier-change` — the GNB sends it from `geli.beendigung-zuordnung.anfragen`, which processd issues when `E_3006` finds the Marktlokation assigned |
| 44011 | Bestätigung Abmeldungsanfrage | GeLi Gas 2.0 | LFA → NB | — | — | ✅ | ✅ | ✅ | `mako-geli-gas` `geli-gas-supplier-change` |
| 44012 | Ablehnung Abmeldungsanfrage | GeLi Gas 2.0 | LFA → NB | — | — | ✅ | ✅ | ✅ | `mako-geli-gas` `geli-gas-supplier-change` |
| 44013 | Anmeldung EoG | GeLi Gas 2.0 | NB → LF | — | — | ✅ | ✅ | ✅ | `mako-geli-gas` `geli-gas-supplier-change` |
| 44014 | Bestätigung EoG Anmeldung | GeLi Gas 2.0 | LF → NB | — | — | ✅ | ✅ | ✅ | `mako-geli-gas` `geli-gas-supplier-change` |
| 44015 | Ablehnung EoG Anmeldung | GeLi Gas 2.0 | LF → NB | — | — | ✅ | ✅ | ✅ | `mako-geli-gas` `geli-gas-supplier-change` |
| 44016 | Kündigung beim alten Lieferanten | GeLi Gas 2.0 | LFN → LFA | — | — | ✅ | ✅ | ✅ | `mako-geli-gas` `geli-gas-supplier-change` |
| 44017 | Bestätigung Kündigung | GeLi Gas 2.0 | LFA → LFN | — | — | ✅ | ✅ | ✅ | `mako-geli-gas` `geli-gas-lf-anmeldung` |
| 44018 | Ablehnung Kündigung | GeLi Gas 2.0 | LFA → LFN | — | — | ✅ | ✅ | ✅ | `mako-geli-gas` `geli-gas-lf-anmeldung` |
| 44019 | Bestandsliste zugeordnete Marktlokationen | GeLi Gas 2.0 | NB → LF | — | — | ✅ | ✅ | ✅ | `mako-geli-gas` `geli-gas-supplier-change` |
| 44020 | Änderungsmeldung zur Bestandsliste | GeLi Gas 2.0 | LF → NB | — | — | ✅ | ✅ | ✅ | `mako-geli-gas` `geli-gas-supplier-change` |
| 44021 | Antwort auf Änderungsmeldung zur Bestandsliste | GeLi Gas 2.0 | NB → LF | — | — | ✅ | ✅ | ✅ | `mako-geli-gas` `geli-gas-supplier-change` |
| 44022 | Anfrage nach Stornierung | WiM Gas / GeLi Gas 2.0 | Sender → Empf. · orig. → orig. | — | — | ✅ | ✅ | ✅ | `mako-geli-gas` `geli-gas-stornierung` |
| 44023 | Bestätigung Anfrage Stornierung | WiM Gas / GeLi Gas 2.0 | Empf. → Sender | — | — | ✅ | ✅ | ✅ | `mako-geli-gas` `geli-gas-lf-anmeldung` |
| 44024 | Ablehnung Anfrage Stornierung | WiM Gas / GeLi Gas 2.0 | Empf. → Sender | — | — | ✅ | ✅ | ✅ | `mako-geli-gas` `geli-gas-lf-anmeldung` |
| 44035 | Antwort auf die Geschäftsdatenanfrage | GeLi Gas 2.0 | NB → LF | 17101 | — | ✅ | ✅ | ✅ | `mako-geli-gas` `geli-gas-geschaeftsdatenanfrage` |
| 44036 | Informationsmeldung über existierende Zuordnung | GeLi Gas 2.0 | NB → LFN | — | — | ✅ | ✅ | ✅ | `mako-geli-gas` `geli-gas-zuordnungsmeldung` |
| 44037 | Informationsmeldung zur Beendigung der Zuordnung | GeLi Gas 2.0 | NB → LFA | — | — | ✅ | ✅ | ✅ | `mako-geli-gas` `geli-gas-zuordnungsmeldung` |
| 44038 | Informationsmeldung zur Aufhebung einer zuk. Zuordnung | GeLi Gas 2.0 | NB → LF | — | — | ✅ | ✅ | ✅ | `mako-geli-gas` `geli-gas-zuordnungsmeldung` |
| 44039 | Kündigung MSB | WiM Gas | MSBN → MSBA | — | — | ✅ | ✅ | ✅ | `mako-wim` `wim-device-change` |
| 44040 | Bestätigung Kündigung MSB | WiM Gas | MSBA → MSBN | — | — | ✅ | ✅ | ✅ | `mako-wim` `wim-device-change` |
| 44041 | Ablehnung Kündigung MSB | WiM Gas | MSBA → MSBN | — | — | ✅ | ✅ | ✅ | `mako-wim` `wim-device-change` |
| 44042 | Anmeldung MSB | WiM Gas | MSBN → NB | — | — | ✅ | ✅ | ✅ | `mako-wim` `wim-device-change` |
| 44043 | Bestätigung Anmeldung MSB | WiM Gas | NB → MSBN | — | — | ✅ | ✅ | ✅ | `mako-wim` `wim-device-change` |
| 44044 | Ablehnung Anmeldung MSB | WiM Gas | NB → MSBN | — | — | ✅ | ✅ | ✅ | `mako-wim` `wim-device-change` |
| 44051 | Ende MSB | WiM Gas | MSBA → NB | — | — | ✅ | ✅ | ✅ | `mako-wim` `wim-device-change` |
| 44052 | Bestätigung Ende MSB | WiM Gas | NB → MSBA | — | — | ✅ | ✅ | ✅ | `mako-wim` `wim-device-change` |
| 44053 | Ablehnung Ende MSB | WiM Gas | NB → MSBA | — | — | ✅ | ✅ | ✅ | `mako-wim` `wim-device-change` |
| 44060 | Antwort auf die Geschäftsdatenanfrage | GeLi Gas 2.0 | NB → MSB | — | — | ✅ | ✅ | ✅ | `mako-geli-gas` `geli-gas-geschaeftsdatenanfrage` |
| 44101 | Stammdaten zur Messlokation | NBW Leitfaden | NBN → MSB | — | — | ✅ | ✅ | ✅ | No MSB workflow imports the NBN’s NBW Messlokation. |
| 44102 | Aktualisierte Stammdaten zur Messlokation | NBW Leitfaden | NBN → MSB | — | — | ✅ | ✅ | ✅ | No MSB workflow applies the NBW update to the Messlokation. |
| 44103 | Stammdaten zur verbrauchenden Marktlokation | NBW Leitfaden | NBN → LF | — | — | ✅ | ✅ | ✅ | No LF workflow imports the NBN’s NBW Marktlokation. |
| 44104 | Aktualisierte Stammdaten zur verbrauchenden Marktlokation | NBW Leitfaden | NBN → LF | — | — | ✅ | ✅ | ✅ | No LF workflow applies the NBW update to the Marktlokation. |
| 44105 | Ablehnung auf Stammdaten zur verbrauchenden Marktlokation | NBW Leitfaden | LF → NBN | — | — | ✅ | ✅ | ✅ | No NBN workflow matches this refusal to its NBW Stammdaten. |
| 44109 | Nicht bila.rel Änderung vom LF | GeLi Gas 2.0 | LF → NB | — | — | ✅ | ✅ | ✅ | `mako-geli-gas` / `geli-gas-stammdatenaenderung` |
| 44111 | Antwort auf Änderung vom LF | GeLi Gas 2.0 | NB → LF | 44109 | — | ✅ | ✅ | ✅ | `mako-geli-gas` / `geli-gas-stammdatenaenderung` |
| 44112 | Nicht bila.rel. Änderung vom NB | Marktraumumstellung / WiM Gas / GeLi Gas 2.0 | NB → LF | — | — | ✅ | ✅ | ✅ | `mako-geli-gas` / `geli-gas-stammdatenaenderung` |
| 44113 | Nicht bila.rel. Änderung vom NB | Marktraumumstellung / GeLi Gas 2.0 | NB → MSB | — | — | ✅ | ✅ | ✅ | `mako-geli-gas` / `geli-gas-stammdatenaenderung` |
| 44115 | Antwort auf Änderung vom NB | Marktraumumstellung / GeLi Gas 2.0 | MSB → NB · LF → NB | 44112, 44113 | — | ✅ | ✅ | ✅ | `mako-geli-gas` / `geli-gas-stammdatenaenderung` |
| 44116 | Änderung vom MSB mit Abhängigkeiten | GeLi Gas 2.0 | MSB → NB | — | — | ✅ | ✅ | ✅ | `mako-geli-gas` / `geli-gas-stammdatenaenderung` |
| 44117 | Änderung vom MSB mit Abhängigkeiten | GeLi Gas 2.0 | NB → LF | — | — | ✅ | ✅ | ✅ | `mako-geli-gas` / `geli-gas-stammdatenaenderung` |
| 44119 | Antwort auf Änderung vom MSB | GeLi Gas 2.0 | NB → MSB · LF → NB | 44116, 44117 | — | ✅ | ✅ | ✅ | `mako-geli-gas` / `geli-gas-stammdatenaenderung` |
| 44120 | Bila.rel. Änderung vom LF | Marktraumumstellung / GeLi Gas 2.0 | LF → NB | — | — | ✅ | ✅ | ✅ | `mako-geli-gas` / `geli-gas-stammdatenaenderung` |
| 44121 | Antwort auf Änderung vom LF | Marktraumumstellung / GeLi Gas 2.0 | NB → LF | 44120 | — | ✅ | ✅ | ✅ | `mako-geli-gas` / `geli-gas-stammdatenaenderung` |
| 44123 | Bila.rel. Änderung vom NB mit Abhängigkeiten | GeLi Gas 2.0 | NB → LF | — | — | ✅ | ✅ | ✅ | `mako-geli-gas` / `geli-gas-stammdatenaenderung` |
| 44124 | Antwort auf Änderung vom NB | GeLi Gas 2.0 | LF → NB | 44123 | — | ✅ | ✅ | ✅ | `mako-geli-gas` / `geli-gas-stammdatenaenderung` |
| 44137 | Nicht bila. rel. Anfrage an LF | GeLi Gas 2.0 | NB → LF | — | — | ✅ | ✅ | ✅ | `mako-geli-gas` / `geli-gas-stammdatenaenderung` |
| 44138 | Antwort auf Anfrage | GeLi Gas 2.0 | LF → NB | 44137 | — | ✅ | ✅ | ✅ | `mako-geli-gas` / `geli-gas-stammdatenaenderung` |
| 44139 | Nicht bila.rel. Anfrage an NB | Marktraumumstellung / GeLi Gas 2.0 | LF → NB | — | — | ✅ | ✅ | ✅ | `mako-geli-gas` / `geli-gas-stammdatenaenderung` |
| 44140 | Nicht bila.rel. Anfrage an NB | Marktraumumstellung / GeLi Gas 2.0 | MSB → NB | — | — | ✅ | ✅ | ✅ | `mako-geli-gas` / `geli-gas-stammdatenaenderung` |
| 44142 | Antwort auf Anfrage | Marktraumumstellung / GeLi Gas 2.0 | NB → LF · NB → MSB | 44139, 44140 | — | ✅ | ✅ | ✅ | `mako-geli-gas` / `geli-gas-stammdatenaenderung` |
| 44143 | Anfrage an MSB mit Abhängigkeiten | GeLi Gas 2.0 | LF → NB | — | — | ✅ | ✅ | ✅ | `mako-geli-gas` / `geli-gas-stammdatenaenderung` |
| 44145 | Antwort auf Anfrage | GeLi Gas 2.0 | NB → LF | 44143 | — | ✅ | ✅ | ✅ | `mako-geli-gas` / `geli-gas-stammdatenaenderung` |
| 44146 | Ablehnung der Anfrage | GeLi Gas 2.0 | NB → LF | 44143 | — | ✅ | ✅ | ✅ | `mako-geli-gas` / `geli-gas-stammdatenaenderung` |
| 44147 | Anfrage an MSB mit Abhängigkeiten | GeLi Gas 2.0 | NB → MSB | — | — | ✅ | ✅ | ✅ | `mako-geli-gas` / `geli-gas-stammdatenaenderung` |
| 44148 | Anfrage an MSB mit Abhängigkeiten | GeLi Gas 2.0 | NB → MSB | — | — | ✅ | ✅ | ✅ | `mako-geli-gas` / `geli-gas-stammdatenaenderung` |
| 44149 | Antwort auf Anfrage | GeLi Gas 2.0 | MSB → NB | 44147, 44148 | — | ✅ | ✅ | ✅ | `mako-geli-gas` / `geli-gas-stammdatenaenderung` |
| 44150 | Bila. rel. Anfrage an LF | GeLi Gas 2.0 | NB → LF | — | — | ✅ | ✅ | ✅ | `mako-geli-gas` / `geli-gas-stammdatenaenderung` |
| 44151 | Antwort auf Anfrage | GeLi Gas 2.0 | LF → NB | 44150 | — | ✅ | ✅ | ✅ | `mako-geli-gas` / `geli-gas-stammdatenaenderung` |
| 44152 | Ablehnung der Anfrage | GeLi Gas 2.0 | LF → NB | 44150 | — | ✅ | ✅ | ✅ | `mako-geli-gas` / `geli-gas-stammdatenaenderung` |
| 44156 | Bila.rel. Anfrage an NB mit Abhängigkeiten | GeLi Gas 2.0 | LF → NB | — | — | ✅ | ✅ | ✅ | `mako-geli-gas` / `geli-gas-stammdatenaenderung` |
| 44157 | Antwort auf Anfrage | GeLi Gas 2.0 | NB → LF | 44156 | — | ✅ | ✅ | ✅ | `mako-geli-gas` / `geli-gas-stammdatenaenderung` |
| 44159 | Änderung vom MSB ohne Abhängigkeiten | GeLi Gas 2.0 | MSB → NB | — | — | ✅ | ✅ | ✅ | `mako-geli-gas` / `geli-gas-stammdatenaenderung` |
| 44160 | Änderung vom MSB ohne Abhängigkeiten | GeLi Gas 2.0 | NB → LF | — | — | ✅ | ✅ | ✅ | `mako-geli-gas` / `geli-gas-stammdatenaenderung` |
| 44161 | Antwort auf Änderung | GeLi Gas 2.0 | NB → MSB · LF → NB | 44159, 44160 | — | ✅ | ✅ | ✅ | `mako-geli-gas` / `geli-gas-stammdatenaenderung` |
| 44162 | Anfrage an MSB ohne Abhängigkeiten | GeLi Gas 2.0 | LF → NB | — | — | ✅ | ✅ | ✅ | `mako-geli-gas` / `geli-gas-stammdatenaenderung` |
| 44163 | Antwort auf Anfrage | GeLi Gas 2.0 | NB → LF | 44162 | — | ✅ | ✅ | ✅ | `mako-geli-gas` / `geli-gas-stammdatenaenderung` |
| 44164 | Ablehnung Anfrage | GeLi Gas 2.0 | NB → LF | 44162 | — | ✅ | ✅ | ✅ | `mako-geli-gas` / `geli-gas-stammdatenaenderung` |
| 44165 | Nicht bila. rel Anfrage an MSB ohne Abhängigkeiten | GeLi Gas 2.0 | NB → MSB | — | — | ✅ | ✅ | ✅ | `mako-geli-gas` / `geli-gas-stammdatenaenderung` |
| 44166 | Nicht bila. rel Anfrage an MSB ohne Abhängigkeiten | GeLi Gas 2.0 | NB → MSB | — | — | ✅ | ✅ | ✅ | `mako-geli-gas` / `geli-gas-stammdatenaenderung` |
| 44167 | Antwort auf Anfrage | GeLi Gas 2.0 | MSB → NB | 44165, 44166 | — | ✅ | ✅ | ✅ | `mako-geli-gas` / `geli-gas-stammdatenaenderung` |
| 44183 | Ende MSB von NB (Information über Stilllegung) | AWH WiM Gas 2.0 | NB → MSB | — | — | ✅ | ⚠️ | ✅ | `mako-wim` / `wim-device-change` |
| 44168 | Verpflichtungsanfrage / Aufforderung | WiM Gas | NB → gMSB | — | — | ✅ | ✅ | ✅ | `mako-wim` `wim-device-change` |
| 44169 | Bestätigung Verpflichtungsanfrage | WiM Gas | gMSB → NB | — | — | ✅ | ✅ | ✅ | `mako-wim` `wim-device-change` |
| 44170 | Ablehnung Verpflichtungsanfrage | WiM Gas | gMSB → NB | — | — | ✅ | ✅ | ✅ | `mako-wim` `wim-device-change` |
| 44175 | Änderung der Marktlokationsstruktur | GeLi Gas 2.0 | NB → LF | — | — | ✅ | ✅ | ✅ | `mako-geli-gas` / `geli-gas-stammdatenaenderung` |
| 44176 | Antwort auf Änderung der Marktlokationsstruktur | GeLi Gas 2.0 | LF → NB | 44175 | — | ✅ | ✅ | ✅ | `mako-geli-gas` / `geli-gas-stammdatenaenderung` |
| 44180 | Anfrage der Marktlokationsstruktur | GeLi Gas 2.0 | LF → NB | — | — | ✅ | ✅ | ✅ | `mako-geli-gas` / `geli-gas-stammdatenaenderung` |
| 44181 | Antwort auf Anfrage der Marktlokationsstruktur | GeLi Gas 2.0 | NB → LF | 44180 | — | ✅ | ✅ | ✅ | `mako-geli-gas` / `geli-gas-stammdatenaenderung` |
| 44182 | Ablehnung der Anfrage der Marktlokationsstruktur | GeLi Gas 2.0 | NB → LF | 44180 | — | ✅ | ✅ | ✅ | `mako-geli-gas` / `geli-gas-stammdatenaenderung` |

## ORDERS AHB

| PID | Beschreibung | Prozess | Von → An | Reaktion | ⚡ | 🔥 | 3.3 | 4.0 | Crate / Workflow |
|-----|--------------|---------|----------|----------|---|---|-----|-----|------------------|
| 17001 | Bestellung Geräteübernahmeangebot | WiM Gas / WiM Strom Teil 1 | MSBN → MSBA | — | ✅ | ✅ | ✅ | ✅ | `mako-wim` `wim-geraeteubernahme` |
| 17002 | Weiterverpflichtung | WiM Gas / WiM Strom Teil 1 | NB → MSB · NB → MSBA | — | ✅ | ✅ | ✅ | ✅ | `mako-wim` `wim-weiterverpflichtung` |
| 17004 | Anforderung von Werten | WiM Strom Teil 2 / GeLi Gas 2.0 | NB → MSB · MSB → MSB · LF → MSB | — | ✅ | ✅ | ✅ | ✅ | `mako-gpke` `gpke-datenabruf-msb` (MSB Strom receives, Ablehnung 2 WT; `gpke-datenabruf` sends) |
| 17005 | Bestellung Angebot Rechnungsabwicklung Messstellenbetrieb — this Bestellung *is* the answer to the QUOTES 15002 Angebot; no ORDRSP answers it | WiM Strom Teil 1 | LF → MSB | 15002 | ✅ | — | ✅ | ✅ | `mako-wim` `wim-rechnungsabwicklung` |
| 17006 | Beendigung Rechnungsabwicklung MSB über LF | WiM Strom Teil 1 | MSB → LF · LF → MSB | — | ✅ | — | ✅ | ✅ | `mako-wim` `wim-rechnungsabwicklung` |
| 17007 | Bestellung von Werten ESA | WiM Strom Teil 2 Kap. 4 | ESA → MSB | — | ✅ | — | ✅ | ✅ | `mako-wim` `wim-wertebestellung` (MSB inbound) / `esa-wertebestellung` (ESA outbound) |
| 17008 | Abbestellung von Werten ESA | WiM Strom Teil 2 Kap. 4 | ESA → MSB | — | ✅ | — | ✅ | ✅ | `mako-wim` `wim-wertebestellung` (MSB inbound) / `esa-wertebestellung` (ESA outbound) |
| 17009 | Ankündigung Gerätewechselabsicht | WiM Gas / WiM Strom Teil 1 | MSBN → MSBA | — | ✅ | ✅ | ✅ | ✅ | `mako-wim` `wim-geraeteubernahme` |
| 17011 | Beauftragung zur Änderung der Technik (Messlokationsänderung Strom) | WiM Strom Teil 1 | NB → MSB · LF → MSB | — | ✅ | — | ✅ | ✅ | `mako-wim` `wim-technik-aenderung` |
| 17101 | Anfrage Stammdaten Marktlokation (Gas) | GeLi Gas 2.0 | LF → NB | — | — | ✅ | ✅ | ✅ | `mako-geli-gas` `geli-gas-geschaeftsdatenanfrage` |
| 17102 | Anfrage von Werten | GPKE Teil 4 / GeLi Gas 2.0 | LF → MSB · LF → NB | — | ✅ | ✅ | ✅ | ✅ | `mako-gpke` `gpke-datenabruf-msb` (MSB Strom receives, 1 WT; `gpke-datenabruf` sends) |
| 17103 | Anfrage Brennwert / Zustandszahl | GeLi Gas 2.0 | LF → NB | — | — | ✅ | ✅ | ✅ | `mako-geli-gas` `geli-gas-datenabruf` |
| 17104 | Anfrage vom MSB Gas | GPKE Teil 4 | MSB → NB | — | ✅ | — | ✅ | ✅ | `mako-geli-gas` `geli-gas-datenabruf` |
| 17110 | Anforderung der Allokationsliste | MMM Strom/Gas | LF → NB | — | — | ✅ | ✅ | ✅ | `mako-gabi-gas` `gabi-gas-mmma` (the GNB's receiver; the LF sends it from `mako-gpke` `gpke-allokationsliste`) |
| 17113 | Reklamation von Werten | WiM Gas / WiM Strom Teil 2 | LF → NB · NB → MSB · MSB → MSB · LF → MSB · ÜNB → MSB | — | ✅ | ✅ | ✅ | ✅ | `mako-gpke` `gpke-datenabruf-msb` (MSB Strom receives, Ablehnung 3 WT; `gpke-datenabruf` sends) |
| 17114 | Anforderung bilanzierte Menge | MMM Strom/Gas | NB → ÜNB | — | ✅ | — | ✅ | ⚠️ | `mako-gpke` `gpke-allokationsliste` (ORDERS fv20260401 only — AHB 1.1a Kap. 4.2.2; fv20261001 drops it) |
| 17115 | Sperrauftrag | AWH Sperrprozesse Gas / GPKE Teil 2 | LF → NB | — | ✅ | ✅ | ✅ | ✅ | `mako-gpke` `gpke-sperrung` · `mako-geli-gas` `geli-gas-sperrung-nb` |
| 17116 | Anfrage Sperrung | AWH Sperrprozesse Gas / GPKE Teil 2 | NB → MSB | — | ✅ | ✅ | ✅ | ✅ | `mako-gpke` `gpke-sperrung-msb` (MSB Strom receives, 3 WT, lapse = Zustimmung) · `mako-geli-gas` `geli-gas-sperrung-msb` (gMSB receives, Gas) |
| 17117 | Entsperrauftrag | AWH Sperrprozesse Gas / GPKE Teil 2 | LF → NB | — | ✅ | ✅ | ✅ | ✅ | `mako-gpke` `gpke-sperrung` · `mako-geli-gas` `geli-gas-sperrung-nb` |
| 17118 | Bestellung einer Konfigurationsänderung | GPKE Teil 3 | MSB → MSB | — | ✅ | — | ✅ | ✅ | `mako-gpke` `gpke-konfiguration-aenderung` |
| 17120 | Bestellung Änderung Prognosegrundlage | GPKE Teil 3 | LF → NB | — | ✅ | — | ✅ | ✅ | `mako-gpke` `gpke-konfiguration-aenderung` |
| 17121 | Bestellung Änderung | GPKE Teil 3 | NB → MSB | — | ✅ | — | ✅ | ✅ | `mako-gpke` `gpke-konfiguration-aenderung` |
| 17122 | Reklamation einer Definition | GPKE Teil 3 | LF → NB · MSB → NB · NB → LF · MSB → LF | — | ✅ | — | ✅ | ✅ | `mako-gpke` `gpke-konfiguration-aenderung` |
| 17123 | Bestellung Änderung Zählzeitdefinition | GPKE Teil 3 | LF → NB · LF → MSB | — | ✅ | — | ✅ | ✅ | `mako-gpke` `gpke-konfiguration-aenderung` |
| 17126 | Anfrage Stammdaten Messlokation (Gas) | GeLi Gas 2.0 | MSB → NB | — | — | ✅ | ✅ | ✅ | `mako-geli-gas` `geli-gas-geschaeftsdatenanfrage` |
| 17128 | Reklamation einer Konfiguration | GPKE Teil 3 | NB → MSB · LF → MSB · MSB → MSB | — | ✅ | — | ✅ | ✅ | `mako-gpke` `gpke-konfiguration-aenderung` |
| 17129 | Bestellung Beendigung einer Konfiguration | GPKE Teil 3 | NB → MSB · MSB → MSB · LF → MSB | — | ✅ | — | ✅ | ✅ | `mako-gpke` `gpke-konfiguration-aenderung` |
| 17130 | Bestellung einer Konfiguration | GPKE Teil 3 | NB → MSB · MSB → MSB · LF → MSB | — | ✅ | — | ✅ | ✅ | `mako-gpke` `gpke-konfiguration-aenderung` |
| 17131 | Bestellung Angebot einer Konfiguration | GPKE Teil 3 | NB → MSB · LF → MSB | — | ✅ | — | ✅ | ✅ | `mako-gpke` `gpke-konfiguration-aenderung` |
| 17132 | Anfrage Stammdaten (Strom) | GPKE Teil 4 | LF → NB · MSB → NB | — | ✅ | — | ✅ | ✅ | `mako-gpke` `gpke-geschaeftsdatenanfrage` |
| 17133 | Bestellung Änderung Abrechnungsdaten | GPKE Teil 2 | LF → NB | — | ✅ | — | ✅ | ✅ | `mako-gpke` `gpke-konfiguration-aenderung` |
| 17134 | Einrichtung Konfiguration Zuordnung LF von NB | GPKE Teil 3 | NB → MSB | — | ✅ | — | ✅ | ✅ | `mako-gpke` `gpke-konfiguration-aenderung` (MSB receives; the NB sends from `gpke-konfiguration`) |
| 17135 | Einrichtung Konfiguration Zuordnung LF von MSB | GPKE Teil 3 | MSB → MSB | — | ✅ | — | ✅ | ✅ | `mako-gpke` `gpke-konfiguration-aenderung` (the weiterer MSB receives) |
| 17201 | Anforder. normierter Profile und Profilscharen | MaBiS | LF → NB | — | ✅ | — | ✅ | ✅ | `mako-mabis` `mabis-anforderung` |
| 17202 | Anforder. Lieferantenclearingliste | MaBiS | LF → NB · LF → ÜNB | — | ✅ | — | ✅ | ✅ | `mako-mabis` `mabis-anforderung` |
| 17203 | Anforder. Bilanzkreiszuordnungsliste | MaBiS | BKV → NB · BKV → ÜNB | — | ✅ | — | ✅ | ✅ | `mako-mabis` `mabis-anforderung` |
| 17204 | Anforder. Clearingliste BAS | MaBiS | BKV → BIKO | — | ✅ | — | ✅ | ✅ | `mako-mabis` `mabis-anforderung` |
| 17205 | Anforder. Clearingliste DZR | MaBiS | NB → BIKO | — | ✅ | — | ✅ | ✅ | `mako-mabis` `mabis-anforderung` |
| 17206 | Anforderung Bilanzierungsgebietsclearingliste | MaBiS | NB → ÜNB | — | ✅ | — | ✅ | ✅ | `mako-mabis` `mabis-anforderung` |
| 17207 | Ab-/Bestellung BK-SZR auf Aggregationsebene RZ | MaBiS | BKV → ÜNB | — | ✅ | — | ✅ | ✅ | `mako-mabis` `mabis-anforderung` |
| 17208 | Anforderung Clearingliste ÜNB-DZR | MaBiS | ÜNB → BIKO | — | ✅ | — | ✅ | ✅ | `mako-mabis` `mabis-anforderung` |
| 17209 | Anforderung Ausfallarbeit | Redispatch 2.0 | aNB → ANB | — | ✅ | — | ✅ | ✅ | `mako-redispatch` `redispatch-aktivierung` |
| 17210 | Anforderung Lieferantenausfallarbeitsclearingliste | MaBiS | LF → ANB | — | ✅ | — | ✅ | ✅ | `mako-mabis` `mabis-anforderung` |
| 17211 | Reklamation Profile bzw. Profilscharen | MABIS | LF → NB | `E_0100` | ✅ | — | ✅ | ✅ | `mako-mabis` `mabis-profile` |
| 17301 | Anforderung von Stammdaten bzw. Messwerten | HKN-R (NB↔UBA) | HKN-R → NB | — | ✅ | — | ✅ | ✅ | No NB workflow receives the HKN-R request. |

## ORDRSP AHB

| PID | Beschreibung | Prozess | Von → An | Reaktion | ⚡ | 🔥 | 3.3 | 4.0 | Crate / Workflow |
|-----|--------------|---------|----------|----------|---|---|-----|-----|------------------|
| 19001 | Bestellbestätigung | WiM Gas / WiM Strom Teil 1 | MSBA → MSBN | — | ✅ | ✅ | ✅ | ✅ | `mako-wim` `wim-geraeteubernahme-msbn` (MSB roles) |
| 19002 | Ablehnung der Bestellung | WiM Gas / WiM Strom Teil 1 | MSBA → MSBN | — | ✅ | ✅ | ✅ | ✅ | `mako-wim` `wim-geraeteubernahme-msbn` (MSB roles) |
| 19003 | Fortführungsbestätigung | WiM Gas / WiM Strom Teil 1 | MSB → NB · MSBA → NB | — | ✅ | ✅ | ✅ | ✅ | `mako-wim` `wim-weiterverpflichtung` |
| 19004 | Ablehnung Fortführung | WiM Gas / WiM Strom Teil 1 | MSB → NB · MSBA → NB | — | ✅ | ✅ | ✅ | ✅ | `mako-wim` `wim-weiterverpflichtung` |
| 19005 | Bestätigung Auftrag Änderung Technik | WiM Gas / WiM Strom Teil 1 / AWH Änd. Technik | MSB → LF · MSB → NB | — | ✅ | ✅ | ✅ | ✅ | `mako-wim` `wim-technik-aenderung` |
| 19006 | Ablehnung Auftrag Änderung Technik | WiM Gas / WiM Strom Teil 1 / AWH Änd. Technik | MSB → LF · MSB → NB | — | ✅ | ✅ | ✅ | ✅ | `mako-wim` `wim-technik-aenderung` |
| 19007 | Ablehnung Anforderung Werte | WiM Strom Teil 2 / GeLi Gas 2.0 | MSB → NB · MSB → MSB · MSB → LF | 17004 | ✅ | ✅ | ✅ | ✅ | `mako-gpke` `gpke-datenabruf` |
| 19009 | Bestätigung Beendigung Rechnungsabwicklung MSB | WiM Strom Teil 1 | LF → MSB · MSB → LF | 17006 | ✅ | — | ✅ | ✅ | `mako-wim` `wim-rechnungsabwicklung` |
| 19010 | Ablehnung Beendigung Rechnungsabwicklung MSB | WiM Strom Teil 1 | LF → MSB · MSB → LF | 17006 | ✅ | — | ✅ | ✅ | `mako-wim` `wim-rechnungsabwicklung` |
| 19011 | Bestätigung der Ab-/Bestellung von Werten für ESA | WiM Strom Teil 2 Kap. 4 | MSB → ESA | — | ✅ | — | ✅ | ✅ | `mako-wim` `esa-wertebestellung` |
| 19012 | Ablehnung der Ab-/Bestellung von Werten für ESA | WiM Strom Teil 2 Kap. 4 | MSB → ESA | — | ✅ | — | ✅ | ✅ | `mako-wim` `esa-wertebestellung` |
| 19013 | Bestätigung der Stornierung einer Bestellung | WiM Strom Teil 2 | MSB → ESA | — | ✅ | — | ✅ | ✅ | `mako-wim` `esa-wertebestellung` |
| 19014 | Ablehnung der Stornierung einer Bestellung | WiM Strom Teil 2 | MSB → ESA | — | ✅ | — | ✅ | ✅ | `mako-wim` `esa-wertebestellung` |
| 19015 | Bestätigung Gerätewechselabsicht | WiM Gas / WiM Strom Teil 1 | MSBA → MSBN | — | ✅ | ✅ | ✅ | ✅ | `mako-wim` `wim-geraeteubernahme-msbn` (MSB roles) |
| 19016 | Ablehnung Gerätewechselabsicht | WiM Gas / WiM Strom Teil 1 | MSBA → MSBN | — | ✅ | ✅ | ✅ | ✅ | `mako-wim` `wim-geraeteubernahme-msbn` (MSB roles) |
| 19101 | Ablehnung der Anfrage  Stammdaten | GPKE Teil 4 / GeLi Gas 2.0 | NB → MSB · NB → LF | 17101 | ✅ | ✅ | ✅ | ✅ | `mako-gpke` `gpke-geschaeftsdatenanfrage` (Strom, answers 17132) · `mako-geli-gas` `geli-gas-geschaeftsdatenanfrage` (Gas, answers 17101 / 17126; routed by the recipient's Sparte) |
| 19102 | Ablehnung der Anfrage Werte | GPKE Teil 4 / GeLi Gas 2.0 | MSB → LF · NB → LF | 17102 | ✅ | ✅ | ✅ | ✅ | `mako-gpke` `gpke-datenabruf` (Strom) · `mako-geli-gas` `geli-gas-mscons` (Gas) |
| 19103 | Ablehnung der Anfrage Brennwert / Zustandszahl | GeLi Gas 2.0 | NB → LF | — | — | ✅ | ✅ | ✅ | `mako-geli-gas` `geli-gas-datenabruf` |
| 19104 | Ablehnung der Anfrage vom MSB Gas | GPKE Teil 4 | NB → MSB | — | ✅ | — | ✅ | ✅ | `mako-geli-gas` `geli-gas-datenabruf` |
| 19110 | Ablehnung der Anforderung Allokationsliste | MMM Strom/Gas | NB → LF | — | — | ✅ | ✅ | ✅ | `mako-gpke` `gpke-allokationsliste` (sent by `mako-gabi-gas` `gabi-gas-mmma` out of `E_0803` / `G_0001`) |
| 19114 | Ablehnung Reklamation | WiM Gas / WiM Strom Teil 2 | NB → LF · MSB → NB · MSB → MSB · MSB → LF · MSB → ÜNB | — | ✅ | ✅ | ✅ | ✅ | `mako-gpke` `gpke-datenabruf` |
| 19115 | Ablehnung der Anforderung bilanzierte Menge | MMM Strom/Gas | ÜNB → NB | — | ✅ | — | ✅ | ⚠️ | `mako-gpke` `gpke-allokationsliste` |
| 19116 | Bestätigung Sperr-/Entsperrauftrag | AWH Sperrprozesse Gas / GPKE Teil 2 | NB → LF | — | ✅ | ✅ | ✅ | ✅ | `mako-gpke` `gpke-sperrung-lf` · `mako-geli-gas` `geli-gas-sperrung-lf` |
| 19117 | Ablehnung Sperr-/Entsperrauftrag | AWH Sperrprozesse Gas / GPKE Teil 2 | NB → LF | — | ✅ | ✅ | ✅ | ✅ | `mako-gpke` `gpke-sperrung-lf` · `mako-geli-gas` `geli-gas-sperrung-lf` |
| 19118 | Bestätigung Anfrage Sperrung | AWH Sperrprozesse Gas / GPKE Teil 2 | MSB → NB | — | ✅ | ✅ | ✅ | ✅ | `mako-gpke` `gpke-sperrung` · `mako-geli-gas` `geli-gas-sperrung-nb` |
| 19119 | Ablehnung Anfrage Sperrung | AWH Sperrprozesse Gas / GPKE Teil 2 | MSB → NB | — | ✅ | ✅ | ✅ | ✅ | `mako-gpke` `gpke-sperrung` · `mako-geli-gas` `geli-gas-sperrung-nb` |
| 19120 | Mitteilung zur Änderung | GPKE Teil 3 | MSB → NB | 17121 | ✅ | — | ✅ | ✅ | `mako-gpke` `gpke-konfiguration-aenderung` |
| 19121 | Mitteilung zur Änderung Prognosegrundlage | GPKE Teil 3 | NB → LF | 17120 | ✅ | — | ✅ | ✅ | `mako-gpke` `gpke-konfiguration-aenderung` |
| 19123 | Ablehnung Reklamation einer Definition | GPKE Teil 3 | NB → LF · NB → MSB · LF → NB · LF → MSB | — | ✅ | — | ✅ | ✅ | `mako-gpke` `gpke-konfiguration-aenderung` |
| 19124 | Mitteilung zur Änderung Zählzeitdefinition | GPKE Teil 3 | NB → LF · MSB → LF | 17123 | ✅ | — | ✅ | ✅ | `mako-gpke` `gpke-konfiguration-aenderung` |
| 19127 | Mitteilung zur Konfigurationsänderung | GPKE Teil 3 | MSB → MSB | 17118 | ✅ | — | ✅ | ✅ | `mako-gpke` `gpke-konfiguration-aenderung` |
| 19128 | Bestätigung Stornierung Sperr-/Entsperrauftrag | AWH Sperrprozesse Gas / GPKE Teil 2 | NB → LF | — | ✅ | ✅ | ✅ | ✅ | `mako-gpke` `gpke-sperrung-lf` · `mako-geli-gas` `geli-gas-sperrung-lf` |
| 19129 | Ablehnung Stornierung Sperr-/Entsperrauftrag | AWH Sperrprozesse Gas / GPKE Teil 2 | NB → LF | — | ✅ | ✅ | ✅ | ✅ | `mako-gpke` `gpke-sperrung-lf` · `mako-geli-gas` `geli-gas-sperrung-lf` |
| 19130 | Bearbeitungsstand Reklamation Konfiguration | GPKE Teil 3 | MSB → NB · MSB → LF · MSB → MSB | — | ✅ | — | ✅ | ✅ | `mako-gpke` `gpke-konfiguration-aenderung` |
| 19131 | Mitteilung zur Beendigung Konfiguration | GPKE Teil 3 | MSB → NB · MSB → MSB · MSB → LF | 17129 | ✅ | — | ✅ | ✅ | `mako-gpke` `gpke-konfiguration-aenderung` |
| 19132 | Mitteilung zur Bestellung Konfiguration | GPKE Teil 3 | MSB → NB · MSB → MSB · MSB → LF | 17130 | ✅ | — | ✅ | ✅ | `mako-gpke` `gpke-konfiguration-aenderung` |
| 19133 | Bearbeitungsstand Bestellung Änderung Abrechnungsdaten | GPKE Teil 2 | NB → LF | 17133 | ✅ | — | ✅ | ✅ | `mako-gpke` `gpke-konfiguration-aenderung` |
| 19204 | Ablehnung Ab-/Bestellung der Aggregationsebene | MaBiS | ÜNB → BKV | `E_0003` (Bestellung) · `E_0022` (Abbestellung) | ✅ | — | ✅ | ✅ | `mako-mabis` `mabis-anforderung` |
| 19301 | Abl. der Anforderung | HKN-R (NB↔UBA) | NB → HKN-R | `S_0092` | ✅ | — | ✅ | ✅ | — (Herkunftsnachweisregister, not implemented) |
| 19302 | Best. der Anforderung zum Beenden des Abos zur Stammdaten bzw. Messwertübermittlung | HKN-R (NB↔UBA) | NB → HKN-R | `S_0093` | ✅ | — | ✅ | ✅ | — (Herkunftsnachweisregister, not implemented) |

## ORDCHG AHB

| PID | Beschreibung | Prozess | Von → An | Reaktion | ⚡ | 🔥 | 3.3 | 4.0 | Crate / Workflow |
|-----|--------------|---------|----------|----------|---|---|-----|-----|------------------|
| 39000 | Stornierung Sperr-/Entsperrauftrag | AWH Sperrprozesse Gas / GPKE Teil 2 | LF → NB | — | ✅ | ✅ | ✅ | ✅ | `mako-gpke` `gpke-sperrung` · `mako-geli-gas` `geli-gas-sperrung-nb` |
| 39001 | Weiterleitung der Stornierung | AWH Sperrprozesse Gas / GPKE Teil 2 | NB → MSB | — | ✅ | ✅ | ✅ | ✅ | `mako-gpke` `gpke-sperrung-msb` · `mako-geli-gas` `geli-gas-sperrung-msb` (Z51 references the original 17116) |
| 39002 | Stornierung der Bestellung | WiM Strom Teil 2 | ESA → MSB | — | ✅ | — | ✅ | ✅ | `mako-wim` `wim-wertebestellung` |

## IFTSTA AHB

| PID | Beschreibung | Prozess | Von → An | Reaktion | ⚡ | 🔥 | 3.3 | 4.0 | Crate / Workflow |
|-----|--------------|---------|----------|----------|---|---|-----|-----|------------------|
| 21000 | Statusmeldung | MaBiS | LF → NB · LF → ÜNB · LF → ANB | — | ✅ | — | ✅ | ✅ | `mako-mabis` `mabis-billing` |
| 21001 | Statusmeldung | MaBiS | NB → NB | — | ✅ | — | ✅ | ✅ | `mako-mabis` `mabis-billing` |
| 21002 | Abweisung | MaBiS | BIKO → NB · BIKO → ÜNB · BIKO → ANB | — | ✅ | — | ✅ | ✅ | `mako-mabis` `mabis-billing` |
| 21003 | Statusmeldung | MaBiS | BIKO → ÜNB · BIKO → NB · BIKO → ANB | — | ✅ | — | ✅ | ✅ | `mako-mabis` `mabis-billing` |
| 21004 | Statusmeldung | MaBiS | BIKO → NB · BIKO → BKV | — | ✅ | — | ✅ | ✅ | `mako-mabis` `mabis-billing` |
| 21005 | Statusmeldung | MaBiS | NB → BIKO · BKV → BIKO | — | ✅ | — | ✅ | ✅ | `mako-mabis` `mabis-billing` |
| 21007 | Statusmeldung | WiM Gas / WiM Strom Teil 1 | NB → MSBA · NB → LF | — | ✅ | ✅ | ✅ | ✅ | `mako-wim` `wim-device-change` |
| 21009 | Statusmeldung | WiM Gas / WiM Strom Teil 1 | MSBN → NB | — | ✅ | ✅ | ✅ | ✅ | `mako-wim` `wim-device-change` |
| 21010 | Statusmeldung | WiM Gas / WiM Strom Teil 1 | MSBN → NB · gMSB → NB · MSBN → MSBA | — | ✅ | ✅ | ✅ | ✅ | `mako-wim` `wim-device-change` |
| 21011 | Statusmeldung | WiM Gas / WiM Strom Teil 1 | NB → MSBN · NB → MSBA · NB → LF | — | ✅ | ✅ | ✅ | ✅ | `mako-wim` `wim-device-change` |
| 21012 | Statusmeldung | WiM Gas / WiM Strom Teil 1 | NB → MSBN | — | ✅ | ✅ | ✅ | ✅ | `mako-wim` `wim-device-change` |
| 21013 | Statusmeldung | WiM Gas / WiM Strom Teil 1 | NB → MSBA · NB → MSBN · NB → LF | — | ✅ | ✅ | ✅ | ✅ | `mako-wim` `wim-device-change` |
| 21015 | Informationsmeldung (zurückgezogen ab AHB 2.1) | WiM Gas | NB → MSBA | — | — | ✅ | ✅ | ⚠️ | `mako-wim` `wim-device-change` |
| 21018 | Statusmeldung (ab AHB 2.1 nur Strom) | WiM Strom Teil 1 | NB → MSBA | — | ✅ | ✅ | ✅ | ✅ | `mako-wim` `wim-device-change` |
| 21024 | Statusmeldung | WiM Gas | MSB → LF | — | — | ✅ | ✅ | ⚠️ | — (IFTSTA AHB 2.0h ch. 6.5, pp. 39–44, historical Gas success notice) |
| 21025 | Statusmeldung | WiM Gas / WiM Strom Teil 1 / AWH Änd. Technik | MSB → LF · gMSB → LF | `E_0286` | ✅ | ✅ | ✅ | ✅ | — (outbound LF notice) |
| 21026 | Statusmeldung | WiM Gas | MSB → NB | — | — | ✅ | ✅ | ⚠️ | — (IFTSTA AHB 2.0h ch. 6.5, pp. 39–44, historical Gas success notice) |
| 21027 | Statusmeldung | WiM Gas / WiM Strom Teil 1 / AWH Änd. Technik | MSB → NB · wMSB → gMSB · gMSB → NB | `E_0286` | ✅ | ✅ | ✅ | ✅ | `mako-wim` `wim-ersteinbau` (wMSB → gMSB) |
| 21028 | Informationsmeldung | GeLi Gas 2.0 | MSB → NB | — | — | ✅ | ✅ | ✅ | — (Gas MSB information for the NB, no inbound workflow) |
| 21029 | Vorabinformation | WiM Strom Teil 1 | gMSB → LF · gMSB → wMSB · gMSB → NB | — | ✅ | — | ✅ | ✅ | `mako-wim` `wim-ersteinbau` |
| 21030 | iMS-Ersteinbauzust. | WiM Strom Teil 1 | wMSB → gMSB | `E_0233` | ✅ | — | ✅ | ✅ | `mako-wim` `wim-ersteinbau` |
| 21031 | Bestandss. / Eigenausbau iMS | WiM Strom Teil 1 | wMSB → gMSB | `E_0233` | ✅ | — | ✅ | ✅ | `mako-wim` `wim-ersteinbau` |
| 21032 | Antwort auf das Angebot | WiM Strom Teil 1 | LF → MSB | `E_0205` · `E_0208` | ✅ | — | ✅ | ✅ | `mako-wim` `wim-rechnungsabwicklung` |
| 21033 | Ablehnung der Anfrage | GPKE Teil 3 / WiM Strom Teil 1 / WiM Strom Teil 2 / AWH Änd. Technik | MSB → NB · MSB → LF · MSB → ESA | — | ✅ | — | ✅ | ✅ | `mako-wim` `wim-preisanfrage` / `esa-wertebestellung` |
| 21035 | Rückmeld. a. Liefers. | GPKE Teil 2 | LF → NB | — | ✅ | — | ✅ | ✅ | — (NB receipt of a Lieferschein response, no inbound workflow) |
| 21036 | Zeitpunkt des Geräteausbaus | WiM Gas / WiM Strom Teil 1 | MSBN → MSBA | — | ✅ | ✅ | ✅ | ✅ | `mako-wim` `wim-device-change` |
| 21037 | Ansicht NB | Redispatch 2.0 | NB → BTR | — | ✅ | — | ✅ | ✅ | `mako-redispatch` `redispatch-aktivierung` |
| 21038 | Ansicht BTR | Redispatch 2.0 | BTR → NB | — | ✅ | — | ✅ | ✅ | `mako-redispatch` `redispatch-aktivierung` |
| 21039 | Auftragsstatus (Sperren) | AWH Sperrprozesse Gas / GPKE Teil 2 | NB → LF · NB → MSB · NB → ÜNB | — | ✅ | ✅ | ✅ | ✅ | `mako-gpke` `gpke-sperrung-lf` · `mako-geli-gas` `geli-gas-sperrung-lf` (sent by the NB from `gpke-sperrung` · `geli-gas-sperrung-nb`) |
| 21040 | Info Entsperrauftrag | AWH Sperrprozesse Gas / GPKE Teil 2 | NB → MSB | — | ✅ | ✅ | ✅ | ✅ | No MSB workflow receives the Entsperrauftrag notification. |
| 21042 | Umsetzungsstatus (Bestellung WiM) — UC 4.4 Beendigung durch MSB | WiM Strom Teil 2 | MSB → ESA | — | ✅ | — | ✅ | ✅ | `mako-wim` `esa-wertebestellung` |
| 21043 | Bestellungsantwort / -mitteilung | GPKE Teil 3 | NB → LF · MSB → MSB · MSB → NB · MSB → LF | — | ✅ | — | ✅ | ✅ | `mako-gpke` `gpke-konfiguration-aenderung` |
| 21044 | Bestellungsbeendigung | GPKE Teil 3 | MSB → NB · MSB → LF | — | ✅ | — | ✅ | ✅ | `mako-gpke` `gpke-konfiguration-aenderung` |
| 21045 | EnFG Informationen | GPKE Teil 4 | LF → NB | — | ✅ | — | ✅ | ✅ | — (NB receipt of EnFG information, no inbound workflow) |
| 21047 | Bearbeitungsstandsmeldung | GPKE Teil 2 / GPKE Teil 4 | NB → LF · NB → ÜNB · NB → MSB · LF → NB · LF → MSB · MSB → NB · MSB → LF · MSB → MSB · MSB → ÜNB | 55156, 55220, 55673 | ✅ | — | ✅ | ✅ | — (outbound Bearbeitungsstand from the NB; the addressed clearing issuer receives it) |

## MSCONS AHB

| PID | Beschreibung | Prozess | Von → An | Reaktion | ⚡ | 🔥 | 3.3 | 4.0 | Crate / Workflow |
|-----|--------------|---------|----------|----------|---|---|-----|-----|------------------|
| 13002 | Zählerstand (Gas) | WiM Gas / NBW Leitfaden / GeLi Gas 2.0 | MSBN → NB · MSBA → NB · NBA → NBN · LF → NB · MSB → NB · NB → MSB · NB → LF | 17102 | — | ✅ | ✅ | ✅ | `mako-geli-gas` `geli-gas-mscons` |
| 13003 | Summenzeitreihe | MaBiS / AWH Modell 2 ladev.scharf. bila. Energie.zuord.möglichkeit | NB → NB · NB → BIKO · NB → LF · ÜNB → LF · ÜNB → BIKO · BIKO → NB · BIKO → BKV · BIKO → ÜNB · ÜNB → NB · ÜNB → BKV · NB → ÜNB | — | ✅ | — | ✅ | ✅ | `mako-mabis` `mabis-billing` |
| 13005 | EEG-Überf.-ZR | EEG-Überf.-ZR | BIKO → BKV · BIKO → NB | — | ✅ | — | ✅ | ✅ | `mako-gpke` `gpke-messwerte` |
| 13006 | Messwert Storno | WiM Gas / GPKE Teil 2 / WiM Strom Teil 2 / GeLi Gas 2.0 | MSBA → NB · MSBN → NB · NB → LF · MSB → MSB · MSB → NB · MSB → LF · MSB → ÜNB · LF → MSB · NB → MSB | — | ✅ | ✅ | ✅ | ✅ | `mako-gpke` `gpke-messwerte` |
| 13007 | Gasbeschaffenheit | KoV BK-Mgmt Gas / WiM Gas / GeLi Gas 2.0 | NB → LF · NB → NB · MSBN → NB · MSBA → NB · MSB → NB | — | — | ✅ | ✅ | ✅ | `mako-geli-gas` `geli-gas-mscons` |
| 13008 | Lastgang (Gas) | KoV BK-Mgmt Gas / WiM Gas / Marktkommunikation mit der Sicherheitsplattform Gas / GeLi Gas 2.0 | NB → NB · MSBN → NB · MSBA → NB · NB → LF · NB → MSB · NB → MGV · MSB → NB | 17102 | — | ✅ | ✅ | ✅ | `mako-geli-gas` `geli-gas-mscons` |
| 13009 | Energiemenge (Gas) | WiM Gas / GeLi Gas 2.0 | MSBN → NB · MSBA → NB · MSB → NB · NB → MSB · NB → LF | 17102 | — | ✅ | ✅ | ✅ | `mako-geli-gas` `geli-gas-mscons` |
| 13010 | normiertes Profil | MaBiS | NB → MSB · NB → LF | — | ✅ | — | ✅ | ✅ | `mako-mabis` `mabis-profile` |
| 13011 | Profilschar | MaBiS | NB → MSB · NB → LF | — | ✅ | — | ✅ | ✅ | `mako-mabis` `mabis-profile` |
| 13012 | TEP vergh. Werte Referenzmessung | MaBiS | NB → MSB · NB → LF | — | ✅ | — | ✅ | ✅ | `mako-mabis` `mabis-profile` |
| 13013 | Marktlokationsscharfe Allokationsliste Gas (MMMA) | MMM Strom/Gas | NB → LF | — | — | ✅ | ✅ | ✅ | `mako-gabi-gas` `gabi-gas-mmma` |
| 13014 | Marktlokationsscharfe bilanzierte Menge Strom/Gas (MMMA) | MMM Strom/Gas | ÜNB → NB · NB → LF | — | ✅ | ✅ | ✅ | ✅ | `mako-gpke` `gpke-allokationsliste` |
| 13015 | Arbeit Leistungsmax. Kalenderjahr vor Lieferbeginn | GPKE Teil 2 | NB → LF | — | ✅ | — | ✅ | ✅ | `mako-gpke` `gpke-messwerte` |
| 13016 | Energiemenge u. Leistungsmax. (Strom) | GPKE Teil 2 / GPKE Teil 4 / WiM Strom Teil 2 | NB → LF · MSB → LF · MSB → NB | — | ✅ | — | ✅ | ✅ | `mako-gpke` `gpke-messwerte` |
| 13017 | Zählerstand (Strom) | HKN-R (NB↔UBA) / GPKE Teil 4 / WiM Strom Teil 1 / WiM Strom Teil 2 | NB → HKN-R · MSB → LF · MSBN → MSBA · MSBA → MSBN · MSB → MSB · MSB → NB · LF → MSB · NB → MSB | — | ✅ | — | ✅ | ✅ | `mako-gpke` `gpke-messwerte` |
| 13018 | Lastgang Messlokation, Netzkoppelpunkt, Netzlokation | MaBiS / BK-Treue / MaBiS / GPKE Teil 4 / WiM Strom Teil 2 | NB → NB · NB → ÜNB · MSB → LF · MSB → MSB · MSB → NB | — | ✅ | — | ✅ | ✅ | `mako-gpke` `gpke-messwerte` |
| 13019 | Energiemenge (Strom) | HKN-R (NB↔UBA) / GPKE Teil 2 / GPKE Teil 4 / WiM Strom Teil 2 | NB → HKN-R · NB → LF · MSB → LF · MSB → NB | — | ✅ | — | ✅ | ✅ | `mako-gpke` `gpke-messwerte` |
| 13020 | Ausfallarbeitsüberführungszeitreihe | MaBiS | ANB → ÜNB · ANB → BIKO · BIKO → BKV · ÜNB → BIKO · BIKO → ANB | — | ✅ | — | ✅ | ✅ | `mako-mabis` `mabis-billing` |
| 13021 | Übermittlung von meteorologischen Daten | Redispatch 2.0 | BTR → ANB · ANB → aNB | — | ✅ | — | ✅ | ✅ | `mako-redispatch` `redispatch-aktivierung` |
| 13022 | Redispatch 2.0 Einzelzeitreihe Ausfallarbeit | Redispatch 2.0 / MaBiS | NB → BTR · BTR → NB · aNB → ANB · ANB → LF · ANB → aNB | — | ✅ | — | ✅ | ✅ | `mako-redispatch` `redispatch-aktivierung` |
| 13023 | Redispatch 2.0 Ausfallarbeitssummenzeitreihe | MaBiS | ANB → LF | — | ✅ | — | ✅ | ✅ | `mako-mabis` `mabis-billing` |
| 13025 | Lastgang Marktlokation, Tranche | HKN-R (NB↔UBA) / GPKE Teil 4 / WiM Strom Teil 2 | NB → HKN-R · MSB → LF · MSB → NB · MSB → ÜNB | — | ✅ | — | ✅ | ✅ | `mako-gpke` `gpke-messwerte` |
| 13026 | EEG-Überf.-ZR Aufgrund Ausfallarbeit | EEG-Überf.-ZR | BIKO → BKV · BIKO → NB | — | ✅ | — | ✅ | ✅ | No receiver for the BIKO’s transfer between balancing groups and balancing area (MSCONS AHB 3.2 ch. 8.4.2, p. 99). |
| 13027 | Werte nach Typ 2 | WiM Strom Teil 2 | MSB → NB · MSB → LF · MSB → ESA | — | ✅ | — | ✅ | ✅ | `mako-gpke` `gpke-messwerte` |
| 13028 | Grundlage POG-Ermittlung | GPKE Teil 4 | NB → MSB | — | ✅ | — | ✅ | ✅ | No MSB workflow consumes the period quantity (Z47) for POG determination (MSCONS AHB 3.2 ch. 6.3.5, p. 23 and ch. 6.3.8, p. 47). |

## INVOIC AHB

| PID | Beschreibung | Prozess | Von → An | Reaktion | ⚡ | 🔥 | 3.3 | 4.0 | Crate / Workflow |
|-----|--------------|---------|----------|----------|---|---|-----|-----|------------------|
| 31001 | Abschlagsrechnung | GPKE Teil 2 / GeLi Gas 2.0 | NB → LF | — | ✅ | ✅ | ✅ | ✅ | `mako-gpke` `gpke-abrechnung` |
| 31002 | NN-Rechnung | GPKE Teil 2 / GeLi Gas 2.0 | NB → LF | — | ✅ | ✅ | ✅ | ✅ | `mako-gpke` `gpke-abrechnung` |
| 31003 | WiM-Rechnung (Abrechnung von Dienstleistungen im Messwesen) | WiM Strom Teil 1 / WiM Gas | MSBA → NB · MSBA → MSBN · MSBA → MSBN/gMSB | — | ✅ | ✅ | ✅ | ✅ | `mako-wim` `wim-invoic` |
| 31004 | Stornorechnung (**Sparte-neutral, universal**) | WiM Gas / Kapazitätsabrechnung / MMM Strom/Gas / AWH Sperrprozesse Gas / GPKE Teil 2 / GPKE Teil 3 / WiM Strom Teil 1 / WiM Strom Teil 2 / AWH Änd. Technik / GeLi Gas 2.0 | MSBA → NB · MSBA → MSBN · NB → TK/KN · NB → LF · NB → MGV · MSB → NB · MSB → LF · MSBA → MSBN/gMSB · MSB → ESA | — | ✅ | ✅ | ✅ | ✅ | `invoic-checker` `check_storno` (hosted by `wim-invoic`) |
| 31005 | MMM-Rechnung | MMM Strom/Gas | NB → LF | — | ✅ | ✅ | ✅ | ✅ | `mako-gpke` `gpke-abrechnung` |
| 31006 | MMM-selbst ausgest. Rechnung | MMM Strom/Gas | NB → LF | — | ✅ | ✅ | ✅ | ✅ | `mako-gpke` `gpke-abrechnung` |
| 31007 | Aggreg. MMM-Rechnung | MMM Strom/Gas | NB → MGV | — | — | ✅ | ✅ | ✅ | `mako-gabi-gas` `gabi-gas-invoic` |
| 31008 | Aggreg. MMM-selbst ausgest. Rechnung | MMM Strom/Gas | NB → MGV | — | — | ✅ | ✅ | ✅ | `mako-gabi-gas` `gabi-gas-invoic` |
| 31009 | MSB-Rechnung | GPKE Teil 3 / WiM Strom Teil 1 / WiM Strom Teil 2 / AWH Änd. Technik | MSB → NB · MSB → LF · MSB → ESA | — | ✅ | — | ✅ | ✅ | `mako-wim` `wim-invoic` |
| 31010 | Kapazitätsrechnung | Kapazitätsabrechnung | NB → KN | — | — | ✅ | ✅ | ✅ | `mako-gabi-gas` `gabi-gas-invoic` |
| 31011 | Rechnung sonstige Leistung | AWH Sperrprozesse Gas / GPKE Teil 2 | NB → LF | — | ✅ | ✅ | ✅ | ✅ | `mako-geli-gas` `geli-gas-sperrprozesse-invoic` |

## REMADV AHB

| PID | Beschreibung | Prozess | Von → An | Reaktion | ⚡ | 🔥 | 3.3 | 4.0 | Crate / Workflow |
|-----|--------------|---------|----------|----------|---|---|-----|-----|------------------|
| 33001 | Bestätigung | WiM Gas / Kapazitätsabrechnung / MMM Strom/Gas / AWH Sperrprozesse Gas / GPKE Teil 2 / GPKE Teil 3 / WiM Strom Teil 1 / WiM Strom Teil 2 / AWH Änd. Technik / GeLi Gas 2.0 | NB → MSBA · MSBN → MSBA · KN → NB · LF → NB · MGV → NB · NB → MSB · LF → MSB · MSBN/gMSB → MSBA · ESA → MSB | — | ✅ | ✅ | ✅ | ✅ | `mako-gpke` `gpke-abrechnung` · `mako-wim` `wim-invoic` |
| 33002 | Abweisung | WiM Gas / Kapazitätsabrechnung / MMM Strom/Gas / AWH Sperrprozesse Gas / GPKE Teil 2 / GPKE Teil 3 / WiM Strom Teil 1 / WiM Strom Teil 2 / AWH Änd. Technik / GeLi Gas 2.0 | NB → MSBA · MSBN → MSBA · KN → NB · LF → NB · MGV → NB · NB → MSB · LF → MSB · MSBN/gMSB → MSBA · ESA → MSB | — | ✅ | ✅ | ✅ | ✅ | `mako-gpke` `gpke-abrechnung` · `mako-wim` `wim-invoic` |
| 33003 | Strom Abweisung Kopf und Summe | GPKE Teil 2 / GPKE Teil 3 / WiM Strom Teil 1 / WiM Strom Teil 2 / AWH Änd. Technik | LF → NB · NB → MSB · LF → MSB · MSBN/gMSB → MSBA · ESA → MSB | — | ✅ | — | ✅ | ✅ | `mako-wim` `wim-invoic` |
| 33004 | Strom Abweisung Position | GPKE Teil 2 / GPKE Teil 3 / WiM Strom Teil 1 / WiM Strom Teil 2 / AWH Änd. Technik | LF → NB · NB → MSB · LF → MSB · MSBN/gMSB → MSBA · ESA → MSB | — | ✅ | — | ✅ | ✅ | `mako-wim` `wim-invoic` |

## PARTIN AHB

| PID | Beschreibung | Prozess | Von → An | Reaktion | ⚡ | 🔥 | 3.3 | 4.0 | Crate / Workflow |
|-----|--------------|---------|----------|----------|---|---|-----|-----|------------------|
| 37000 | Kommunikationsdaten des LF Strom | GPKE Teil 4 | LF → LF · LF → NB · LF → MSB · LF → ÜNB | — | ✅ | — | ✅ | ✅ | `mako-gpke` `gpke-partin` |
| 37001 | Kommunikationsdaten des NB Strom | GPKE Teil 4 | NB → LF · NB → MSB · NB → NB · NB → BKV · NB → BIKO · NB → ÜNB | — | ✅ | — | ✅ | ✅ | `mako-gpke` `gpke-partin` |
| 37002 | Kommunikationsdaten des MSB Strom | GPKE Teil 4 | MSB → NB · MSB → LF · MSB → ÜNB · MSB → MSB · MSB → ESA | — | ✅ | — | ✅ | ✅ | `mako-gpke` `gpke-partin` |
| 37003 | Kommunikationsdaten des BKV Strom | GPKE Teil 4 | BKV → NB · BKV → BIKO · BKV → ÜNB | — | ✅ | — | ✅ | ✅ | `mako-gpke` `gpke-partin` |
| 37004 | Kommunikationsdaten des BIKO Strom | GPKE Teil 4 | BIKO → NB · BIKO → BKV · BIKO → ÜNB | — | ✅ | — | ✅ | ✅ | `mako-gpke` `gpke-partin` |
| 37005 | Kommunikationsdaten des ÜNB Strom | GPKE Teil 4 | ÜNB → NB · ÜNB → LF · ÜNB → BKV · ÜNB → BIKO · ÜNB → MSB | — | ✅ | — | ✅ | ✅ | `mako-gpke` `gpke-partin` |
| 37006 | Kommunikationsdaten des ESA Strom | GPKE Teil 4 | ESA → MSB | — | ✅ | — | ✅ | ✅ | `mako-gpke` `gpke-partin` |
| 37008 | Kommunikationsdaten des LF Gas | GeLi Gas 2.0 | LF → NB · LF → MSB · LF → LF | — | — | ✅ | ✅ | ✅ | `mako-geli-gas` `geli-gas-partin` |
| 37009 | Kommunikationsdaten des NB Gas | GeLi Gas 2.0 | NB → MSB · NB → LF · NB → NB · NB → MGV | — | — | ✅ | ✅ | ✅ | `mako-geli-gas` `geli-gas-partin` |
| 37010 | Kommunikationsdaten des MSB Gas | GeLi Gas 2.0 | MSB → NB · MSB → MSB · MSB → LF | — | — | ✅ | ✅ | ✅ | `mako-geli-gas` `geli-gas-partin` |
| 37011 | Kommunikationsdaten des MGV Gas | GeLi Gas 2.0 | MGV → NB | — | — | ✅ | ✅ | ✅ | `mako-geli-gas` `geli-gas-partin` |
| 37012 | Spartenübergreifende Kommunikationsdaten des NB Gas | GeLi Gas 2.0 | NB → MSB | — | — | ✅ | ✅ | ✅ | `mako-geli-gas` `geli-gas-partin` |
| 37013 | Spartenübergreifende Kommunikationsdaten des MSB Gas | GeLi Gas 2.0 | MSB → MSB | — | — | ✅ | ✅ | ✅ | `mako-geli-gas` `geli-gas-partin` |
| 37014 | Spartenübergreifende Kommunikationsdaten des MSB Strom | GeLi Gas 2.0 | MSB → MSB · MSB → NB | — | — | ✅ | ✅ | ✅ | `mako-geli-gas` `geli-gas-partin` |

## REQOTE AHB

| PID | Beschreibung | Prozess | Von → An | Reaktion | ⚡ | 🔥 | 3.3 | 4.0 | Crate / Workflow |
|-----|--------------|---------|----------|----------|---|---|-----|-----|------------------|
| 35001 | Anfrage Geräteübernahmeangebot | WiM Gas / WiM Strom Teil 1 | MSBN → MSBA | — | ✅ | ✅ | ✅ | ✅ | `mako-wim` `wim-preisanfrage` |
| 35002 | Anfrage Rechnungsabwicklung MSB über LF | WiM Strom Teil 1 | LF → MSB | — | ✅ | — | ✅ | ✅ | `mako-wim` `wim-preisanfrage` |
| 35003 | Anfrage von Werten (ESA) | WiM Strom Teil 2 | **ESA → MSB** | — | ✅ | — | ✅ | ✅ | `mako-wim` `wim-wertebestellung` |
| 35004 | Anfrage einer Konfiguration | GPKE Teil 3 | NB → MSB · LF → MSB | — | ✅ | — | ✅ | ✅ | `mako-wim` `wim-preisanfrage` |
| 35005 | Anfrage Angebot Änderung Technik | AWH Änd. Technik | NB → MSB · LF → MSB | — | ✅ | — | ✅ | ✅ | `mako-wim` `wim-preisanfrage` |

## QUOTES AHB

| PID | Beschreibung | Prozess | Von → An | Reaktion | ⚡ | 🔥 | 3.3 | 4.0 | Crate / Workflow |
|-----|--------------|---------|----------|----------|---|---|-----|-----|------------------|
| 15001 | Angebot Geräteübernahme | WiM Gas / WiM Strom Teil 1 | MSBA → MSBN | — | ✅ | ✅ | ✅ | ✅ | `mako-wim` `wim-preisanfrage` |
| 15002 | Angebot Abrechnung Messstellenbetrieb MSB | WiM Strom Teil 1 | MSB → LF | 35002 | ✅ | — | ✅ | ✅ | `mako-wim` `wim-preisanfrage` |
| 15003 | Angebot zur Anfrage von Werten | WiM Strom Teil 2 | MSB → ESA | — | ✅ | — | ✅ | ✅ | `mako-wim` `esa-wertebestellung` |
| 15004 | Angebot  einer Konfiguration | GPKE Teil 3 | MSB → NB · MSB → LF | — | ✅ | — | ✅ | ✅ | `mako-wim` `wim-preisanfrage` |
| 15005 | Angebot Änderung Technik | AWH Änd. Technik | MSB → NB · MSB → LF | — | ✅ | — | ✅ | ✅ | `mako-wim` `wim-preisanfrage` |

## PRICAT AHB

| PID | Beschreibung | Prozess | Von → An | Reaktion | ⚡ | 🔥 | 3.3 | 4.0 | Crate / Workflow |
|-----|--------------|---------|----------|----------|---|---|-----|-----|------------------|
| 27001 | Übermittlung Ausgleichsenergiepreis | MaBiS | BIKO → BKV | — | ✅ | — | ✅ | ✅ | `mako-wim` `wim-preisliste` |
| 27002 | Preisblätter MSB-Leistungen | GPKE Teil 3 / WiM Strom Teil 1 / AWH Änd. Technik | MSB → NB · MSB → LF | — | ✅ | — | ✅ | ✅ | `mako-wim` `wim-preisliste` |
| 27003 | Preisblätter NB-Leistungen | AWH Sperrprozesse Gas / GPKE Teil 2 | NB → LF | — | ✅ | ✅ | ✅ | ✅ | `mako-wim` `wim-preisliste` |

## INSRPT AHB

| PID | Beschreibung | Prozess | Von → An | Reaktion | ⚡ | 🔥 | 3.3 | 4.0 | Crate / Workflow |
|-----|--------------|---------|----------|----------|---|---|-----|-----|------------------|
| 23001 | Störungsmeldung | WiM Gas / WiM Strom Teil 2 | LF → MSB · NB → MSB · Melder → MSB | — | ✅ | ✅ | ✅ | ✅ | `mako-wim` `wim-insrpt` (beide Sparten) |
| 23003 | Ablehnung | WiM Gas / WiM Strom Teil 2 | MSB → LF · MSB → NB · MSB → Melder | — | ✅ | ✅ | ✅ | ✅ | `mako-wim` `wim-insrpt` (beide Sparten) |
| 23004 | Bestätigung | WiM Gas / WiM Strom Teil 2 | MSB → LF · MSB → NB · MSB → Melder | — | ✅ | ✅ | ✅ | ✅ | `mako-wim` `wim-insrpt` (beide Sparten) |
| 23005 | Informationsmeldung | WiM Strom Teil 2 · WiM Gas | MSB → MSB (Strom) · MSB → NB (Gas) | — | ✅ | ✅ | ✅ | ✅ | `mako-wim` `wim-insrpt` (beide Sparten) |
| 23008 | Ergebnisbericht | WiM Gas / WiM Strom Teil 2 | MSB → LF · MSB → NB · MSB → Melder | — | ✅ | ✅ | ✅ | ✅ | `mako-wim` `wim-insrpt` (beide Sparten) |
| 23009 | Informationsmeldung | WiM Strom Teil 2 · WiM Gas | MSB → MSB (Strom) · MSB → NB (Gas) | — | ✅ | ✅ | ✅ | ✅ | `mako-wim` `wim-insrpt` (beide Sparten) |
| 23011 | Informationsmeldung | WiM Strom Teil 2 | MSB → NB · MSB → LF · MSB → ÜNB | — | ✅ | — | ✅ | ✅ | `mako-wim` `wim-insrpt` |
| 23012 | Informationsmeldung | WiM Strom Teil 2 | MSB → NB · MSB → LF · MSB → ÜNB | — | ✅ | — | ✅ | ✅ | `mako-wim` `wim-insrpt` |

## UTILTS AHB

| PID | Beschreibung | Prozess | Von → An | Reaktion | ⚡ | 🔥 | 3.3 | 4.0 | Crate / Workflow |
|-----|--------------|---------|----------|----------|---|---|-----|-----|------------------|
| 25001 | Berechnungsformel | WiM Strom Teil 2 / AWH NBW | NB → MSB · NB → LF · NBA → NBN | — | ✅ | — | ✅ | ✅ | `mako-gpke` `gpke-utilts` |
| 25004 | Übermittlung Übersicht Zählzeitdefinitionen | GPKE Teil 3 | NB → LF · NB → MSB · LF → MSB | — | ✅ | — | ✅ | ✅ | `mako-gpke` `gpke-utilts` |
| 25005 | Übermittlung einer ausgerollten Zählzeitdefinition | GPKE Teil 3 | NB → LF · NB → MSB · LF → MSB | — | ✅ | — | ✅ | ✅ | `mako-gpke` `gpke-utilts` |
| 25006 | Übermittlung Übersicht Schaltzeitdefinitionen | GPKE Teil 3 | NB → LF · NB → MSB · LF → NB · LF → MSB | — | ✅ | — | ✅ | ✅ | `mako-gpke` `gpke-utilts` |
| 25007 | Übermittlung Übersicht Leistungskurvendefinitionen | GPKE Teil 3 | NB → LF · NB → MSB · LF → NB · LF → MSB | — | ✅ | — | ✅ | ✅ | `mako-gpke` `gpke-utilts` |
| 25008 | Übermittlung einer ausgerollten Schaltzeitdefinition | GPKE Teil 3 | NB → LF · NB → MSB · LF → NB · LF → MSB | — | ✅ | — | ✅ | ✅ | `mako-gpke` `gpke-utilts` |
| 25009 | Übermittlung einer ausgerollten Leistungskurvendefinition | GPKE Teil 3 | NB → LF · NB → MSB · LF → NB · LF → MSB | — | ✅ | — | ✅ | ✅ | `mako-gpke` `gpke-utilts` |
| 25010 | Antwort auf Berechnungsformel | WiM Strom Teil 2 | MSB → NB | 25001 | ✅ | — | ✅ | ✅ | `mako-gpke` `gpke-berechnungsformel` |

## COMDIS AHB

| PID | Beschreibung | Prozess | Von → An | Reaktion | ⚡ | 🔥 | 3.3 | 4.0 | Crate / Workflow |
|-----|--------------|---------|----------|----------|---|---|-----|-----|------------------|
| 29001 | Ablehnung REMADV | AWH Sperrprozesse Gas / GPKE Teil 2 / GPKE Teil 3 / WiM Strom Teil 1 / WiM Strom Teil 2 / AWH Änd. Technik / GeLi Gas 2.0 | NB → LF · MSB → NB · MSB → LF · MSB → ESA | — | ✅ | ✅ | ✅ | ✅ | `mako-gpke` `gpke-abrechnung` · `mako-wim` `wim-invoic` · `mako-geli-gas` `geli-gas-sperrprozesse-invoic`. mako sends one as MSB only (`E_0567`, `E_0274`, `E_0265`, `E_0271`); the NB's four lists `S_0109`, `G_0089`, `E_0504` and `E_1008` (COMDIS AHB 1.0h Kap. 9, S. 8) are catalogued in `mako-pruefung` and read on receipt. |
| 29002 | Ablehnung IFTSTA | GPKE Teil 2 | NB → LF | — | ✅ | — | ✅ | ✅ | No LF workflow matches this COMDIS to its IFTSTA. |

## SSQNOT AHB

| PID | Beschreibung | Prozess | Von → An | Reaktion | ⚡ | 🔥 | 3.3 | 4.0 | Crate / Workflow |
|-----|--------------|---------|----------|----------|---|---|-----|-----|------------------|
| 70095 | Mehr-/Mindermengenmeldung SLP | MMM Gas (GaBi Gas) | NB → MGV | — | — | ✅ | ✅ | ✅ | `mako-gabi-gas` `gabi-gas-mehr-mindermengen` |
| 70096 | Mehr-/Mindermengenmeldung RLM (Zeiträume before 1.10.2015 only, SSQNOT 5.7 Hinweis [500]) | MMM Gas (GaBi Gas) | NB → MGV | — | — | ✅ | ✅ | ✅ | `mako-gabi-gas` `gabi-gas-mehr-mindermengen` |

SSQNOT is a DVGW Nachrichtenbeschreibung (5.7, an `ORDRSP` subset), parsed by
`dvgw-edi`; the Anwendungsübersicht lists its two Prüfidentifikatoren beside the
BDEW ones.

---

## Redispatch 2.0 — XML document types (not EDIFACT PIDs)

Redispatch 2.0 uses CIM/IEC 62325-based **XML** documents, not EDIFACT. These
document types have no Prüfidentifikator and are therefore not listed in the
BDEW PID overview. They are handled by the `redispatch-xml` crate.

| Document type | XSD version | Crate |
|---|---|---|
| `ActivationDocument` | 1.1f (AWT 1.1g from 01.04.2027) | `redispatch-xml` |
| `PlannedResourceScheduleDocument` | 1.0f | `redispatch-xml` |
| `AcknowledgementDocument` | 1.0g | `redispatch-xml` |
| `Stammdaten` | 1.4b | `redispatch-xml` |
| `StatusRequest_MarketDocument` | 1.1 | `redispatch-xml` |
| `Unavailability_MarketDocument` | 1.1b | `redispatch-xml` |
| `Kaskade` | 1.0 | `redispatch-xml` |
| `NetworkConstraintDocument` | 1.1b | `redispatch-xml` |
| `Kostenblatt` | 1.0d | `redispatch-xml` |

IFTSTA status messages that accompany Redispatch 2.0 workflows are EDIFACT and
use PIDs 21037 and 21038 (see the IFTSTA AHB section above).

The [Redispatch XML reference](@/docs/reference/redispatch.md#xml-document-types) lists the schemas and shows how to parse and validate a document.
