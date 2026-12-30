# Changelog

Versioned changes follow [Keep a Changelog](https://keepachangelog.com/en/1.1.0/).

## [0.62.0] — 2026-12-31

### Breaking

- netzbilanzd files a quarter-hour without a wahrer Wert or an Ersatzwert as zero, as BK6-24-174 Anlage 3 Kap. 3.8.1 (S. 18) orders, instead of refusing the month. The run counts them in `nullwert_count` and names the Marktlokationen in `malos_mit_nullwerten`.
- `mako-mabis`: `SummenzeitreiheBuilder::add_malo` answers how many quarter-hours it filled with zero, and `MaloSeriesError::Missing` is gone.
- `mako-markt`: `BilanzierungszuordnungRecord` carries the Netzbetreiber, the Lastprofil and the agreed quantities.
- `energy-billing`: `MeterInput` and `GasMeterInput` have the field `abgegrenzt`.

### Added

- **A bill over 1 January without a reading.** edmd divides a reading interval at the edge of a billing period by days and season, as § 12 Abs. 2 StromGVV and GasGVV order, from daily weights stored through `PUT /api/v1/tagesgewichte/{sparte}`. The parts sum to the reading, the Zählerstand between them is computed with the same share, and the invoice states the method. Without a weight for every day the period is still refused.
- **Profile Marktlokationen in the MaBiS filing.** A Marktlokation balanced as SLS, TLS, SES or TES is filed at its agreed quantity times the normiertes Profil (Kap. 6.1.1), which the Netzbetreiber stores through `PUT /api/v1/mabis/profile/{bezeichnung}`.
- A month whose Erstaufschlag closed without a filing is reported by the gauge `netzbilanzd_mabis_months_overdue` and in the MCP tool `get_submission_status`.

### Fixed

- A tenant that is Netzbetreiber and Lieferant can file its month: Marktlokationen in another grid are left out and counted in `fremdnetz_malo_count`.

### Changed

- edmd runs on meterstore 0.28.

## [0.61.0] — 2026-12-30

### Breaking

- netzbilanzd files the Netzbetreiber's BK-SZR (Kategorie A), one per Bilanzierungsgebiet, Bilanzkreis and Zeitreihentyp, to the BIKO instead of one BG-SZR per Bilanzierungsgebiet (BK6-24-174 Anlage 3 Tabelle 1, S. 8 f.). A run refuses by name when a Bilanzkreis, a Zeitreihentyp, an active MaBiS-Zählpunkt or a quarter-hour is missing. Run, Korrekturbedarf and MCP answers, `de.mako.mabis.korrekturbedarf.opened` and `de.mako.mabis.submission.failed` have new shapes, and the MaBiS tables new keys.
- `[mabis] bilanzierungsgebiet_id` and `submission_target` are gone; `erstaufschlag_werktag` is 1–12 and defaults to 12. Only `NB` may trigger a run.
- marktd's MaBiS-Zählpunkt is keyed on Bilanzierungsgebiet, Bilanzkreis and Zeitreihentyp with its activation date; `GET /api/v1/bilanzierungsgebiete/{eic}/mabis-zp` is gone. `mako-mabis`' `SummenzeitreiheBuilder` and `mako-markt`'s `MabisZpRecord` changed with it.
- vertragd's Tarifwechsel answers no longer repeat `wirksamkeit` as `wirksam_ab`.
- A Fernwärme product with `waerme_co2_emission_g_per_kwh` must state `waerme_ets_anteil_pct`, the share of its heat from EU ETS 1 plants (`0` for none). The invoice prices that share by the year it is issued and the rest at the § 4 price of the delivery year (§ 3 Abs. 4 Nr. 4 b CO2KostAufG); without the share it is refused (`RATE_REFUSED`).

**Commands and APIs**

- `gpke.sperrung.bestaetigen` and `gpke.sperrung.fehlgeschlagen` are one command, `gpke.sperrung.ausfuehrung.melden`, with the outcome under `ergebnis`.
- makod's Sperrung process takes a field report only after the order is confirmed.
- processd's `POST /api/v1/sperr-orders` requires `sparte` (`STROM` or `GAS`). The Lieferant's order is no field work until it is answered: `/execute` and `/fail` answer `409 order_not_answered` before that, and `?due=true` leaves it out.
- `GET /api/v1/sperr-orders` answers `{orders, saturated}` in place of a bare list.
- `PUT /api/v1/sperr-orders/{id}/cancel` withdraws an operator's own order only. The Lieferant's answers `409 order_from_market`; it ends with the answer to its Stornierung.
- processd's sperr orders gain the status `rejected`.
- `de.mako.sperr.auftrag.eingegangen` and `.auftrag.faellig` carry `sparte` and the fixed hour `ausfuehrung_um`. `.ausgefuehrt` and `.fehlgeschlagen` always carry `iftsta_code`, and `.fehlgeschlagen` may say `Z32`.
- makod's own refusal of a command reaches a service as `422 makod_refused`, not as a sync failure.

- The approval queue (`GET /api/v1/queue`, MCP `list_pending_approvals`) answers `{freigaben, gesamt, weiter}`, pending entries by default, paged by `nach`. `grund` is `{code, params, finding}`.
- The Klärfälle list answers `{klaerfaelle, gesamt, gruppen, weiter}`, with filters by partner and cause.
- einsd's three plant worklists return short rows with `gesamt` and `weiter`; marktd's `GET /api/v1/malos` and edmd's `GET /api/v1/billing-periods` are paged.
- marktd refuses a NeLo-ID whose check digit is wrong with `422 invalid_nelo_id`, on a Netzlokation and on an edge of the location graph.
- edmd refuses a billing period whose edge divides a meter interval (`422 interval_crosses_period`); billingd answers `METER_INTERVAL_CROSSES_PERIOD`.
- edmd's `POST /api/v1/query/sql` returns at most 10 000 rows, stops after 30 s (`422 sql_timeout`) and no longer counts the total.
- portald's dashboard is a typed object, and `unavailable` names the fields it could not read. `POST /tarifwechsel` takes the `angebot_id` of an offer in place of a product.
- einsd records no Regionalnachweis for generation after 31.12.2026, and § 53b EEG reduces nothing from 2027.

**Access and configuration**

- A token without a market role is refused with `market_role_required`, and every service key and named MCP key states its `roles`.
- makod's `[webdienste] addr` requires `signer_ca_pem_file`: a request counts as a Marktpartner's only when its certificate was issued under the SM-PKI.
- makod refuses to start with `permit_all` beside granting policies.
- `[oidc] mode = "demo"` works only with `MAKO_DEMO=1`.
- `/metrics` of invoicd, processd, edmd and accountingd is served on the operations listener only.
- Webhook deliveries ignore the proxy of the environment; set `[subscriptions] proxy`.

**Removed**

- makod: `POST /admin/migrations`, `makod migrate`, their Cedar actions and `projection_checkpoint_interval`.
- marktd: the PRICAT dispatch routes (the version history stays), `/api/v1/correlations` and `get_correlation`.
- 13 event types that nothing emits.
- `cargo xtask lead-time` and `dep-age`, and the evidence-pack sections `release_lead_time`, `outbound_sweep` and `mutation_score`.

**Meter data**

- edmd holds a value in the unit its OBIS-Kennzahl counts: reactive energy in kvarh and a gas volume in m³, where both were kWh. The Zeitreihe and Energiemenge exports state that unit.
- A gas volume delivered by MSCONS no longer enters a kWh figure.
- Gas that edmd converts from m³ is stored under `7-20:99.33.17`, or `7-20:99.36.17` for Einspeisung, not under the volume code it was sent with.
- edmd refuses a reading whose OBIS-Kennzahl belongs to another commodity or counts in another unit, such as kWh under a gas volume code, and an interval whose length is not its series' grid.
- edmd's `GET /api/v1/archive/status` lists a table it cannot read under `unreadable` instead of failing.
- edmd's conversion log states `CONFLICTING_READINGS` in place of `ZERO_LENGTH_SPAN`: two readings at one instant that disagree are both left out.

**Crates**

- `mako-engine`: the NB side of the Sperrprozess is one workflow, `sperrung_nb::SperrungNbWorkflow<S>`, for Strom and Gas. The separate workflow types in `mako-gpke` and `mako-geli-gas` are gone. `IftstaPayload::ausbauzeitpunkt` is `fertigstellung`.
- `mako-markt`: `MdmError` gains `MakodRefused`.
- `mako-markt`: `CorrelationEntry`, `CorrelationFilter`, `ProcessStatus`, `PriCatDispatchState` and `PriCatDispatchEntry` are gone; `MaloFilter` pages by key.
- `mako-engine`: the `migration` and `projection` modules and `EventStore::list_streams_page` are gone. `OutboxStore::pending_where` is required, `run_outbox_worker` takes no `max_attempts`, `DeadlineStore` gains `postpone`, and `list_dead_letters` returns a bounded page, newest first.
- `mako-engine`: `ReceiveSperrung.document_date` is an instant and `ReceiveStornierung` carries `received_at`.
- `mako-gpke`, `mako-wim`, `mako-invoic`, `mako-mabis` and `mako-geli-gas` lose their `*Projection` types.
- `mako-pruefung`: `stornierungsantwort_pruefen` takes whether the Stornierung came before the fixed Sperrtermin; `RechnungspruefungTrees::codes_verfuegbar` is gone.
- `edi-energy`: the IFTSTA and ORDRSP builders split a free text into the MIG's five components and refuse one beyond 2560 characters.
- `eeg-billing`: `sect39i_hoechstanteil`, `sect39i_mehrdeutig` and `sect39i_eingehalten` take the calendar year; `GutschriftHeader` gains `mastr_nummer`.
- `eeg-billing`: the opt-in into §§ 51 and 51a follows § 102 EEG 2027. `sect102_optin` reads the recorded approvals; `SettleInput::sect102_optin` and `NegativpreisRegime::fuer_anlage` replace `sect51_optin_wirksam_ab`, `fuer_periode` and the `SECT100_ABS47` items.
- `grid-billing`: `PflichtEinstufung::band` takes the end of the period; `EntgeltRegime::AgNes` replaces `AgNeS`.
- `energy-billing`: `stromsteuer_ct_per_kwh_override` is gone, use `stromsteuer_tarif`; `Steuerentlastung::hinweis` takes the year and returns an `Option`.
- `mako-wim`: `technik_aenderung::AuftragKopf` gains `produkte`.

### Added

- marktd lists the Bilanzierungen (`GET /api/v1/bilanzierungen`) and the MaBiS-Zählpunkte active on a day (`GET /api/v1/mabis-zp?stichtag=`).
- A Netzbetreiber answers a Sperr- or Entsperrauftrag, in Strom and Gas: ORDRSP 19116 or 19117 from the published Entscheidungsbaum, with the reason or the individual costs its code asks for (`gpke.sperrung.beantworten`, `geli.sperrung.beantworten`; ORDRSP AHB 1.1b Kap. 4.3.1).
- It answers the Stornierung of either with ORDRSP 19128 or 19129 (`{gpke,geli}.sperrung.stornierung.beantworten`). The order is held back from the field until then.
- It reports the outcome with IFTSTA 21039 to the Lieferant, and after a successful visit to the MSB as well (`{gpke,geli}.sperrung.ausfuehrung.melden`; GPKE Teil 2 Kap. 3.5.1.2 Nr. 5–6, AWH Sperrprozesse Gas V1.0 Kap. 3.2.2 Nr. 5–6).
- processd's queue answers through `PUT /api/v1/sperr-orders/{id}/answer` and `/cancellation-answer` (Cedar `answer-sperr-order`), proposes `A06` or `A07` for an order that came too late, and counts `antwort_offen`, `antwort_ueberfaellig` and `stornierung_offen`.
- `de.mako.sperr.auftrag.beantwortet` and `de.mako.sperr.stornierung.eingegangen`.
- `mako-pruefung` catalogues `E_0470`, `E_0497`, `E_0468`, `E_1000`, `E_1004` and `E_1006` (EBD 4.3).
- processd's sperr orders name their next step and its Frist (`schritt`, `schritt_faellig_at`, `?schritt=`), and a single order lists the answers and outcomes open to it with their wording.
- The Desk shows the Netzbetreiber its Sperraufträge: it answers an order or a Stornierung by the wording of the published code and reports a visit. Orders waiting on an answer stand in **Heute**.
- A visit report takes `bisherige_versuche`; processd refuses one the order already counts with `409 visit_already_reported`.
- `mako-pruefung` catalogues the outcome trees `E_0472`, `E_0499`, `E_0501`, `E_1002`, `E_1003` and `E_1005`; makotest names their clusters `ERFOLGREICH` and `GESCHEITERT`.
- **Feldaufträge.** Work on site has one contract for any workforce tool: `/api/v1/feldauftraege` on processd opens, plans, reports and withdraws an order, `/arten` publishes the JSON Schema of each kind's result, and six signed `de.mako.feld.*` events carry the order as it stands (Cedar `read-`, `create-` and `report-feldauftrag`, for `NB` and `MSB`).
- A confirmed Auftrag Änderung der Technik (ORDERS 17011) is a Feldauftrag, and its result reaches makod in the same transaction: a failed visit goes to the ordering NB or LF as IFTSTA 21027 or 21025.
- Every Feldauftrag names its next step and until when (`schritt`, `schritt_faellig_at`; filters `?schritt=`, `?zu_tun=`, `?rolle=`), and the MCP tool `list_feldauftraege` reads them.
- The Desk shows the Netzbetreiber and the Messstellenbetreiber their Feldaufträge: plan the visit, report the result by kind of work, withdraw an order. What waits for a person stands in **Heute**.
- makod announces a received 17011, its answer and its outcome as `de.mako.engine.process.initiated`, `.answered` and `.completed`.
- `sperrd-agent` reports an overdue answer to a Sperrauftrag as a breach.
- **Netzanschlussbegehren.** marktd keeps each request for a grid connection with every answer owed on it and its date (§ 17d EnWG from 01.01.2027, §§ 8 and 8b EEG): `/api/v1/netzanschluss/begehren`, two MCP reads, and the events `netzanschluss.begehren.updated` and `.frist.faellig`, the latter `[netzanschluss] vorwarnung_tage` ahead.
- `GET /api/v1/nelos/missing` lists the Strom Marktlokationen of a Netzbetreiber with no Netzlokation assigned. From 01.10.2027 none may be missing (BK6-24-210-1, Tz. 9 c, S. 4).
- einsd records a Nulleinspeisung (`nulleinspeisung_erklaert_am`, `nulleinspeisung_beendet_am`). From 01.01.2027 it ends the payments of § 52 Abs. 1 Nr. 1 and 9 EEG (§ 100 Abs. 10 EEG 2027).
- einsd pays the 0,6 ct/kWh of § 102 EEG 2027 once an approval that covers the month is recorded under `[[beihilfevorbehalt.genehmigungen]]`.
- `mako-pruefung` catalogues all 124 codes of `E_0406`, so a Netzbetreiber reads why its Netznutzungsrechnung was refused. `cargo xtask check-oracle` compares every catalogued tree with the published steps.
- The Desk lists Klärfälle with their most frequent causes, searches and pages the Freigaben, and names the next step under a Korrekturbedarf.
- Every OpenAPI document states how to authenticate and carries its fingerprint as `ETag`; `If-None-Match` answers `304`.
- billingd's `GET /api/v1/billing` filters by `vertrags_nr` and by `issued`.
- `makod_deadline_dispatch_failed_total`.
- Guards: `check-cedar-roles`, `check-openapi-quality`, and `just doctor --gate` as the first step of `just ci`.

### Changed

- `cargo xtask check-request-bodies` admits a body read as `serde_json::Value` only from `VALUE_BODY_USES`, with the check that refuses an unknown field in the type's place; an entry whose body is gone fails.
- makod delivers to 16 partners at once, in order for each. One unreachable partner no longer holds up the others.
- billingd bills several Marktlokationen at once in a sweep: half its connection pool, at most 16.
- Periods in 2027: the Pflichteinbau starts above 2 kW, maize is capped at 60 % (§ 100 Abs. 11 EEG 2027), the Offshore-Netzumlage cites § 17i EnWG, and Strom invoices carry the notice of § 118 Abs. 5b EnWG until 2029.
- productd's agent runs on product updates only.
- `metering` 0.42, `meterstore` 0.27, `asx` 0.25, `edifact` 0.25, `en16931` and `en16931-formats` 0.16, `abgaben` 0.5 and `krafka` 0.44.
- The regulatory pages state three rulings of November and December 2026: the MaBiS-Hub (BK6-24-210-1, in production from 01.10.2031) with every earlier date, the AgNes Festlegung (GBK-25-01-1#3, Netzentgelte from 01.01.2029), and the AS4 exemption for API-Webdienste from 01.04.2027.
- `reference/processes.md` states which Sperrprozess messages mako does not send: the Anfrage Sperrung 17116, its forwarded Stornierung 39001 and the ÜNB's copy of 21039.

### Fixed

**Money**

- A meter interval that crosses the edge of a billing period is no longer billed in both periods or in neither.

**Data protection and security**

- processd holds the caller's Marktrolle against the entry before `POST /api/v1/queue/{id}/approve` and `/reject`: an `LF` or `MSB` caller no longer decides the Netzbetreiber's answer. An `NB` caller may dispatch a Gas Klärfall, which is answered as `GNB`.
- The customer portal shows a customer who moved in no readings, invoices, documents or balance of the previous customer.
- The portal shows no invoice that the risk check still withholds.
- An API-Webdienste request signed with a self-made certificate, or with another Marktpartner's, is refused.
- A failed webhook delivery no longer reports internal addresses, and service keys of portald no longer appear in debug output.
- One caller can no longer use up the request limit of the Rechnung-nachrechnen page for everyone.
- A revoked partner certificate stops an AS4 message before it is signed, and a CRL that writes the issuer's name in another encoding still counts.

**Delivery and deadlines**

- A Summenzeitreihe names its own Bilanzierungsmonat in `DTM+492`, not the month before.
- netzbilanzd's MaBiS scheduler catches up until the Erstaufschlag closes, tries a failing month three times an hour apart, and no longer leaves a month unfiled because a run died or the instance was down at `run_hour_utc`. Two runs of one month cannot overlap (`409 run_under_way`).
- A KBKA Datenstatus for a series of the BKA is refused with `datenstatus_of_the_other_lauf` instead of a 500.
- Concurrent work in makod no longer loses an APERAK to a store conflict.
- A deadline whose dispatch fails stays registered and is tried again.
- A command repeated with its `Idempotency-Key` after a crash finds the process it started.
- A message makod addressed to itself and could not route is dead-lettered. So is an ERP message without a mapping.
- makod's MaLo backfill no longer stops at a page without a readable record.

**Sperrprozess**

- Typographic quotes, dashes and `€` in a free text no longer keep an IFTSTA or ORDRSP from being sent.
- processd refuses an execution dated before its order (`executed_at_before_order`), a reason the IFTSTA cannot carry (`reason_too_long`), and the confirmation of a Stornierung while a report is under way (`report_under_way`).
- A withdrawal confirmed before the outcome reached makod ends the order and brings the execution to a person.
- With a fixed Sperrtermin, `A03` and `A04` follow the day the Stornierung arrived (EBD 4.3 `E_0468`, `E_1006`).
- The deadline of an answered Stornierung no longer ends the next one.
- A visit after the confirmed period of a 17011 is reported with its real day; one before it answers `besuch_vor_fenster`.

**Other**

- marktd's list of Netzlokationen takes any page number and at most 500 rows a page.
- In the Desk, one plant list that fails no longer hides the other two.
- A Gas Sperrauftrag reaches processd's queue, and its outcome reaches the Lieferant.
- makod's refusal of a command names its reason in the service's answer.
- A visit report sent again after a lost reply is not counted as the second Sperrversuch when it states `bisherige_versuche`.
- makod's OpenAPI document describes the answers of `DELETE /admin/malo/{malo_id}` and `DELETE /admin/partners/{mp_id}` separately, as `MaloDeleteResponse` and `PartnerDeleteResponse`. `check-openapi-routes` refuses two components of one service that share a name.
- makod's per-sender AS4 rate limit applies to a message whose compressed attachment starts within the first 16 KiB.
- makod does not stop reading at a MaBiS date with a character outside ASCII.

## [0.60.0] — 2026-12-25

### Breaking

**Commands and APIs**

- makod refuses a command `payload` key the command does not read, as `422 invalid_payload`. Each `CommandDescriptor` states its keys.
- makod's `409 ambiguous_process` names the open processes in `candidates` in place of `count`.
- `gpke.kuendigung.bestaetigen` requires `vorjahresverbrauch_kwh` on a verbrauchende Marktlokation and refuses it elsewhere (UTILMD AHB Strom 2.2 Kap. 8.1, S. 63, `[480]`). `geli.kuendigung.bestaetigen` always requires it (UTILMD AHB Gas 1.2 Kap. 5.3, S. 33–34).
- `gpke.kuendigung.ablehnen` and `geli.kuendigung.ablehnen` require the contract facts of their Antwortcode (`bestaetigtes_ende`, `abweichender_termin`, `kuendigungsfrist`) and refuse a `termin`.
- `geli.lieferbeginn.ablehnen` requires the facts beside `Z35`, `A04` and `ZC5`, and refuses them beside any other code.
- `gpke.eog.ablehnen` takes its code in `antwort_code`, not in `reason`.
- `gpke.stornierung.bestaetigen` and `.ablehnen` require `marktrolle` (`NB` or `LF`).
- `wim.geraetewechsel.beauftragen` requires `pid` and the facts the order's column makes Muss, with `beauftragung: true` on an Anmeldung unless its Transaktionsgrund is `ZJ4`. `.bestaetigen` requires `stammdaten` on a Kündigung, an Anmeldung and a Verpflichtungsanfrage; `.ablehnen` requires `kuendigungsfrist` with a `Z12` on a Kündigung. The MCP prompt `wim-geraetewechsel` takes `pid`.
- makod refuses an ORDERS that names no `sender` where the deployment holds several of its PID's sending roles under different MP-IDs, and one published in both Sparten without a `sparte`.
- makod's renderer refuses a `transaktionsgrund_ergaenzung` on a Strom column that lists none.
- makod raises `de.mako.engine.process.initiated` for every received MSB-Wechsel order, not only the Verpflichtungsanfrage. The `process.completed` of a Stammdatenänderung carries `sender`.
- A stored end of supply is the last supplied day. `zuordnungsende`, marktd's `lieferende` and `gap_from` are one day earlier for the same message.
- vertragd's Stornierung, contract creation and Kündigung-beim-Vorversorger routes admit `LF` and `ADMIN` only.
- vertragd's contract Stornierung stores the status its components derive, so a contract with a refused component ends `ABGELEHNT`. Any other contract status answers `409` with `vertrag_nicht_stornierbar` or `vertrag_ohne_offene_komponente`.
- vertragd's `kuendigung_status` gains `STORNIERT`, and `order@1` reports a fully cancelled order as `cancelled` / `withdrawn`.
- einsd refuses a tendered `WIND_ONSHORE` plant without `zuschlag_datum` and `gebotstermin`, or with a Gebotstermin after the Zuschlag (§ 100 Abs. 8 EEG 2027, BGBl. 2026 I Nr. 426, S. 45). The schema holds the same rule.

**Crates**

- `mako-engine`: the LF side of the Sperrprozess is one workflow, `sperrung_lf::SperrungLfWorkflow<S>`, for Strom and Gas. The `GasSperrungLf*` types are gone and `ExecutionStatus::from_sts` takes the Sparte first. `UtilmdPayload` gains the fields for Kündigung, Beauftragung and Lieferbeginn in Bearbeitung.
- `mako-gpke`: `LfAnmeldungEvent::Initiated` and `LfAnmeldungData` carry the Anfrage's `vorgangsnummer`, and the Anmeldung gains the state `Storniert` with its commands and events. `LfAntwort` gains `vorjahresverbrauch_kwh` and `kuendigungsangaben`; `EogCommand::SendAntwort` gains `bemerkung`.
- `mako-geli-gas`: `GasSupplierChangeCommand::SendAntwort` gains `termin`, `kuendigungsangaben` and `ablehnung`. The gMSB's Sperrung event, state and command gain the lapse of the answer window.
- `mako-wim`: the `DeviceChangeCommand` variants carry the order's `angaben`, `beauftragung`, `messlokation`, `vertragsbindung` and `stammdaten`. `ConfirmGmsbAssignment` is gone.
- `mako-pruefung`: `AnmeldungMsb::versicherung_liegt_vor` is `Option<bool>`; `None` escalates.
- `mako-invoic`: `ReceiveRemadv` and `ReceiveComdis` take the `AJT` codes of the message as `mako_engine::envelope::Antwortcode`.
- `mako-markt`: the feature `paket-input` is `utilmd-input` and gates every UTILMD decoder.

### Added

- A gas supplier orders a disconnection (`geli.sperrung.beauftragen`), a reconnection (`geli.entsperrung.beauftragen`) and cancels either (`geli.sperrung.stornieren`). The GNB's IFTSTA 21039 reaches the order, and `GET /api/v1/processes/{id}/supplier-execution` answers for both Sparten (BDEW-AWH Sperrprozesse Gas V1.0 Kap. 3.2–3.4).
- `gpke.stornierung.initiieren`: a Strom Lieferant withdraws its own unanswered Anmeldung, Abmeldung or Kündigung with UTILMD 55022 (GPKE Teil 4 Kap. 5). A 55023 frees the Marktlokation; a 55024 leaves the Anfrage waiting. The Altlieferant answers the Stornierung of a Kündigung it received.
- vertragd announces `de.mako.vertrag.lieferbeginn.storniert`, with `anlass`, for each component storniert before supply began, and `de.mako.vertrag.kuendigung-vorversorger.storniert` for a confirmed Stornierung of the Kündigung beim Vorversorger.
- `de.mako.vertrag.stornierung.marktprozess` names each market process that was still with its receiver when its contract ended, and what became of it. `/stornieren` lists them under `marktprozesse_offen`. vertragd records who storniert a contract and when.
- A received Änderung der Lokationsbündelstruktur (UTILMD 55173 / 55175) changes the bündel marktd holds, one Verwendungszeitraum after the other. A message that breaks the AHB is answered with an APERAK `Z29`.
- makod refuses to render a PID the sending party's role may not send. `edi_energy::kommunikation` reads the roles from the Anwendungsübersicht der Prüfidentifikatoren 4.0.
- `geli.geschaeftsdatenanfrage.beantworten` builds the 44035 to a Lieferant from the record marktd holds on `stichtag` (UTILMD AHB Gas 1.2 Kap. 5.13).
- The 44017 carries the Vorjahresverbrauch, the Kunde des LF and the Marktlokationsanschrift. processd queues every 55017 and 44017 that owes the Vorjahresverbrauch, and the operator states it over HTTP, MCP or in the Desk.
- An Ablehnung Kündigung states its contract facts end to end: processd takes them from vertragd and asks an operator for a missing one.
- An operator answers an MSB-Wechsel order with `Z01`, `Z12` or `Z14` from processd's queue. `GET /api/v1/messstellenvertraege/{melo_id}/{msb_mp_id}` states the effective notice period, `wirksame_kuendigungsfrist_monate`.
- makod sends an MSB-Wechsel Kündigung „zum nächstmöglichen Termin" and an Ende MSB as an Aufhebung einer zukünftigen Zuordnung.
- `gpke.eog.ablehnen` sends the note beside `A99`, and an `A50` / `A57` Ablehnung carries the LFA's own code in `SG4 STS+Z35`.
- The Gas LFA states its own Vertragsende with `termin` on `geli.beendigung-zuordnung.bestaetigen` and `geli.kuendigung.bestaetigen`.
- Every answer door takes one answer body, checks a stated tree and Zustimmung against the code, and accepts `process_id`. The Gas LF doors refuse a Bestätigung carrying an Ablehnungscode, and the reverse.
- A received Nicht-Zahlungsavis and COMDIS 29001 say why: the process keeps every `AJT` code and the Verlauf states the first. `mako-pruefung` catalogues the four NB → LF lists of COMDIS AHB 1.0h Kap. 9 (`E_0452`, `E_3035`, `E_0504`, `E_1008`).
- `eeg_billing::foerderendedatum_wind_ausschreibung`: support of tendered onshore wind starts at the latest 36 months after the award (§ 36i EEG 2027), or 30 months under § 36i EEG 2023.
- `mako_gpke::eog::Ausfallgrund` and `mako_fristen::vorlauf::eog_ankuendigung_spaetestens` for the NB's Ankündigung 55013.
- makod's outbound conformance sweep accounts for every published Prüfidentifikator: each is rendered and held to its profile, or named as still without a case.

### Changed

- `abgaben` 0.4 and `eeg` 0.7: the 2027 Stromsteuer and the EEG 2027 are cited from the Bundesgesetzblatt, and `grid-billing` reads every Stromsteuer year from 2003 on from `abgaben`.
- `gwa-events` and `smgw-wan` 0.11, `en16931` and `en16931-formats` 0.15, `agentplane` 0.66, `sepa` 0.12. `GET /api/v1/smgw/{malo_id}` shows a gateway's TR-03109-1 certificate, and an invoice's EN 16931 model holds its accounts under `credit_transfers`.
- vertragd's contract Stornierung ends only a component still waiting on its Anmeldung.
- `pid-overview.json` is imported from the Lesefassung Stand 19.11.2026.

### Security

- marktd applies a received Stammdatenänderung only from its Verantwortlicher: `data.sender` must hold the PID's sending role for the object on every day the change takes effect. Anyone else gets `403`. Before, any partner AS4 admitted could rewrite any object's master data.

### Fixed

**Supplier switch**

- A supply ended a day early at the Netzbetreiber and a day late in the books: a contract's last day was sent as the `DTM+93`, which names the day after it. Both directions convert now, processd's Kündigung answers included.
- An Ersatzversorgung contract ends on the last day of its three months (§ 38 Abs. 4 Satz 1 EnWG), not a day later.
- Every 55017 was AHB-invalid: it named no Transaktionsgrund and carried a Marktlokation its column does not list. A 55018 and 44018 lacked the dates their columns make Muss, and a 44018 under `A03` / `A04` names no Marktlokation.
- An answer to a Kündigung „zum nächstmöglichen Termin" states its date in `DTM+471`, and makod reads a received one from there.
- A Gas Ablehnung Anmeldung 44003 leaves with what its code makes Muss (UTILMD AHB Gas 1.2 Kap. 5.6). The pre-send gate stopped it, and the LFN never learned of the refusal.
- processd's `A50` Ablehnung reaches the LFN and its `gpke.eog.ablehnen` the NB; makod refused both.
- The 55008 and 55009 carry no Transaktionsgrundergänzung (UTILMD AHB Strom 2.2 Kap. 8.10).

**Contracts**

- vertragd applies a confirmed Stornierung of an Anmeldung (55023 / 44023), which it answered with `422` until the delivery was given up.
- A contract Stornierung or Widerruf no longer lets a queued Kündigung or a held Anmeldung leave afterwards.
- vertragd records and announces a market answer that arrives after its contract or its Antwortfrist ended. It dropped them, so a Marktlokation could be zugeordnet with no contract and nobody told.
- A storage failure inside the contract Stornierung is a `500` with an `error_id`, not a `409` with the error's text.

**MSB-Wechsel**

- A received Kündigung, Anmeldung or Ende MSB, Strom and Gas, reaches processd and the operator's queue. makod announced nothing, so its answer window lapsed unseen.
- A received Gas order that names only the Gerätenummer or an address opens a process instead of a dead letter; the operator states the Messlokation with the answer.
- Every WiM MSB-Wechsel message makod sends passes its profile, under every published Transaktionsgrund and answer code.
- processd reads `Z33` as the Außerbetriebnahme and `ZG9` / `ZH1` / `ZH2` as an Aufhebung, offers no `Z01` on a Verpflichtungsanfrage, and holds a Bestätigung for its `stammdaten`. `ZZB` is no Transaktionsgrund of an Ende MSB.
- makod's MCP prompt for the WiM Gas Anmeldung lists the codes `E_2002` publishes.

**Sperrung**

- The gMSB's answer to an Anfrage Sperrung is due within 3 Werktage, and its silence counts as consent (BDEW-AWH Sperrprozesse Gas V1.0 Kap. 3.2.2 Nr. 4, S. 11). It had no window.
- An unanswered Sperr- or Entsperrauftrag announces its missed Frist to the supplier, in both Sparten.

**Other**

- An ORDERS without a `sender` goes out under the role the Anwendungsübersicht names: 17121 under the NB, 17135 under the MSB, 17007 and 17008 under the ESA.
- `edi-energy` evaluates the UTILMD, UTILTS and INSRPT conditions on DE 2379 against the date at hand, not every date.
- einsd pays a tendered wind turbine commissioned after the § 36i limit from that limit, not from its commissioning.
- processd and netzbilanzd send only the keys makod reads.
- makod's dead letter for a held COMDIS 29001 names `invoice`, as the ingest outcome does.
- `just dev` and `just demo` complete their seed: `mako-seed` posts its stand-in events under marktd's `source`.
- The recovery drill's held-receiver check waits for a contact still settling before it counts.
- `check-known-wrong` refuses a `§` on any BDEW Anwendungshilfe, and `validate-ebd-codes` counts only the codes a Codeliste publishes.

## [0.59.0] — 2026-12-22

### Breaking

- `mako-engine` `UtilmdPayload`, `mako-markt` `GpkeLieferbeginnAnmelden` and `mako-gpke` `LfAnmeldungCommand::InitiateAnmeldung` gain `produktpaket`, the LF's Umsetzungsgradvorgabe and optional products (`mako_engine::payload::ProduktpaketVorgabe`).
- `redispatch-xml`: `SrObjekt` and `EnthaltenesTr` gain `codierung` and `code`, the SR-ID and TR-ID the Stammdaten XSD 1.4b requires, and validation refuses an ID off its `C…`/`D…` pattern. `PrsDocType`'s `Z08`–`Z12` variants are renamed after the FB 1.0f (S. 4) — `Sensitivitaeten`, `Abrufinformation`, `Probeplanungsdaten`, `Prognosezeitreihen` — and `StatusRequestDocType::CatalogueRequest` is `Erreichbarkeitsinformation` (StatusRequest FB 1.1 S. 3). `Document::type_code` returns the StatusRequest's `A60`/`Z15`.
- `mako-redispatch`: `eiv::AbrufEingang` carries `fall` (`AbrufFall`), `eiv::Sendung` carries `ressourcen`, and `eiv::AbrufState` gains `AnBtrWeiterzuleiten`.

- `eeg-billing` holds a claim under § 104 EEG 2027 instead of refusing it: `Fassung::fuer_periode` takes an `Anspruch` and returns a `Beihilfevorbehalt` (`Frei`, `Genehmigt`, `Offen`). `Beihilferegelung` and `genehmigungen_pruefen` are removed, and einsd drops its beihilfe policy and the `policy_json` column. Einsd settles a held claim and releases it when the Genehmigung is recorded.
- `eeg-billing` pays an ausgeförderte Anlage under § 23b EEG 2023 with `eeg`'s Jahresmarktwert less the published deduction, never below zero. `SettlementScheme::PostEeg` carries a `Weitergabe`; the monthly EPEX rate is gone. Einsd gains `verguetungsanspruch_ende_2020` and refuses `POST_EEG_SPOT` without it (constraint `ausgefoerdert_anspruch`).
- `eeg-billing` reads the § 51 cohort and its exemptions from `eeg`'s `Plant::regime()`. `kw_grenze` is removed.
- `grid-billing`'s Stromsteuer comes from `abgaben` 0.3 by year: 2,05 ct/kWh from 2003 to 2026, 0,1 ct/kWh in 2027, and a refusal for a year not yet read. The § 53c cap and Fahrstrom follow the year.
- Accountingd's `SuspensionAnnounced` carries the offered `abwendungsvereinbarung` terms (6–18 months, 12–24 above 300 EUR arrears) in place of a flag, and its schema refuses an announcement without the offer (`ankuendigung_mit_angebot`, § 41g EnWG).
- Productd discloses the published CO2 price under § 4 Abs. 2 CO2KostAufG for 2027 (65 EUR/t) and states why when a year has none; the provisional auction average is gone.
- `energy-billing`'s `PriceClause` replaces `IndexedPriceConfig`; `EngineError::PriceClause` is added. A missing index value refuses the invoice (`INDEXWERT_FEHLT`).
- `netzbilanzd`'s schema gains `vorab_information_quarters`, edited in place, and its Cedar policy the action `record-vorab-information` (`NB`).
- Edmd answers a transient storage failure on an ingest door with 503 `store_busy` instead of 500, so the sender knows the same delivery may be sent again.
- Makod's Formatwechsel impact reads archive files named as Allgemeine Festlegungen 6.1d Kap. 2.12 (S. 16) states, `Nachrichtentyp_Anwendungsreferenz_von_an_yyyymmdd_DAR.txt`; a name in the earlier `Typ_Sender_Empfänger_YYMMDD_HHMM_…` shape is counted as not read.
- `makotest` `first-look` prints a text report by default, grouped by action, with counterparty, send date and the segment as written; `--json` gives the new JSON shape. It reads subfolders and `.gz` and reports an edition the build lacks as undecided.
- `makotest` `validate_edifact` and `build_skeleton` raise `LookupError` (with `message_type`, `release`, `on`) for an edition the build does not carry.
- The Desk uses the shared stack design: `stack.css` and `Icon.tsx` are copied with their stamp, `tokens.css` keeps only the Desk's additions, and the icons blockiert/unbekannt/erneuern are blocked/unknown/renew.
- Workspace dependencies: `cloudevents-kit` 0.3, `krafka` 0.41, `abgaben` 0.3. edmd still links `cloudevents-kit` 0.2 through `gwa-events` 0.10.
- `eeg-billing` uses `eeg` 0.6 for negative-price calculations. Consumers using the re-exported price and delivery types with `eeg` directly must align their dependency.

- Edmd adds a `write_ref` assertion to interval storage and an optional `correction_id` to correction records for retry recovery. Ersatzwerte fill gaps and replace faulty readings in one conditional batch. Hot deliveries commit with their audit. Archived corrections and Ersatzwerte use recoverable intents.

- Edmd requires an order reference for ESA Typ-2 readings and keys each subscription separately. Archive status returns per-table health. Substitute methods live in Meterstore delivery metadata instead of `substitute_value_log.method`.

- ESA orders and stops reject unknown fields and competing location or stop dates. A Stornierung checks the supplied MSB.
- `mako-conformance` requires `--tenant` with `--inbound-secret` and probes signed deliveries from a different publisher.
- `mako-mabis` records a forwarded MaBiS-ZP (`ZpLifecycleCommand::ReceiveWeiterleitung`) and owes no Antwort. `BKV_PIDS` gains 55062/55063, 55205/55208 and 55211/55214, so a `bkv-strom` deployment finds the Summenzeitreihe of its 13003 / 13020. Makod reads a 55062/55063 as a forward where this deployment is the series' Weiterleitung recipient, instead of owing the BIKO a 55064.
- `mako-service` refuses inbound webhooks without a key, including in development. Both request verifiers return a mandatory `WebhookId` with a private constructor. Read it with `as_str()`.
- Vertragd accepts process events from Marktd with `inbound_secret` and quotations from Productd with a separate `angebot_secret`. An omitted quotation key disables intake.
- GPKE Stornierung answers require the 55022 sender (`requester_mp_id`), BGM number (`document`) and IDE transaction (`vorgang_id`).
- WiM Rechnungsabwicklung replies require `order` with both MP-IDs, the BGM document and PID 17006 alongside the MaLo and answer code.
- Process initiation and completion require signed makod delivery to Marktd. Edmd, Invoicd, Processd and Makod check the Marktd publisher. Edmd rejects conflicting reading orders for one process.
- Marktd requires signed Lieferende evidence with a process UUID, matching PIDs, positive verdict, MaLo, supplier and date. The repository takes an explicit supplier, date and process ID.

- `edi-energy` uses `edifact` 0.24. `InterchangeHeader::syntax_version` is a `SyntaxVersion`. JSON `syntaxVersion` carries the wire code as a string, including `"3"` and `"X"`. Makotest raises `ValueError` for missing or inconsistent trailers (CLI exit 2).
- Makod requires `order` with both MP-IDs, the BGM number and ORDERS PID for Datenabruf and configuration answers. A mismatch returns `order_reference_mismatch` and the open orders in HTTP, MCP and rehearsal results.
- Webhook JSON requires unique keys at every depth and a JSON payload instead of `data_base64`. Marktd and Vertragd reject changed bytes under an accepted delivery identity.
- Vertragd requires explicit, consistent market outcomes. A process can identify only one component per tenant and operation. Ersatzversorgung requires an explicit household classification.
- `wim.wertebestellung.liefern` requires the confirmed process ID, ESA and order document. WiM assignment replies must match the original transaction, parties and a single target location.
- `makod fahrplan` requires a journal sequence and an empty difference list. It rejects contradictory, repeated or out-of-order intraday replay evidence.
- Vertragd refuses new contracts and personal data for erased customers. Erasure checks open orders, metering and aggregation terms, clears owned links and returns `retained_correspondence` in place of `aufbewahrung`.

### Added

- edi-energy models the optional products of Codeliste der Konfigurationen 1.4 Kap. 6.1.2–6.1.4 (`OPTIONALE_PRODUKTE`, `Produkt::mit_eigenschaft`, `Produkt::jahresverbrauchsprognose`, `Produktpaket::mit_umsetzung`); the UTILMD builder refuses a product the PID is not „bestellbar über" or one past its Wiederholbarkeit (`Error::Produktpaket`), and `UtilmdTransaction::produktpakete` reads the Pakete back with their `CCI+Z65` in the NB's priority order.
- makod: the LF's Anmeldung carries `produktpaket` — `CCI+Z65` `Z01`/`Z02` and the optional products beside the Bilanzkreis (UTILMD AHB Strom 2.2 Kap. 5.3).
- mako-pruefung: `nb::produktpaket::waehle_produktpaket`, the NB's walk over the prioritised Pakete of UTILMD AHB Strom 2.2 Kap. 5.3.
- makod: a BKV sends its Zuordnungsermächtigung 55071 / 55072 to the NB (`mabis.zuordnungsermaechtigung.uebermitteln`), held to its AHB column. An Aktivierung reaches back at most to the month's 1.; a Deaktivierung falls on a 1., at least 5 WT ahead (BK6-24-174 Anlage 3 Kap. 10.2.2, 10.3.2).
- The EIV decides an activation's case from the SR's `Status_Duldungsfall` in its own acknowledged Stammdaten (Stammdaten AWT 1.4b S. 3). A Duldungsfall waits in `AnBtrWeiterzuleiten` for the BTR, with no answer window and no release (ActivationDocument AWT 1.1f S. 7, S. 35); an open case is held for a person.
- `redispatch-eiv-eingang` records the Ergebnisse der Prognosegüteprüfung (`Z12`, PlannedResourceScheduleDocument AWT 1.0f S. 3) and the DP's StatusRequests `A60`/`Z15` (AWT 1.1 S. 3) addressed to the EIV, which were dead-lettered.

- WiM Gerätewechsel after the Ausbau (WiM Strom Teil 1 Kap. 3.1.2 Nr. 3, 5 and 6, S. 46–48; AWH WiM Gas 2.0 Kap. 4.1.2 Nr. 5–6, S. 50). **Breaking** for the workflow types: `IftstaPayload` gains `ausbauzeitpunkt`, `MsbnState::Gesendet` becomes a struct variant, `GeraeteubernahmeData` gains `nachlauf`.
  - As MSBN, a confirmed 17009 records the Ausbau with `wim.geraeteausbau.erfassen`. That arms two Fristen: the IFTSTA 21036 by the 3. WT, and the Zählerstand, Strom 13017 by the 3. WT before the 28. Tag and Gas 13002 by the 7. WT. `wim.geraeteausbau.melden` sends the 21036 (`SG15 DTM+293`) through the AHB gate, and `wim.geraeteausbau.zaehlerstand-gemeldet` closes the reading's Frist.
  - As MSBA, the confirmed 17009 is indexed by MSBA and Messlokation. An inbound 21010 or 21036 from the same MSBN advances that one chain; with no such chain, or with several, the notice stays independent. A Zählerstand MSCONS of the chain's Sparte is also recorded on the chain, as `fristgerecht`, `verspaetet` or `unverankert`, measured on the original receipt. An `unverankert` reading is measured once the 21036 arrives.
- **Breaking.** Vertragd sends kontod each customer's `account-holder@1` per bound account (`POST /v1/accounts/{account}/holder`, `Idempotency-Key` = `client_reference`), naming only the contracts kontod binds there, and again only when its content changes. The new table `konto_holder_statements` records what was acknowledged; erasure removes it.
- `grid-billing` gains `bilanzausgleich` for Redispatch without bilanzieller Ausgleich (BNetzA BK8-26-001-A, from 01.01.2027); netzbilanzd serves it under `/api/v1/redispatch/aufwendungsersatz`, `/vorab-information` and `/kostenanerkennung`.
- Billingd bills district heating with an indexed price clause checked against § 24 Abs. 4 AVBFernwärmeV (`abrechnung.waerme_indexed_price`) and splits a period at each clause adjustment. A new site page covers heat and water.
- `makotest archive TARGET --seed N` and `generators.ArchiveGenerator` write a seeded synthetic archive: a clean folder, a twin with each fault class planted once, and a manifest. `build_skeleton` builds a profile's minimal valid message for one AHB column.
- Edmd reproduces metering's published sharing months end to end (`sharing-month.json`).
- The Desk shows every status as icon, word and tint, every control with a focus ring, and a failed read's service text under „Details"; Formatwechsel and Wasserstoff are rebuilt, and the Lastgang chart reads in dark mode with German dates and a kWh axis. Axe covers every route in light, dark and more contrast; a Biome lint refuses raw colours, durations, sizes, radii and written-out aria-labels.
- `CLA.md` and a pull-request template: a contribution is licensed under the Platform Contributor License Agreement.
- Edmd uses Metering 0.40 and Meterstore 0.26; `mako-redispatch`, `grid-billing` and netzbilanzd use BilAReM 0.9 (BK8-26-001-A Tz. 2.5). **Breaking:** `grid-billing::bilanzausgleich` takes the Mischpreis and amount per quarter hour from `bilarem::balancing`; `ANTEIL_ID_AEP` and `ANTEIL_REBAP` are gone. Edmd's substitution takes `fnn: true` for Strom quarter hours with MVE procedure IDs. With archival disabled Edmd uses PostgreSQL alone.
- **Breaking.** The MSB answers an Energiemenge Anfrage 17102 on `gpke.datenabruf.werte-senden` with `energiemenge`: `IMD++Z35` on MSCONS 13019 with its two Messklassifizierungen (`messklassifizierung`, `STS+10` start `Z36`/`Z38` and end `Z37`/`Z39`), `BGM+Z28` on 13016 with one or two `leistungsmaxima` (MSCONS AHB 3.2 Kap. 6.3.7, S. 33–43). `MsconsPayload.messklassifizierung` is a list.
- **Breaking.** A Zählerstand on MSCONS 13017 carries `ausfuehrungszeitpunkt` as `SG10 DTM+60` after a Gerätewechsel; makod refuses one a German day or more from its Gültigkeitsdatum (MSCONS AHB 3.2 Kap. 6.3.1, S. 27, `[129]`/`[130]`). `MsconsZaehlerstand` gains the field.
- **Breaking.** `gpke.konfiguration.beantworten` answers a Reklamation einer Definition 17122 on ORDRSP 19123 (`BGM+Z55`) out of `E_0544`–`E_0547` for an Übersicht and `E_0548`–`E_0551` otherwise, echoing the reklamierte UTILTS as `RFF+ACW` or `RFF+TN` where the tree's code requires it (ORDRSP AHB 1.1b Kap. 4.5, S. 33–35). `EingangAuftrag` gains `definition`.
- A daily retention sweep deletes business records past their period (§ 147 Abs. 3, 4 AO: 10/8/6 years from the end of the start year), per `mako_fristen::aufbewahrung`. Vertragd sweeps the records of an order that never became a contract; outputd sweeps issued documents (invoice, Gebührenbescheid, Mahnung after eight years, other letters after six). `[policy] aufbewahrung_zusatz_jahre.<table>` adds years, never removes them. The append-only triggers admit a `DELETE` only from the sweep, past the floor.

### Changed

- Profile import runs on `pdftotext` 26.12.0 (`xtask/pdftotext-version`); every imported AHB/MIG profile is byte-identical to its 26.10.0 extraction, only the recorded extractor version moved.

### Fixed
- Build: `.cargo/config.toml` gives every spawned thread an 8 MiB stack (`RUST_MIN_STACK`), because an unoptimised makod's deepest ingest path overflowed the 2 MiB default in tests and in `just dev`.
- edi-energy's validator counted a „mehr als einmal vorhanden" of a group's own `SEQ` inside that one group, so a second `SEQ+ZH0` Produktpaket's `CAV+Z75`/`Z76` Priorisierung was refused; it now counts the group's occurrences in its parent. Bedingungen `[69]` („drei- mal") and `[70]` („fünfmal") now read, and `[67]` keys on its named Produkteigenschaft `9991000002933` instead of any `CAV+ZH9`.
- makod: a `bkv-strom` deployment routes the PARTIN Strom it receives — the NB's 37001, the BIKO's 37004 and the ÜNB's 37005 — instead of dead-lettering it; `mako_gpke::GpkeReplies` replaces `allokationsliste::GasSupplierReplies` (**Breaking** for a direct user of that type).

- `redispatch-xml` dropped an SR's and a TR's `@Code` on parse and wrote Stammdaten the XSD refuses, so no activation could be matched to its SR.
- An activation addressed to the BTR (`ReceiverRole` `A21`) opened a Netzbetreiber `redispatch-aktivierung` process; the XML ingest now skips it on every deployment.

- Vertragd's `preisgarantie_override_log` is append-only at the database (`nur_anfuegen()`), like its other evidence logs; before, only a comment said so.
- Billingd and outputd cite the Rechnungsdoppel's eight years as § 14b Abs. 1 UStG and § 147 Abs. 1 Nr. 4, Abs. 3 AO; they named § 147 Abs. 1 Nr. 2–3 AO, the business letters kept six years, and § 14 UStG. `check-citations` refuses the old form.

- Einsd no longer refuses or holds every EEG plant from January 2027: an existing plant keeps its Fassung, and a plant commissioned in 2027 on a 2026 Gebotstermin is settled under the bid's law.
- Edmd completes a late delivery's audit row, § 60 Abs. 1 MsbG confirmation and billing-period invalidation on the resend when the transaction after the cold-tier append failed; before, the reading stayed current without them. **Breaking:** edmd's schema gains `late_delivery_effects`, edited in place; erasure deletes its rows.
- `wim.geraeteuebernahme.beantworten`: the MSBA answers a received ORDERS 17009 or 17001 with its ORDRSP (19015/19016, 19001/19002) out of the column's Entscheidungsbaum; the answer passes its AHB column before anything is written (ORDRSP AHB 1.1b Kap. 4.9–4.10, S. 44–48). Before, makod received the order and could not answer it.
- **Breaking.** Makod answers a command its workflow refuses as the caller's mistake, never a 500: `409 invalid_state` (wrong step), `422 command_rejected`, `422 invalid_payload` (failed validation), `501 not_implemented`; the MCP tools name the same codes.
- `mako-engine`'s `InMemoryProcessRegistry` refuses a correlation tag the SlateDB registry refuses (`/`, NUL, empty, over 128 bytes), so a key builder that would fail in production fails its tests.
- Edmd runs a meterstore write again while its failure is retryable (`LockTimeout`, `ConcurrentWrite`, `Storage`), up to five times, instead of failing parallel ingest for different MaLos. A conditional correction is repeated too, because Meterstore 0.26 runs no statement for a write already stored.
- `edi-energy` applies a Formatbedingung placed before a `∨`/`⊻` run of Voraussetzungen to every one of them (Allgemeine Festlegungen 6.1d Kap. 6.4.6, S. 61): in UTILMD `[914] ∧ [937] [127] ⊻ [128]` a value breaking `[937]` passed through `[128]`.
- Billingd prices water from the catalogue, applies a prosumer's clause, refuses a product whose gas clause it cannot read and cites FFVAV § 5 Abs. 1 Nr. 2 a).
- Edmd checks the exact predecessor of a correction and commits hot-tier changes with the audit. Erasure commits all retention epochs and application rows together. Coverage checks each active grid by balancing day.

- Edmd distinguishes substitutes, manual entries, device readings and corrections from MSCONS deliveries. Surveillance counts expected calendar slots and tracks silent registers across windows.

- Vertragd locks contracts before calculating retention. Erasure audit entries are append-only and a later withdrawal can extend the recorded deadline.

- Makod checks UNT and UNZ before REST or AS4 dispatch and reports trailer faults in CONTRL. Full and buffered `edi-energy` parsing checks envelope integrity and the declared repertoire before yielding messages. Errors use `Error::Parse` and `Error::Repertoire` respectively.
- Makod checks each Messlokation reference in a 55194 separately. An empty or repeated reference leaves the original request open.
- Configuration orders sharing a document number across PIDs keep independent processes. A retry preserves the first deadline. Overdue reading requests remain answerable.
- A missing process ID on a delivered Anmeldung or Kündigung leaves the component unchanged and records a follow-up error without resending the command.
- Vertragd includes the audited correspondence retention date in the customer's erasure event when records remain.
- When several live processes share a key, HTTP and MCP return `ambiguous_process` with the match count. WiM reports and assignments accept a process ID or market reference.
- Service outboxes preserve request traces through event and command retries. An explicit event origin takes precedence.
- Closed orders drop the working copy of the customer. The original order and withdrawal remain available in the customer export.
- Desk keyboard benchmarks wait for the rehearsal controls. PostgreSQL tests request an explicit dynamic port.
- The Konto v0.15.0 check covers concurrent signed corrections, site-specific suspensions and a single feed-in payout. The payout check uses the account settings ETag.

## [0.58.0] — 2026-12-17

### Breaking

#### Market communication

- Makod rejects explicit nulls in party, location, order and process selectors. Read matching transactions from `selection.open_references` in rehearsals and `structuredContent.open_references` in MCP errors. Datenabruf conflicts return `open_orders`.
- `mako_wim::technik_aenderung::auftrag_key` takes the receiving MSB as its second argument. Orders with the same sender and document at different MSBs have independent deadlines.
- WiM and MaLo-ID handlers require typed metadata and reject unknown fields. Retries must match the original request. Callbacks go to the authenticated caller. Reseed the MaLo cache for the address index and counts.
- With `asx` 0.24, stored AS4 receipts require `RefToMessageId` for non-repudiation. Makod checks message IDs and signed references on readback. BDEW messages allow one transfer file. Unsigned messages return `EBMS:0101`.

#### Events and access

- Webhooks require CloudEvents 1.0 with a nonblank source, ID and type. Receivers reject duplicate attributes and foreign Mako sources before deduplication. Use the engine tenant UUID in AS4 and Netzzugang source filters.
- Set `secret` per subscription. Rotate with `previous_secret` and `previous_secret_until`. Makod requires different keys for marktd sync and ERP delivery. Accountingd requires distinct `inbound_webhook_secret` and `erp_hmac_secret` values.
- Edmd uses Krafka 0.37 with automatic consumer group negotiation. The signing key is a `SecretString`. Invalid settings block startup. Ingest rejects duplicate signing headers, unknown fields and null labels.
- Vertragd binds contract links to the tenant and framework owner. Conflicting ERP retries return 409. Erasure clears site labels, framework notes, consent flags and login times and prevents portal reactivation.
- Agentd erasure requires one nested target. Close the case and clear holds and active runs before destroying its key.

#### Billing

- Billingd scopes history to the supplier and location. An unavailable history query stops issuance when the risk gate is enabled. `check_billing_anomaly` accepts a decimal string threshold and returns a null verdict without two prior invoices.
- `billing-anomaly-agent` runs only by name with `record_id` and an optional `position_number`. It explains stored findings without scoring, automatic escalation or MaLo memory.
- Energy-billing trace builders, totals, invoice assembly, merge, VAT breakdown and BO4E export return `Result`. Billingd refuses unrepresentable totals with `INVOICE_TOTAL_UNREPRESENTABLE`.
- With `billing` 0.21, cent conversions and line nets use `ExactDecimal`. Combined invoices preserve refusal codes. EN 16931 validation with `en16931` and `en16931-formats` 0.14 rejects unknown creditor country codes.

- Agentd reports tariff comparison readiness and portal evidence without annual savings or delivery authorization. EEG review uses the monthly amount from einsd. Batch counts can be null when evidence is incomplete.

### Added

- `makod fahrplan` verifies a Flexpool nomination against its approved revision, replayed orders and frozen routes and renders an offline ESS 2.3 schedule with `entsoe` 0.2.
- The Desk approval form and command palette show candidate references and wait for rehearsal before submission.
- ERP, EDIFACT and Netzzugang deliveries support timed key rotation and forward trace context. Vertragd includes tenant-scoped contract references in `erasure@1`.

### Fixed

- Makod checks stored locations before answering orders, rejects conflicting Lieferbeginn assignments and leaves APERAK and CONTRL unattached when process references conflict or a lookup fails.
- Definitive storage refusals no longer stall Kafka ingestion. Database tests wait for published PostgreSQL ports and fail on setup errors.

## [0.57.0] — 2026-12-15

### Breaking

#### Market communication

- Select an open request with `market_reference`. Omit the selector for a unique match. Makod rejects explicit nulls, including null e-mobility registrations. REQOTE, QUOTES, ORDERS and ORDRSP use the document number alone.
- WiM UTILMD intake requires BGM. Gerätewechsel, Verpflichtungsanfrage and WiM offers and refusals verify the original request and requester role. Supply `messtechnik` for Strom in `wim.stoerung.bestaetigen` and `ergebnis_werktage`.
- ESA offers use `bindungsfrist_tage` from DTM+137. Each Artikel-ID must match the requested Messprodukt. Consent and ordering use the same offer.
- Answer MSB control orders in makod. Coded SR confirmations require matching marktd execution evidence. Select ambiguous transactions by process ID.
- Processd always returns `answer_context`. REST and MCP filter by document, transaction and responsibility. `list_processes_by_family` returns structured results. Invalid PIDs and unknown process query keys are refused.
- Strom UTILMD builders use `rubo4e` 0.16’s `BilanzkreisId`. Vertragd accepts X- and Y-EICs. Marktd checks the MaLo’s Sparte.

#### Billing and customer data

- Billingd sends Konto 0.12 an ordered Storno and full replacement rating for price changes. Sharing credits require exact decimal balances. Use `metered_import_kwh` for signed readings and `consumption_kwh` for clamped demand.
- Netzbilanzd accepts `urn:mako:netzbilanzd:remadv:1` with both invoice identifiers and payment or dispute evidence. The billingd VPP webhook requires `data.tx_id`. Both reject changed data under a reused delivery ID with HTTP 409.
- Set `[konto].billingd_url` and a dedicated `billingd_token` in vertragd. Posting traces must match issued charges for the contract and MaLo. Configure named LF `suspension_reviewers` in accountingd. Orders stay on hold until approved.
- Portal logins bind to one customer per tenant. Creating the primary login requires identity management permission. REST and MCP restrict site access to the active login.
- Erasure derives the operator from authenticated claims. Send only `legal_basis` to accountingd or `reason` to edmd. Accountingd removes payment aliases, revokes mandates and blocks automatic matching. Mandate references cannot move between accounts.
- Edmd requires Meterstore 0.23, a registry scoped by `identity.tenant` and keys for active suppressions. Eeg-billing uses eeg 0.5.1 price types.

#### Deployment and integrations

- Set `MAKO_OPERATIONS_ADDR` for a stable private listener serving `/metrics`, `/livez` and `/readyz`.
- Recreate the outbox and subscription tables together. CloudEvent identity uses source and ID. Feeds, delivery and replay enforce the source tenant. Undeclared Mako events, shadowed envelope fields and insufficient handling labels are refused.
- Match `webhook-id` to the CloudEvent ID. Send rotation signatures in one space-separated `webhook-signature` field. Convert `WebhookError` to `ApiError` for HTTP 401 with `webhook_signature_invalid`.
- Agentd uses Agentplane 0.65. Custom Responses endpoints allow omitted keys. Startup rejects invalid endpoints, blank or duplicate keys and inconsistent tool grants. An omitted `mutates` counts as true.

### Fixed

- Marktd routes MSB Sperrung and Datenabruf to MSB subscribers. Processd checks both parties and the order before starting the Strom deadline. Meter-data redeliveries preserve the first deadline. Use `orders_pid` for reused document numbers.
- Vertragd reconciles suspensions and lifts with the accountingd case and makod order. Only confirmed execution changes the reported physical state.
- Billingd checks evidence digests at issuance and retrieval. The Desk and portal distinguish evidence mismatches from arithmetic and seal failures.
- Energy-api identifies empty trust bundles by index in `root_ca_pems`. The workspace locks `ecdsa` 0.17.1 for [RUSTSEC-2026-0675](https://github.com/RustSec/advisory-db/blob/main/crates/ecdsa/RUSTSEC-2026-0675.md).

### Added

- Klärfälle show the original transaction and answer responsibility in the Desk, REST and MCP. The Desk identifies the read-only AI assistant before the first question.
- `just check-esales` tests signed contract replay. The Konto check verifies concurrent corrections. Release guards check publishing order, SQL preparation and market reference selection.

## [0.56.0] — 2026-12-14

### Breaking changes

- Replace `Workflow::upcast` with ordered conversions in `EventPayload::UPCASTS`. Writers derive each event version from its conversions. The payload guard checks the order and presence of historical readers.
- Gas nominations require a `tk-gas` deployment and the Transportkunde’s `TK` identity. `bkv-strom` authorises MaBiS commands.
- WiM invoice 31009 requires the configured Strom MSB in `sender_mp_id` and an explicit `recipient_mp_id`. Gas settlements cannot issue 31009. Invoice dispatch and deadline calculation use the same Berlin date for the Zahlungsziel.
- processd requires recorded NB inspection findings to decide an identified Neuanlage. A missing quarter-hour metering finding holds a generating location for review.
- Cancellation comparison fields in `invoic-checker` and `mako-pruefung` are optional. A missing comparison holds the invoice at the first unresolved step.
- Cancellation facts carry one original-invoice match. Multiple matching receipts hold step 10 for review. A cancellation cannot match itself.
- `invoic-checker::is_cancellation(pid, invoice)` recognises PID 31004 independently of the BO4E flag. An ESA cancellation with no original reference refuses at step 10.
- WiM’s answer command and event carry an optional `closure_includes_malo` field for the 55052 closure supplement.
- Charging-session imports validate virtual MaLo identifiers and require a 32-byte keyed digest for token references. Balancing area imports validate month boundaries and reject overlapping assignments. Read the protected dates through `valid_from()` and `valid_to()`.

### Market communication and billing

- Vertragd rejects a suspension when the authenticated konto site omits the MaLo or names a different one.
- Vertragd holds suspensions with inconsistent posting evidence, duplicate bills, invalid dates or inexact cent amounts. Malformed claims produce a hold reason.
- Reject missing and mismatched contact addresses when a PARTIN message contains multiple communication channels. Each address is checked against its own COM qualifier (PARTIN AHB 1.1, ch. 5.1, p. 16).
- Cancellation review distinguishes an unknown invoice from a received invoice awaiting dispatch. Closing a dispute preserves the refusal sent to the market.
- Invoice review preserves the configured recipient role on Preisblatt B checks.
- The WiM Strom 31003 catalogue resolves invoice and cancellation refusal codes under `E_0259` and `E_0261`.
- Neuanlage refuses a reply code outside `E_0608` or a confirmation/refusal that contradicts its published cluster.
- Strom 55013 and 55601 use the profile in force on the issue date. The NB includes the metering classification on 55013 when that profile calls for it.
- UTILMD 55239 validates the confirmation-only SG8 groups against the decision in the same transaction.
- UTILMD rendering rejects a transaction-reason supplement outside its PID column.
- Control Measures transport errors distinguish timeout, connection refusal and TLS certificate verification failure without recording the order.

### Workflow replay and storage

- Replay every registered workflow with `just test-histories`. Check decisions, refusals, event folds, outbox intents and deadlines on both stores.
- Workflow replay rejects a stored event whose envelope names a different event type than the decoded payload.
- Upgrade SlateDB to 0.17. Wait for write durability, refuse overflowing temporary record lifetimes and ignore obsolete outbox index entries after a reschedule.
- Add a test-only `Faulty<S>` store for append and acknowledgement failures. Exercise concurrent writes, acknowledgements and deadline reads on both stores and AS4 redelivery across a local store restart.

### Profile validation and release checks

- Compare Word source spans and structural differences across all profile editions with `just test-word-profiles`. The ORDERS reader excludes text below the table from condition 60.
- Word profile imports refuse incomplete case rows, overflowing column widths and continuations that move a case into the condition column. Diagnostics identify the XML byte offset.
- The Word profile reader reports malformed case-table headers at their XML position and retains INVOIC association code `2.8e` and the wrapped IFTSTA code-list identifier `G_0055`. The PDF reader keeps a wrapped group status with its group across a page break.
- EDIFACT mutation tests cover conditional requirements, sequence numbers and ownership-preserving discriminator changes. Each accepted mutation must lose its blocking finding when the corresponding requirement or field occurrence is disabled.
- Compare three decision-tree editions across GPKE and metering orders. Mutation tests cover repeated tags within their parent, compound requirements and annotation-only rules.
- The edition audit checks role-specific ORDRSP replies 19009, 19010, 19101 and 19102 and IFTSTA reports 21000, 21001, 21005, 21025 and 21027.
- The edition audit covers MSB suspension replies 19118 and 19119 in both sectors and detects omitted runtime replies across all audited families, with one deletion test per PID and edition.
- The edition audit checks the seven GPKE configuration reply PIDs against their binding ORDRSP decision trees.
- The edition audit checks the MaBiS Zählpunkt workflow’s six answer PIDs, including tree selection on shared replies.
- Check MaBiS complaints and aggregation refusals, the recipient of each Abrechnungsdaten status, and 18 invoice tree bindings in the edition audit.
- The EBD catalogue check selects the latest correction by calendar date.
- CI verifies that the OpenAPI compatibility check rejects a corrupt checker archive and reports checker failures.

## [0.55.0] — 2026-12-12

- Word profile comparisons locate each element operand and code in its original XML. Wrapped condition definitions retain their continuation across page headers.
- CONTRL message-error acknowledgements accept MSCONS, ORDCHG, QUOTES and REMADV as referenced message types.
- The decision-tree inventory includes ESA order and cancellation replies 19011–19014.

- Vertragd verifies the full kontod reviewed-claim snapshot before reporting a suspension for local review. A truncated snapshot or a claim from another contract keeps the case unverified.

- REMADV 33003 checks the full rejection-code condition in AJT DE4465, including references 91 and 92. Its profile includes the published AJT examples for header and position rejections. Word comparison follows the SG7 predicate across its page break and reports incomplete predicates with their XML row.

- **Breaking:** `energy-api` Control Measures callbacks receive typed attempt metadata. Use `verified_router` with content trust anchors and `ControlMeasuresClient` for signed orders. Content signing uses brainpoolP256r1. HTTP clients require HTTPS and disable redirects and environment proxies. Configured TLS trust anchors replace platform roots.

- Release qualification compares send decisions for each binding-generated message under the PDF and Word profiles. The Word reader keeps separate status and operand alternatives within one case cell. The importers preserve wrapped Gas balancing codes, and the Word reader assigns inset prerequisite definitions to the labelled condition column. The PDF reader retains long single-column group conditions and the printed trigger of a group with a blank segment status.

- The PDF importer keeps wrapped party roles, message type codes and AHB chapter headings in their fields. REQOTE 35005 retains the unreadable status on its SG14 CTA segment.
- Both profile importers verify the PID at its qualified RFF segment for each numbered case. The Word reader extracts package prerequisites, interchange envelopes and condition definitions continued after page breaks. It follows chapter bookmarks, positioned case columns, repeated elements and tables split across pages.
- The generated EDIFACT corpus checks the rejection of a missing mandatory segment group.
- The edition oracle checks the decision trees for generating LF assignment replies (55608 and 55609), all four MaBiS list corrections and all six IFTSTA 21033 price-request refusal trees against the binding AHB.

- A WiM removal notice records the reading cutoff for its addressed sector separately from the notice deadline.

- **Breaking:** Construct a Strom Paket application through `PaketAntrag::nbn_bekannt` or `nbn_unbekannt`. Both constructors validate the application. Confirming the incoming operator with a Gas date leaves the Strom application intact.

- iMS-Ersteinbau selects an answer PID only when its code and decision agree under E_0233. The edition oracle checks both answer PIDs.
- Generated UTILMD messages use a checked Paket-ID in CCI+Z67.

- The Desk compares a candidate format with archived messages and shows the affected messages, rule findings and unread inputs.

- `check-specs` verifies open roadmap entries and resolves milestone references against active and archived specifications. Standalone release checks resolve the profile and site paths from the workspace.

- **Breaking.** `mako-nbw::PaketId` uses the BDEW P9 format and check digit. Parse issued identifiers with `PaketId::new`.

- `marktd` refuses master-data writes carried by a Paket-ID clearing reply (55692).

- **Breaking.** `mako-nbw` rejects out-of-range handover and milestone dates. `Aenderungszeitpunkt::months_before` returns `None` if the lead exceeds the calendar. `mako-fristen::add_months` also returns an optional date. Payment plans refuse an unrepresentable final instalment before creating the account.

- WiM records the meter removal instant and original receipt on IFTSTA 21036. Its deadline catalogue distinguishes the notice from the Strom and Gas closing readings.

- **Breaking.** WiM device orders expose `device_category` separately and reject invalid installation dates before claiming the transaction ID.

- GPKE configuration replies accept `planned_correction_at` for ORDRSP 19130 A06 and preserve the UTC minute in DTM+292.

- **Breaking.** GPKE supplier rejection events carry ordered validation findings. Replay preserves each stored v1 rejection as one finding. The default workflow reader rejects unrecognized schema versions. UTILTS 25001 counts Messlokation steps within their transaction and period when checking addition.

- **Breaking.** EEG billing uses `eeg` 0.4. The run-length lookup returns a result. Historical multi-block settlements apply the EEG 2021 grouping change on 27 July and hold ambiguous monthly quantities.

- **Breaking.** APERAK acknowledgements carry their own document number. `AperakBuilder::document_id` sets it. BGM 312 and 313 select the AHB column, and APERAK events omit `pid`. COMDIS owns PIDs 29001 and 29002.

- **Breaking.** The E_0209 lookback constants move to `mako_fristen::vorlauf`. WiM uses the original Berlin receipt date to check an LF termination under E_0209. The answering MP-ID must match the order recipient, and its licensed market role selects the answer tree.
- **Breaking.** Invoice tree lookup now takes the sector. Gas and unknown-sector 31001–31003 invoices cannot select a Strom tree. Invoicd holds unresolved refusals. The demo shows the Gas tariff deviation in the held-receipt queue. Header findings precede position findings on Netznutzungsrechnungen, and position refusals retain each original line number on REMADV 33004. Time-based invoice positions require a representable product of quantity and duration.
- Vertragd requires a konto supply-site binding for a suspension and rejects generator bindings.
- **Breaking.** Accountingd replaces `[eeg] auto_payout` with `payout_mode` (`manual`, `automatic` or `konto`). The first recorded plant-month receipt fixes its payout owner.
- **Breaking.** UTILMD Produktpaket builders require a validated `BilanzkreisId`. Electricity balance groups accept X- and Y-EICs across contract, MaBiS and makotest inputs. Gas uses its MGV code.
- The EDI@Energy segment layouts cover every published MIG slot, including repeated status reasons and SEQ action code DE 1229.
- Deadline registration and cancellation retry concurrent counter updates. Rescheduling retains a single scheduler entry.
- Workflow migrations refuse to save a snapshot that the target workflow cannot reconstruct from its events. Concurrent appends keep the snapshot sequence aligned with its contents.
- Gas supplier applications and Strom meter readings retain their recorded values when replay encounters additional fields.
- The EDI@Energy corpus checks position-specific violations and compares the decision trees permitted for each answer PID with an independent index. The source mirror includes the editable Word documents.
- PRICAT validates measurement, configuration and technical products against the configuration list for the applicable edition. PRICAT checks consecutive price periods and UTILTS matches the operator and period in the same group.

## [0.54.0] — 2026-12-11

- `import-profiles --from-docx` independently reads BDEW Word tables into scratch profiles and reports raw structural differences, including missing fields distinct from explicit nulls. Output must be a new directory outside the workspace; incomplete field coverage is listed in the scratch report. Missing or duplicate input options are refused before reading inputs.

- **Breaking.** GPKE 55691 commands and persisted events carry explicit dated Paket-ID operations and authenticated receipt provenance. `marktd` records assignments and withdrawals atomically with signed evidence and notification; authorised REST and MCP reads resolve the state at a required RFC3339 instant. Clearing replies cannot change this timeline.

### Market communication

- Makod records an event for each market message sent or received and signs webhook deliveries. Operators can retrieve the archived bytes by reference. The three-participant supplier-switch fixture and `makotest first-look` verify message and reply references.
- Processd exposes the role-visible supplier-switch evidence at a chosen instant. Makod’s container checks the running writer over HTTP and keeps its store private to the service user.
- **Breaking.** Use `entsoe::schedule` for ESS 2.3 nominations. `mako-redispatch` re-exports BilAReM 0.8 and uses validated wind-bin factors.
- **Breaking.** EDI@Energy builders accept owned segments. Parse the wire for source positions. Numeric fields reject malformed decimals. `RuleOrigin::from_issue` replaces `classify`. Drain pending per-message syntax rejections before upgrading makod’s CONTRL store.
- Ambiguous INVOIC prices and correction factors leave the BO4E unit price unavailable. The GPKE ÜZ deadline is measured at receipt.
- `hydrogen-market-messages::MarketMessage` reads draft v0.9 BALANCING and BALANCINGGROUPLIST files. Authorized hydrogen BKVs can review continuous balances in Desk.

### Billing and contracts

- **Breaking.** EEG settlement uses eeg 0.3 price and quarter-hour types, the Berlin delivery date for `minimum_run_quarters`, and `pilot_wind_basis` for pilot status. Supply ordered, distinct quarters with metered bounds 15 minutes apart. `biogas_low_price_kwh` applies the § 51b threshold to the complete series.
- For plants of at least 400 kW commissioned or bid from 1 January 2023 through 24 February 2025, rerun affected negative-price settlements for 2024–2026.
- **Breaking.** Gas pricing validates acquisition costs separately from the UBA evidence required for CO₂ cost disclosure. SOLAR tariffs declare their supply model so residential Mieterstrom invoices apply the dated gross price ceiling.
- Network levies use abgaben 0.2 rates and sources from 2023, including the final 2027 grid surcharge. Edmd allocates sharing quantities by contract. Billingd exposes the issued quarter-hour evidence and its cancellation.
- **Breaking.** Feed-in charges identify the registered contract or statutory TR-ID. Corrections retain the original reference. Contract lifecycle events carry the qualified contract number. Stored numbers allow 1–64 printable ASCII characters without spaces. A resume must name the suspension item in `lifts`.

### Service interfaces

- **Breaking.** Eight productd MCP reads and the generated webhook reads use their REST arguments, responses and permissions. Event selectors accept exact names or a trailing prefix wildcard. Successful webhook deliveries are retained for seven days by default.
- Edmd records signed imsys gateway revisions. The workspace uses metering 0.36 and MeterStore 0.22. Service and Desk SBOMs use CycloneDX 1.6.

## [0.53.0] — 2026-12-07

- **Breaking.** `eeg-billing` feed-in intervals take an `eeg::QuarterHour` and an exact spot price. Hourly § 51 rules use the calendar-hour mean and the run’s starting Berlin year. Runs crossing a billing month use adjacent prices and count only the billed feed-in.
- **Breaking.** Tender settlement requires the commissioning date and awarded round (`SettleInput::gebotstermin`) to select the § 51 cohort.
- **Breaking.** For § 51b biogas tenders, supply `SettleInput::sect51b_low_price_kwh`. `einsd` derives it from metered quarters at spot prices ≤ 2 ct/kWh, issues separate receipt lines and refuses incomplete or conflicting evidence.
- `einsd` refuses an unrepresentable monthly meter total.
- WiM 31003 leaves the Strom rental deadline open when an invoice repeats a header period bound.
- Require `serde_json` 1.0.157 for RUSTSEC-2026-0649 and RUSTSEC-2026-0650.

## [0.52.0] — 2026-12-06

- **Breaking.** Redispatch settlement uses `bilarem` 0.7. Submit the measure and TR observations to `netzbilanzd` for settlement or comparison. The standalone comparison selectors and local calculation types are removed. A shared Netzlokation is capped before rounding. Grid billing rounds its financial correction to cents.
- Redispatch refusals identify the affected TR or wind bin. Wind-bin corrections reject duplicate indices and negative twelve-month evidence.
- **Breaking.** Calendar proration rounds the quotient once at decimal working precision with `billing` 0.20. Invoice validation uses `en16931` 0.13 for exact R120 and R040 comparisons. Agentd uses `agentplane` 0.62.
- WiM 31003 checks the original receipt against the equipment purchase deadline for Strom and WiM Gas 2.0, or the stated Zahlungsziel for Gas additional readings. Ambiguous service evidence produces an advisory.
- Desk shows the earlier confirmed Anmeldung and delivery evidence for each Strom 55038 or Gas 44038 displacement notice when verified. A Gas 44037 shows the incumbent, exclusive end Gastag and delivery evidence on its originating Anmeldung.

## [0.51.0] — 2026-12-05

### Market communication

- **Breaking.** Replay IFTSTA through `POST /edifact`. The stream-ID receive commands are removed. Independent WiM notices are filed by document. Each held ESA document has its own Desk decision and deadline.
- **Breaking.** Redispatch acknowledgements match the sent document’s parties, type, ID, creation time and applicable version. An EIV activation response identifies the original A96 revision.
- **Breaking.** Strom and Gas data-request replies identify the original ORDERS and parties. Metering cancellations match the delivery document, category and parties. Strom 13014 reports and GPKE Z88 clearing requests open independent processes. GPKE E03 replies identify the issued UTILMD transaction.
- **Breaking.** WiM offers match the original REQOTE and parties. For 35001/35002/35004/35005 the Desk previews and sends the exact reviewed message with the operator’s identity in the audit header. The `[msb] auto_preisanfrage` setting is removed. Refusals for 35002–35005 use IFTSTA 21033.
- **Breaking.** ESA offers match the requested product and price each Artikel-ID with its own unit. Only backend offers carry OBIS registers. In `makotest.build_quotes`, `product` takes the line qualifier and code, and `price` takes the article, amount, price type and unit.
- **Breaking.** Invoice replies match issuer, payer and original document. COMDIS 29001 requires a previous refusal on 31001, 31002, 31009 or 31011. Gas 31011 issuers receive payment advice. Multi-invoice replies go to the dead-letter queue together.
- Invoicd checks individual electricity and gas MMM invoices with E_0801 and aggregate Gas MMM with E_0802. A future invoice date produces a Z43 refusal. Missing contract, quantity or price evidence goes to operator review. Redelivery reuses the saved answer after an interrupted dispatch.
- **Breaking.** Gas master-data answers take the received change’s `process_id`. Changes at one location can be answered independently.
- GPKE Neuanlage replies, MaBiS list corrections, WiM technical orders, GaBi Gas allocation replies and Redispatch decisions match the original document and market parties. MaBiS 55201 carries Ausfallarbeit, while 55065 includes its balancing start.
- **Breaking.** Answering WiM 17002 requires `marktrolle`. Orders at one MeLo have independent deadlines and can be selected by BGM. MaBiS correction commands identify the original by `pid`, `sender_mp_id` and `listennummer`. Bilanzierungsgebiets- and DZÜ-list corrections verify the settlement header and retain revised member values.
- The BDEW validation gate checks the compiled answer catalogues. Gas registration and Ersatzversorgung include all published refusal codes in E_3007 and E_3008.
- Redispatch 21037/21038 checks every status against its NB or BTR decision tree. The Desk shows the refusal reason and keeps the service diagnostic under Details.
- **Breaking.** A GeLi Gas supplier cancels a delivered, unanswered request on its original process. Acceptance closes that process as cancelled. Refusal preserves its answer deadline.

### Services and billing

- Vertragd reads suspension sites from `order@1`, accepts additive fields on authenticated intake, withdraws an outstanding suspension for the matching site and holds an ambiguous resume for review.
- Einsd records signed feed-in credits and VAT corrections. Accountingd pays the gross receipt and reports net support. The Desk shows the tax hold and positions for the selected receipt. Retail rating excludes statutory feed-in and prorates fees at full decimal precision.
- Konto integrations remain held for physical suspensions without verified claim references and for external feed-in disbursement without a verified generator account and an agreed payer.
- **Breaking.** Use `billing::Rounding::HalfAwayFromZero.round(value, places)` in place of `RoundMoney` and `round_money`. Accountingd requires a `doubleentry/4` journal and refuses an existing format 3 journal without modifying it. The workspace uses billing 0.19, doubleentry 0.11, en16931 0.12 and krafka 0.33.
- **Breaking.** Each emitted CloudEvent has a versioned native schema. Fixed records reject undeclared fields. Declared extension maps retain their own limits.
- The Desk shows incoming and outgoing business responses. A failed command records whether the receiver refused it, was unavailable or left delivery unconfirmed. Successful delivery clears the failure.

## [0.50.0] — 2026-12-04

- The [mako-service SDK](https://crates.io/crates/mako-service/0.50.0) is available for external daemons. Its heartbeat example includes health checks, tenant-scoped reads and a transactional outbox.

- **Breaking.** PRICAT Z32 price sheets (27002) check metering articles against the recipient, validity start and any gMSB/wMSB restriction. An off-midnight start bars sending. Missing party evidence produces an advisory. Rust callers can supply `PartnerContext::sender_msb_capacity`.
- **Breaking.** PARTIN, UTILMD and ORDRSP require a postcode when the BDEW country list marks it as required.
- Platform-parsed messages retain their registry through sending and receipt. Explicit process contexts can override it. Platform validation runs the message type’s semantic checks.
- PRICAT checks MaBiS and historic MSB article check digits even when the catalogue is unavailable. Advisories distinguish missing catalogue editions from unlisted rows.
- **Breaking.** An Aufteilungsfaktor takes only its property. A technical-resource allocation takes one TR-ID in S2.2. UTILMD Strom S2.1 and S2.2 check whether a product value is required, forbidden or malformed using the applicable configuration list. Findings identify the affected product occurrence.
- **Breaking.** `edi-energy` replaces `Parteirollen` with `PartnerContext` for sender and recipient roles and sectors. Makod applies known NAD party facts at receipt and before sending. The marktd partner GET returns the stored `sparte` and an RFC 3339 `updated_at`, matching the list endpoint. Both IFTSTA profiles retain the complete Gas condition [493].
- **Breaking.** The marktd partner key is `(tenant, mp_id)` across REST and MCP. Saving an LF queues outstanding price sheets per grid operator in the same transaction. Concurrent partner writes receive distinct versions.
- EDIFACT validation reports why an AHB condition could not be decided. The SDK and browser identify the condition and distinguish unreadable rules, missing party roles and facts left open by the message.

- **Breaking.** `edi-energy` uses `edifact` 0.22 for CONTRL, including the decimal-notation errors 19 and 38 at UCD level. Makod renders the recorded decision after restart, preserves explicit reply references, and refuses invalid references or contradictory fault evidence.
- Profile checks identify the unread AHB condition and format version when coverage changes, including changes that leave the total unchanged.
- **Breaking.** Makod matches MSB assignment confirmations and Gesamtvorgang answers to the original transaction. AS4, REST and hosted deliveries retain their first receipt across retries. The process history shows the receipt, rule, due time and firing. A refused message records its protocol answer and deadline atomically.
- **Breaking.** Supplier changes resolve notices against the dated recipient roster. An unresolved joint Tranche notice stays in NB review. The approval preview reports the same hold as execution, and read-only Desk users can inspect each share. The billing-through-LF offer (15002) requires the MSB’s election on the received 17134. Formula dispatch, invoice corrections and equipment commissioning retain their originating references and separate sender and recipient deadlines.
- The UTILMD product layout recognises the NB, LF and ÜNB Verwendungszweck fields in a Strom commissioning request. The product ID still comes from the first PIA composite.

- **Breaking.** ESA price requests and orders require active consent from marktd. Orders recheck the original offer parties and location. Partial withdrawals remain retryable and skip queued stops. The WiM consent API distinguishes denial from an unavailable registry.

- **Breaking.** Modell-2 requests and answers use the original parties, BGM and IDE. Makod exposes registration, assignment-end and deregistration commands and starts each inbound answer window at receipt.
- **Breaking.** Strom and Gas business-data requests take the requester role from the authorized command envelope. WiM equipment-order replies match the original order type, parties and header ON. ESA quotes require the original REQOTE number in header RFF+AAV. Command retries are bound to their authorized market role.
- **Breaking.** accountingd records customer notice delivery and sends a stable suspension order. A payment withdraws an outstanding order. Reconnection requires evidence of physical interruption.
- **Breaking.** Native event schemas use `/schemas/events/v1/`. Webhook retries keep the event ID and body and sign each attempt. marktd scopes receipts to tenant, authenticated sender, source and event ID.
- **Breaking.** vertragd publishes order-item supply dates, the terminating party, withdrawal outcomes and `product-notice@1` for price changes, term expiry and renewal. Erasure publishes `erasure@1` in the audit transaction. The audit takes the operator identity from the authenticated token.
- The vertragd OpenAPI describes the required termination date (`lieferende`) and the tariff change's `komp_id`, `initiator`, `new_product_code` and `wirksamkeit`. Erasure accepts `force` and `request_reason`; omit `requested_by`.
- **Breaking.** billingd distinguishes supplier charges from public levies when rating and issuing documents. Contract-rated charges carry a qualified contract reference and retain the source line for corrections. Rated products and correction differences use exact arithmetic from `billing` 0.18.
- **Breaking.** The 17116 Strom and Gas MSB answer accepts the addressed ORDERS reference. Ambiguous location-only answers return candidates. Repeated deliveries retain the first deadline. CONTRL replies address the parties from the incoming UNB, including Gas.
- **Breaking.** accountingd payment notifications carry a document reference. Authorized consumers fetch the SEPA file from accountingd. Bank details stay out of subscriber events.
- edmd exposes the allocatable pool separately from signed generation and requires a directional electricity reading for each sharing participant and quarter.
- **Breaking.** agentd, processd and invoicd expose `mako_` metric names with a `service` label. Makod counts terminal outcomes after acknowledged ERP delivery. A failed invoicd database query fails the scrape.
- The demo gives each Anmeldung its own transaction reference and supplies the dated MSB evidence for a Strom acceptance. It splits meter readings at edmd’s storage watermark.
- Release checks verify each crate’s workflow commands separately when Rust type names coincide.

## [0.49.0] — 2026-11-30

- **Breaking.** `entsoe-edi` writes complete ESS 2.3 A02 schedules for a Berlin delivery day. `ScheduleQuantity::from_kw` returns a `Result` when converting to MW, enforcing the ESS 17-character limit.
- billingd can issue a full Storno and replacement invoice together for a revised reading. Supply `replacement` to queue both documents. Rated charges carry the exact difference. Concurrent corrections return the same replacement ID. An unrepresentable difference returns HTTP 422.
- **Breaking.** For a 21029 decision, failure report or LF/NB notice, copy `market_reference` from the process history. A MeLo alone selects the sole eligible notice addressed to the acting party. Ambiguous answers return the open references. The single-location helper `mako_wim::ersteinbau::vorabinformation_key` is removed. Inbound replies that match multiple processes are held for review.
- **Breaking.** Sharing bills require `sharing_community_id` on the contract component. Billing verifies the participant, plant and exact quarter-hour window and forwards edmd’s structured refusals. Both allocation endpoints report signed plant generation.
- **Breaking.** Customer references use `customer_id` across REST, MCP, events and SQL. Customer creation accepts `erp_customer_id`. The invoice recipient’s delivery-point attribute is `mako:malo_id`. Retail quotes and orders take `items[]` under one frozen offer.
- **Breaking.** Route contract events by `dataschema`. `order@1` carries the state of each original item. `product-lifecycle@1` carries the contract state and preserves the originating order correlation, including partial activation. A late Widerruf keeps its native schema.
- **Breaking.** Subscribe to `de.mako.vertrag.belieferung.beendet` for the last actual Lieferende. It replaces `de.mako.vertrag.abgeschlossen` and carries `product-lifecycle@1` in state `terminated`.
- **Breaking.** Service integrations use `mako_service::CloudEvent`, with typed RFC 3339 time and optional typed extensions. makod maps engine outcomes to wire types. The `mako-markt` envelope, `ErpEventType::cloud_event_type` and GaBi catalogue re-exports are removed. Use `mako_markt::domain::invoice_receipt_pid` and `mako_events::gabi`. marktd requires CloudEvents 1.0 and matching event and signed delivery IDs.
- **Breaking.** Each manual VPP dispatch requires a distinct, nonempty `tx_id`. Concurrent requests can settle it once. Automatic settlement requires the actual power and bounded execution window. Eligible dispatches received with automatic billing disabled remain available for manual settlement.
- **Breaking.** `BillingPosition::debit` and `credit` return a `Result`. Rating refuses a quantity–price product that cannot be represented exactly. Exhaustive matches on `energy_billing::EngineError` must handle `RatingInput` and `UnrepresentableCharge`.
- **Breaking.** `mako-service` exposes `jsonwebtoken` 12 types in its OIDC API. The workspace locks `curve25519-dalek` 5.1.0 to address RUSTSEC-2026-0620.
- **Breaking.** accountingd uses doubleentry 0.10 and requires ledger schema `doubleentry/3`. An incompatible header stops startup and leaves the journal intact.
- **Breaking.** `Invoice::to_en16931` takes an `&en16931::Profile`. Use `en16931::profiles::{EN16931, XRECHNUNG}` for the profile and its BT-24 identifier. The workspace uses billing 0.17 and en16931 0.11.
- **Breaking.** Metering APIs use `metering` 0.29 and `meterstore` 0.21. MaBiS interval boundaries use `metering::jiff::Timestamp`. edmd uses the allocator’s checked window totals for both sharing endpoints. netzbilanzd refuses malformed source slots before aggregating a series.
- The browser validator frees WebAssembly buffers by their exact byte length. Ordinary Rust libraries now forbid unsafe code.
- Direct SHA-2 and XML dependencies use `sha2` 0.11 and `quick-xml` 0.42.
- **Breaking.** vertragd requires a CloudEvent source and an ID of up to 256 characters on both inbound webhooks. It accepts a quotation and all its site contracts atomically. A failed site returns an error and the sender can retry the whole quotation.
- vertragd publishes operator-created contracts as `de.mako.vertrag.erstellt` with the shared product lifecycle schema. Replaying the ERP contract reference emits it once.
- **Breaking.** Energy rating returns unrounded domain positions. billingd publishes `rated-charge@1` with signed quantities, exemption evidence and correction references. Preview and stored records expose the same charges.
- **Breaking.** Electricity reverse charge requires dated issuer and recipient evidence. Missing or expired coverage returns HTTP 422 and names each affected party. An unreadable electricity contract stops calculation with HTTP 502.

## [0.48.0] — 2026-11-29

### Breaking changes

- **Inbound validation.** makod stops coded AHB and format violations before workflow dispatch and atomically persists one APERAK and delivery deadline per AS4 member from its original receipt time. ESA Werteanfragen and MSB Angebote require `contact` and `contact_comm`. MaBiS corrections preserve the time-series version and can name the original `referenz_vorgangsnummer`. A clean assessment completes locally.
- **EDIFACT.** Outbound validation requires an applied AHB column, sequential positions and the applicable PRICAT article. Validation JSON exposes `sendable`. Use `makotest validate --for-sending` to enforce it in scripts. Certificate issuer and subject names are free text. REQOTE and UTILMD refuse names that cannot fit in five text components. UTILMD checks DIN 43863-5 device numbers in gateway and Steuerbox references.
- **AHB conditions.** `Voraussetzung::ElementValue` carries a qualified segment pattern instead of a bare tag. PARTIN selects the tax-reference package using the country of the selected party. APERAK validation and expected-PID checks use the BGM document type. Textual PIDs require five ASCII digits, and JSON PIDs must be in range.
- **Profile provenance.** Register consultation PDFs with `mig_sha256` and `ahb_sha256`. Candidate manifests must match both source filenames and digests. Imports verify the PDF bytes, record the pinned Poppler version and emit deterministic JSON. `import-profiles --check --candidate <type>/<fv>` compares all three generated files byte for byte.
- **Formatwechsel.** CSV exports use typed coverage and finding rows. JSON adds `affected_messages`. In `edi-energy`, use `InterchangeMessage::pid_for(profile)` and read comparison payloads from `details`.
- **Webhook integrations.** `mako-service` uses `standardwebhooks` for UTF-8 payloads. Signing is fallible. Use `verify_request` for HTTP and `verify_retained_record` for Kafka. Empty and malformed signing keys fail validation.
- **AS4.** makod uses `asx` 0.21 and scopes duplicate detection to the recipient. It records signed receipts per delivery leg. Routed deadlines use the first accepted receipt’s millisecond wire timestamp.
- **Metering and billing.** edmd uses `metering` 0.27 and `meterstore` 0.19.1. Use quantities that fit five decimal places. Split mixed-tier batches at the returned watermark. Gas volume needs both positive conversion factors. Sharing invoices require billable readings for every quarter, including zero allocations.
- **Meter corrections and replay.** Omit `tenant` from correction bodies. edmd uses the authorized tenant. Replay checks include quality, unit and span. Ingest after erasure returns `422 reading_refused` with `subject_suppressed` when suppression is enabled.
- **Strom and Gas supplier changes.** Link notices to their originating Anmeldung and original message references. A held 55037 waits for the applicant’s signed receipt. A confirmed Gas change commits the 44002 and 44037 together. An unresolved Gastag or missing conversion evidence goes to operator review.
- **WiM Geräteübernahme.** Orders are keyed by their parties and document number. PID 17001 carries the offer reference and ordered positions. PID 17009 carries the Messlokation and device references. The completed transfer records the confirmed device separately.
- **WiM and Fristen.** Ersteinbau commands carry the business date, addressed MP-IDs and original BGM/CNI references. Only the addressed wMSB owes a 21029 answer. Earliest-Lieferbeginn and invoice date helpers return optional dates at the calendar boundary. A late request reports the first admissible date when one exists.
- **Supply, events and invoices.** marktd records displaced assignments as `Abgeloest` with an inclusive end date. Confirmation events identify the originating process in the subject. processd requires the original occurrence time. PID 31009 needs a configured payer role and the invoice’s own Zahlungsziel.
- **Desk gateway.** Configure `DESK_OIDC_ISSUER_URL`, `DESK_OIDC_CLIENT_ID` and `DESK_OIDC_CLIENT_SECRET_FILE`. Expired sessions receive HTTP 401.

### Other changes

- Outbound profile checks use the process edition when the UNH release code is shared. UTILMD compares the actual assigned MSB for [403]/[404].
- MIG imports retain wrapped examples and their spaces. AHB imports preserve condition text across repeated table headers and wrapped EDIFACT codes. Profile checks verify closed-list codes, data-element occurrences and PID columns independently.
- The browser validator checks plain text, files and shared links locally within a 2 MiB decoded limit. It shows sendability for the whole interchange and links findings to the affected field. `cargo xtask profile-diff --interchange` compares a local file under two profiles.
- Desk worklists support resumable pages and links to the exact process or Klärfall. Freigaben shows pending command deliveries, and supplier assignments show their effective dates.
- Krafka 0.32.1 drains buffered Kafka fetches across polls. Identical edmd push retries preserve delivery order, conversion evidence and notifications. The Python and Node webhook examples commit each event with its deduplication record.
- REQOTE 35003 requires both endpoints on an SMGW delivery target. The MSB receives the complete target and thresholds from the selected product line.
- WiM device changes use the NB-confirmed date and verify the final assignment. A Werteanfrage requires DTM+76 and an Abbestellung requires DTM+203. Invoice rechecks retain the market receipt time.
- Crate and Python uploads require the published API compatibility check. The documentation build verifies the search assets before indexing them.

## [0.47.0] — 2026-11-25

### Added

- The Lieferant Desk shows the cause, owner, Frist and corrective action for a Klärfall. Its billing watch shows discovery coverage, the next run and whether an issued invoice reached its delivery channel. Operators can resume a missed range.
- A Strom Netzbetreiber can compare captured replies in an isolated Desk, REST or MCP view. Named resolvers record a decision against a specific review generation. The ESA reference compares invoice positions and the REMADV verdict.
- `makotest shadow reconcile` checks a closed journal against the mirror inventory. `shadow rehearse` checks an expected reply and can retain a private makod workspace across restarts. Both expose unassessed input.
- `just recovery-drill` restores a supplier invoice, its credit and a pending delivery into fresh stores. It checks the recipient’s independent receipt before resuming.
- `mako-conformance --acceptance` reports whether a vertragd replacement trial passed, failed or was incomplete, with a fingerprint and the first blocker.

### Changed

- **Breaking.** Invoice events carry the deployment tenant in `source` and the issuer in `data.lf_mp_id`. accountingd requires both, a nonblank event ID and an account reference before booking. Invalid amounts and deductions return 422. A zero-gross invoice can settle advances.
- **Breaking.** Billing watch reads require the tenant’s LF role. The feed reports its inclusive discovery range, refusals and issuer-scoped periods. Scheduled settlement deducts the issuing supplier’s paid advances. The billing schema changes in place.
- Standard Webhooks senders and receivers derive the same signing key from an issued secret. The signed relay retains its configured bearer credential. Replay wakes the delivery worker when the pending row commits.
- The candidate-format preview counts truncated interchanges as unread. Its API distinguishes unread files from messages without a binding profile.
- vertragd publishes schemas for all 22 contract events. The HTTP catalogue links each documented operation to its response schemas.

### Fixed

- Meter readings, corrections and Ersatzwerte share the same microsecond interval key in PostgreSQL and Iceberg. A timestamp with finer precision can no longer leave a faulty value in place or detach a correction from its audit record.
- The acceptance kit recognizes the signed webhook test for its own endpoint when ordinary contract events arrive first.
- Local makod checks, migrations and daemon startup lock the writer directory before opening SlateDB.
- Historical billing resolves the price, § 14a module and recipient for the issuing supplier and period. Incomplete or overlapping assignments refuse calculation. A price-change notice uses its own contract’s customer.
- Concurrent Sperrauftrag sweeps claim an overdue order once. A committed cancellation prevents a stale overdue notice.
- Unfamiliar Desk statuses are localized. Concurrent browser checks serve separate builds, and long landing-page commands fit narrow screens.
- The validator parity check honors the Cargo target directory. macOS wheels retain a loadable Python extension. Webhook and policy integration tests release their PostgreSQL containers. AS4 duplicate detection has a deterministic test at the exact claim deadline.
- The utility guide identifies registered GS1 GLNs for both Sparten. The landing page and PRICAT reference describe the implemented profiles and builder. Profile tests identify the binding date under test.

## [0.46.0] — 2026-11-22

### Added

- **A process records the Marktrolle it acts in.** makod stamps it at the spawn — the role of the command, or of the own MP-ID an inbound message is addressed to — `get_process` and `get_process_history` name it, and Cedar decides process reads on `context.rolle`, so a person who holds LF reads the LF's side of a `gpke-eog` and not the NB's (§ 6a Abs. 1 EnWG). The Desk heads a Verlauf „als Lieferant".
- **A message between two own Marktrollen is marked.** `get_process_history` sets `intern` on a message whose sender and receiver are both own MP-IDs — the NB's invoice to its own LF — and the Desk shows it „im Haus".
- **An EEG payout names the Anlagenbetreiber's address.** einsd records the Zahlungsempfänger's structured address on the Einspeiser (`zahlungsempfaenger_anschrift`; an incomplete one is `422 incomplete_postal_address`, an unknown country `422 invalid_country_code`), its receipt events carry it, and accountingd writes it as the pain.001's `Cdtr/PstlAdr`, snapshotted with the receipt and erased with the account.
- **The Desk offers the Rollen a person holds.** In the demo sign-in the Rolle switcher narrows to the persona's `mako_roles`; elsewhere every Rolle stays on offer and the services' Cedar answer decides.

### Changed

- **Breaking — marktd: the grundzuständige MSB of a grid has a validity.** `PUT /api/v1/netzbetreiber/{nb}/grundzustaendiger-msb` takes `valid_from` and ends the link before it that day, as a transfer of the Grundzuständigkeit does (§§ 41, 43 MsbG); `GET ?at=` answers the link in force that day, and productd prices an offer's Messstellenbetrieb by the link on its Lieferbeginn.
- **Breaking — accountingd:** `PUT /api/v1/accounts/{malo_id}` takes `?mp_id=` like the other routes that serve every account, so an EEG plant's master data can be written under the NB's code; vertragd sends it. An account route refuses a query key it does not take instead of ignoring it.
- **Breaking — accountingd: an EEG payout is the Netzbetreiber's.** § 19 Abs. 1 EEG 2023 gives the Anlagenbetreiber its claim „gegen den Netzbetreiber", for the Marktprämie as for the Einspeisevergütung, so the plant's Kontokorrent is kept under the new `[eeg] nb_mp_id`, not the Lieferant's code, and the pain.001 pays as `[eeg] debtor_name` (and `[eeg.debtor_address]`), never as the supplier's `creditor_name`. Without them an EEG receipt answers `503 eeg_nb_not_configured` and a payout run `503 eeg_debtor_not_configured`. `accounts.lf_mp_id` and `unmatched_payments.lf_mp_id` are `mp_id` — the own role's MP-ID an account is kept under — and the routes serving both kinds of account take `?mp_id=`, as a manual booking (`POST …/buchen`, MCP `post_manual_booking`) takes `mp_id` in its body.
- **Breaking — mako-engine:** `ProcessIdentity` and `Process` carry an optional `rolle`; `EventEnvelope` and `NewEvent` carry `intern`, set by `RunOptions::intern`.
- **Breaking — makod:** an invoice's two sides run under two keys — `rechnung-steller:` for the process that sent it, `rechnung-empfaenger:` for the one that received it — and an MCP lookup by the document number lists both.

### Removed

- **accountingd no longer books `de.mako.invoic.receipt.settled`.** The event is the Lieferant's settlement of an invoice it received — a payable to the NB — and the branch credited it to the end customer's account; invoicd's event carries neither a MaLo nor an amount, so it never booked.

### Fixed

- **makod: an invoice to the own LF opens the LF's process.** Both sides were keyed by the bare document number, so on a deployment that is NB and LF the delivered Netznutzungsrechnung resumed the NB's invoicer process instead of opening the payer's.
- **accountingd: a confirmed EEG payout and a Rückzahlung reach the plant's account.** Both were posted to a Kontokorrent keyed by the tenant, apart from the one the receipt credited, so wherever the tenant is not the Lieferant's code — the demo's since 0.45.0 — the plant's account kept money already paid as still owed. A manual booking reached the same stray account; it now goes to the account of its role, an `EEG_*` entry the NB's and every other the Lieferant's (`ledger::buchungskonto`).
- **accountingd: the Jahresabschluss leaves EEG plants alone.** It settled every account, so a plant's unpaid EEG credit became an Erstattung — paid out by pain.001 beside the EEG payout where the plant's account carried an IBAN, carried forward as a supply Guthaben where it did not.

## [0.45.0] — 2026-11-21

### Added

- **`mako-messkonzept`**, a new library crate: the Messkonzept of a Netzanschluss. From the household and its devices it gives the Lokationen each bundle must hold, each with the source requiring it (a § 14a Modul-2 device its own Marktlokation, BK8-22/010-A Tenor 2 a)); the decisions that shape the metering — § 14a Modul 1 or 2, Über- or Volleinspeisung with the § 48 Abs. 2a EEG 2023 date, the iMSys duty and cap (conditional where only a plant above 7 kW triggers it, § 29 Abs. 1 Nr. 2 b MsbG), a further household — with GGV and Mieterstrom offered only beside the building's PV — priced through `grid-billing` and `eeg-billing` and left open where an input is missing; what an extension adds and removes; and the BDEW Codeliste structures and the Netzbetreiber's own catalogue concepts that hold a bundle. It derives no layout from devices: a concept is named only from the operator's catalogue.
- **Four calculators**, each its own page under `/rechner/`, answering from the crates the settlement uses: what an intelligentes Messsystem may cost per year (§ 30 MsbG, `grid-billing`), what a PV system earns per kWh and until when (EEG 2023 with the degression and the § 53 deduction, `eeg-billing`), the Umlagen and the Stromsteuer in a kWh in 2026 against 2027 with their publications, and § 14a Modul 1 against Modul 2 with the consumption at which Modul 2 pays more. A **Tools** page (`/tools/`, `/de/werkzeuge/`) gathers them with the validator and replaces the „Validator" entry in the navigation.

- **The Berechnungsformel's Fristen and its answer.** `mako_fristen` catalogues the NB's 25001 by the 3. WT after its Anlass and the MSB's 25010 answer in 5 WT, silence being Zustimmung (WiM Strom Teil 2 Kap. 2.3.2), and the 2-WT Rückmeldung on a 55173/55175 Lokationsbündel change; `edi-energy`'s UTILTS builder writes the 25010 (`UtiltsVorgang::antwort`, `antwort_freitext`), and makotest's `build_utilts` answers it.
- **The NB sends the Berechnungsformel edmd computes with.** edmd serves a virtual Marktlokation's formula as UTILTS Bestandteile (`GET /api/v1/virtual/{id}/berechnungsformel`); makod's `gpke.berechnungsformel.senden` renders it as a 25001, holds it to its AHB, and the new workflow `gpke-berechnungsformel` reads the MSB's 25010 through `E_0218` — now catalogued in `mako-pruefung` — with 5 WT of silence as Zustimmung (WiM Strom Teil 2 Kap. 2.3.2). makod renders UTILTS and the pre-send gate checks it.
- **The NB sends its own change of the Lokationsbündelstruktur.** makod's `gpke.lokationsbuendel.aendern` builds a UTILMD 55173 (to the MSB) or 55175 (to the LF) from the bündel marktd holds on the Gültigkeitstag — every object as `SG5 LOC` of the Verwendungszeitraum, the structure in `SEQ+Z78 RFF+Z31`, one `SEQ+Z58` with its `RFF+Z33` Objektcode per object — checks it against its AHB before sending, and refuses a missing Objektcode by name. `edi-energy`'s UTILMD builder writes a Zeitraum-ID on `LOC` (`location_im_zeitraum`) and `SEQ` (`stammdaten_im_zeitraum`).
- **The grundzuständige Messstellenbetreiber of a grid.** marktd records which gMSB serves a Netzbetreiber's grid (`GET|PUT /api/v1/netzbetreiber/{nb_mp_id}/grundzustaendiger-msb`, § 2 Nr. 4 MsbG), and productd prices an offer's Messstellenbetrieb from that gMSB's Preisblatt; without the link the offer names it as missing instead of reading the NB's code.
- **einsd: `[policy] sect21c_ohne_zuordnung`** — the Veräußerungsform of a plant registered without one: `angabe_verlangen` (default) refuses it with `veraeusserungsform_missing`, `einspeiseverguetung` registers the Einspeisevergütung, `unentgeltliche_abnahme` applies § 21c Abs. 1 Satz 3 EEG 2023 below 200 kW. The new settlement model `UNENTGELTLICHE_ABNAHME` settles the § 21 Abs. 1 Satz 1 Nr. 2 claim at zero.

### Changed

- **Breaking — one MP-ID per Marktrolle.** makod refuses a `[[party]]` that names two Marktrollen („Marktteilnehmer benötigen für jede Marktrolle Marktfunktion im Strom- bzw. Gasmarkt eine gesonderte Codenummer", Allgemeine Festlegungen 6.1d Kap. 2.13); a sub-qualifier still names its role (`VNB` beside `NB`). The setup interview refuses a second Rolle under the same MP-ID. The demo Stadtwerk acts under six codes: NB 9900357000004, LF 9900357000028, MSB 9900357000035, and their Gas twins under 98….
- **Breaking — the tenant is no MP-ID.** makod reads `[deployment] tenant` (required) instead of deriving its tenant from the primary `[[party]]`; `primary` now only names the MP-ID a CONTRL answers under for an interchange addressed to none of the own codes. The setup interview asks for the tenant and makod reports it (`deployment.tenant`). The demo's tenant is `stadtwerke-musterstadt`.
- **Breaking — processd:** `[identity] own_mp_id` is replaced by `nb_mp_ids`, `lf_mp_ids` and `msb_mp_ids`, each module answering only under its own role's codes; `tenant` is required. The own `lf_mp_ids` count as affiliated Lieferanten beside `verbundene_lieferanten`.
- **Breaking — no service reads the tenant as an MP-ID or a name.** accountingd, productd and portald require their Lieferant's `lf_mp_id`; billingd requires `seller_name` (§ 14 Abs. 4 Nr. 1 UStG) and fills BT-34 only from an explicit `seller_gln`; accountingd refuses a SEPA file, a refund or a Mahnung without `creditor_name` (`503 creditor_name_not_configured`); productd refuses a catalogue write for another Lieferant (`403 foreign_catalogue`); invoicd refuses an INVOIC event without its receiver, which `mako-invoic` now carries; marktd takes the NB of a process event from the event, the supply record or the grid record, and skips the NB-writing step rather than record the tenant.
- **Breaking — mako-engine:** `TenantId::from_party_id` is `TenantId::from_tenant`; the derived ids are unchanged.
- **Breaking — makod commands:** each command sends under the MP-ID of the role it acts in. `gpke.geschaeftsdatenanfrage.anfragen`, `gpke.datenabruf.anfordern` and `wim.preisanfrage.anfragen` take an optional `anfragender` for a deployment that holds several asking roles, and refuse without it when the choice is ambiguous.
- **Breaking — makod:** an inbound UTILTS 25010 resumes the NB's `gpke-berechnungsformel` by its `RFF+TN` instead of opening a `gpke-utilts` record.
- **Breaking — mako-gpke / mako-engine:** `StammdatenCommand::SendAenderung` carries the `stammdaten` it sends and refuses a 55173/55175 without its `SEQ+Z78`; `StammdatenLokation` and `StammdatenBlock` carry an optional `zeitraum_id`.
- **Breaking — einsd:** a plant registered without `settlement_model` is no longer paid the Einspeisevergütung by default; `[policy] sect21c_ohne_zuordnung` decides, and its default refuses the registration.

### Fixed

- **No message goes out under another Marktrolle's code.** makod's renderers and its ORDERS sender table fell back to the primary MP-ID when a payload named no sender; a multi-party deployment now refuses such a message (`MissingField sender`) and only a single-party deployment's one MP-ID stands in. mako-wim's INSRPT names its sender, and an ORDCHG 39000 carries its Sparte so the LF of that Sparte sends it. The guard `check-tenant-not-mp-id` refuses a fallback that lets the tenant or the primary `[[party]]` stand in for an MP-ID, a sender or a seller.
- **processd answers Gas.** Its single `own_mp_id` was the Strom NB's, so every Anmeldung addressed to the Gas NB was skipped as misdirected.
- **edmd:** a manual reading records the reading's operator, not the tenant, as `operator_id`.
- **eeg-billing:** `aw_ct_bei_inbetriebnahme` answers no statutory value for a Freiflächenanlage above 1 MW; its payment comes from a tender (§ 22 Abs. 3 EEG 2023).
- **eeg-billing / einsd: § 9 Abs. 2 no longer asks the 60 % cap of a plant commissioned from 01.01.2023 to 24.02.2025** (§ 100 Abs. 3b EEG 2023), so einsd's § 52 Abs. 1 Nr. 1 Pflichtzahlung of 10 EUR/kW a month is no longer charged to those plants. Breaking: `Sect9Anlage` carries the `inbetriebnahme`.
- **mako-fristen:** the Angebot on a REQOTE 35005 is due in **5 Werktage** (BDEW-AWH Änderung der Technik an Lokationen V1.1 Kap. 2.1.2 Nr. 2), not the 10 of the Beauftragung; the Scheitern after an AWH Bestellung counts from the last day of the Umsetzungszeitraum (`wim.scheitern-aenderung-technik.awh`).
- **Wrong sources and labels:** PID 25010 is the MSB's Antwort auf Berechnungsformel, 55607 belongs to GPKE Teil 2 Kap. 2.4.2, the Neuanlage answer is due at 00:00 of the 61. WT, and einsd's schema comments state the 1 MW wind tender threshold and the Steckersolar limits of § 8 Abs. 5a EEG 2023.

## [0.44.0] — 2026-11-21

### Added

- **A message travels the landing page.** „What happens to a message" is no longer a diagram: send a sample or your own file through it, and each stage shows what mako computes for it — the validation, the workflow makod routes the PID to, the process's own Antwortfrist with its source and Entscheidungsbaum, and the APERAK the rule demands. The German landing page carries the section too. The validator module loads on the first click only.
- **The validator shows where a message goes and by when**: the workflow makod routes it to (read from the PID reference, which a guard holds to the router), the process's Antwortfrist from `mako-fristen`, and the APERAK that APERAK AHB 1.1 demands — Anerkennung, Verarbeitbarkeitsfehler, or none for Gas.
- **Three tools beside the validator**, each its own page: an [Antwortcode lookup](https://hupe1980.github.io/mako/validator/codes/) that reads a code in the Entscheidungsbaum publishing it (`mako-pruefung`), a [Fristenrechner](https://hupe1980.github.io/mako/validator/fristen/) for every answer obligation `mako-fristen` knows, and an [ID check](https://hupe1980.github.io/mako/validator/ids/) for MaLo-IDs, Marktpartner-IDs (BDEW, DVGW, GLN), EICs and MeLo-IDs that shows the right check digit for a wrong one.
- **mako can be the Einsatzverantwortliche of Redispatch 2.0.** Declaring `eiv-strom` sends the plan, the Nichtbeanspruchbarkeit, the Stammdaten and the Kostenblatt to the Data Provider, each validated through `redispatch-xml` and tracked to its acknowledgement; a negative or missing one opens a Klärfall. An activation waits until a person releases the Rückmeldung zur Umsetzbarkeit (`redispatch.eiv.abruf.freigeben`), and an `eiv-strom` deployment without `[redispatch_eiv] abruf_antwortfenster_minuten` does not start.
- **An answering Marktgebietsverantwortlicher in makotest.** `MgvSim` (fixture `mgv_sim`) receives the aggregierte MMM-Rechnung INVOIC 31007/31008 and answers it the way the Gas AHBs do: a CONTRL every time, an APERAK only on a Verarbeitbarkeitsfehler, and a REMADV 33001 Zahlungsavis or 33002 Abweisung with its `G_0080` code; `reject_next` triggers the refusal.
- **Sister projects:** the README, every page's footer and the two pages where they meet mako link [emob](https://hupe1980.github.io/emob/) (charging operations) and [hems](https://hupe1980.github.io/hems/) (home energy management).

### Changed

- **Breaking: the Redispatch XML ingest routes by the receiver's role.** A document addressed to the EIV (`A27`) no longer reaches the Netzbetreiber workflows; a deployment without `eiv-strom` dead-letters it. `[[party]] roles = ["EIV"]` needs `eiv-strom`.

### Fixed

- **makotest:** `build_remadv` writes `BGM+481` on a 33001 Zahlungsavis, and `validate_edifact` reads an interchange that opens with `UNA` as an interchange.

## [0.43.0] — 2026-11-21

### Added

- **The EDIFACT validator** (`/validator/`, `/de/validator/`): paste, drop or link a market message and the page checks it in the browser with the validator makod runs — every segment named by its MIG, every finding on its line with the AHB conditions it names, the CONTRL and APERAK due times from `mako-fristen`. Nothing leaves the tab. `tools/mako-wasm` is the module; `just wasm` builds it and holds it to the native build's answers and a 1.5 MB gzip budget.

### Changed

- **The justfile is grouped**: `just --list` shows each recipe under its section with a one-line summary, and three guards' descriptions that had drifted onto their neighbours are back in place. `build-xtask` is gone (`cargo xtask` builds itself); `just site-serve` serves the site locally.
- **`check-mermaid` parses the README's and CONTRIBUTING's diagrams too**; the README's architecture diagram shows the Desk, sales front ends and the browser validator.

## [0.42.0] — 2026-11-20

### Added

- **The conformance kit.** `just conformance <service> <url>` checks a service — mako's own or a replacement — against the contract its reference publishes. REST: refusals, documented statuses, bodies valid against the OpenAPI document. Events: the kit registers its own endpoint, then checks signatures, CloudEvents envelopes and `data` against the published schema, and that inbound routes refuse unsigned events. MCP: the snapshot's tools and the refused principal. A vertragd suite ships first; `just test-conformance-db` holds it against vertragd itself.
- **A front end's own price is the contract's.** `POST /api/v1/products/{lf}/endkunden-angebote` takes `vertriebspreis`: the net Arbeits- and Grundpreis a shop or CRM sold, on a published basis product. The offer prices every regulated line from its source as before. The price is stored as a contract price (status `VERTRAG`, code `<basis>~<hash>`) in the offer's transaction, so the order cites it and billingd bills it unchanged. With `angezeigt`, what the customer saw is checked against mako's computation at its own precision (`422 angezeigt_abweichend`, each line with both values). `referenz` is echoed as `vertriebsreferenz`. A contract price is never listed, never in the § 41c feed, refused in a B2B Angebot, and a `PUT` can only append a later version (the Preisanpassung).
- **`GET /api/v1/partners?name=`** in marktd: every typed word must begin a word of the partner's name; case, umlauts and legal forms are ignored. A front end shows the candidates and the customer picks one; mako never resolves a name to an MP-ID on its own.
- **`de.mako.vertrag.kuendigung-neulieferant.eingegangen`**: a new supplier's 55016 / 44016 for a running component is announced with the supplier and the date, weeks before the Netzbetreiber's 55037. The contract does not change.

### Changed

- **`check-known-wrong` enforces two more AGENTS.md known-wrong rows**: the Energy Sharing row and the new AgNes component row, so a symbol, config key or sentence carrying either claim fails the gate.

## [0.41.0] — 2026-11-20

### Added

- **The § 14a module with the order.** `POST /api/v1/bestellungen` and `POST /api/v1/kunden/{id}/vertraege` take `sect14a.module` per Strom component and record it from the Lieferbeginn. Only Modul 1, Modul 2, or Modul 1 with 3 pass (`422 sect14a_kombination_unzulaessig`); nothing goes on the wire.
- **The Kündigung beim Vorversorger.** An order or a contract takes `vorversorger` (MP-ID, customer number, Vollmacht date and reference) and `kuendigung_beim_vorversorger.zum`. vertragd sends the 55016 / 44016 through processd's new `POST /api/v1/kuendigung[-gas]` and holds the Anmeldung until the answer. The Antwortcode decides: no contract left sends it, Vertragsbindung follows `[policy] nach_kuendigungsablehnung` (`halten` by default, or `anmelden`), and every other refusal holds it. A held Anmeldung is released or withdrawn at `…/kuendigung-vorversorger/freigeben` / `…/zurueckziehen`. The answer is announced as `de.mako.vertrag.kuendigung-vorversorger.bestaetigt` / `…abgelehnt`.
- **The loss to another supplier.** The Netzbetreiber's 55037 / 44037 sets the Lieferende of the component it serves to the Zuordnungsende, orders the Schlussablesung and announces `de.mako.vertrag.zuordnung.beendet` (`wechsel` on `E03`). makod now carries the Meldung's `DTM+93` as `process_date`.
- **An Ersatzversorgung becomes a contract.** An accepted 55013 opens it for three months, with no Anmeldung, priced on the new `ersatzversorgung_produkt` and named by the NB's `NAD+Z67`. Every Ersatzversorgung contract announces `de.mako.vertrag.ersatzversorgung.begonnen`.
- **`GET /api/v1/lieferbeginn/fruehestens`** answers the earliest Lieferbeginn of an order placed today, with each bound. The order route now refuses a date before the Anmeldung's lead time too; it and processd compute it with `mako_fristen::vorlauf::fruehester_lieferbeginn`.

### Changed

- **Breaking for `mako-gpke` / `mako-geli-gas`:** `ZuordnungsmeldungCommand::Empfangen` carries `process_date`; `EogCommand::ReceiveAnmeldung` and `EogData` carry `kunde_name`.
- **An Ersatzversorgung contract sends no Anmeldung**, whichever route created it: the Netzbetreiber assigned it.
- **sepa 0.10.** accountingd stamps `CreDtTm` explicitly. An IBAN in a debug log line is masked.

### Fixed

- **A process outcome finds its component.** makod names the process in the CloudEvent `subject`, and vertragd read only `data.process_id`, so an Anmeldung's answer relayed by marktd matched nothing. The demo now subscribes vertragd to makod's process events.

## [0.40.0] — 2026-11-20

### Fixed

- **A Werteanfrage names the caller's Ansprechpartner.** `esa.werteanfrage.stellen` dropped `contact` / `contact_comm`, so the REQOTE 35003 carried the deployment's placeholder in `SG14 CTA+IC` / `COM`. Both now reach the wire; one without the other is `422`. Breaking for `mako-wim`: `EsaWertebestellungCommand::SendWerteanfrage` carries `ansprechpartner`.

## [0.39.0] — 2026-11-20

### Added

- **Field work for any executing system.** The Sperrauftrag queue (processd) and the reading orders (edmd) take an `external_ref` — the workforce tool's or ERP's own order number, unique per tenant, set on creation or with `PUT …/{id}/external-ref`, found with `?external_ref=` and echoed on every event of the order. `de.mako.sperr.auftrag.faellig` announces once the day an order may be carried out, with Treffpunkt, dates and Arbeitszeit; `de.mako.messwert.reading.order.created` and `…completed` announce reading orders from every path. A failed Sperrversuch names its `responsible` party; `GET /api/v1/reading-orders/fail-reasons` serves the Ablesehindernis list with German labels.
- **What became of a contract, for whoever handed it over.** `de.mako.vertrag.lieferbeginn.bestaetigt` and `…abgelehnt` (with the Antwortcode and its Codeliste), one per component, carrying the `kunden_id` and the caller's `erp_contract_id` / `bestellreferenz`. `GET /api/v1/vertraege?erp_contract_id=` / `?bestellreferenz=` finds a contract in any status.
- **One Kunde for a returning customer.** `POST /api/v1/bestellungen` answers the `kunden_id`; an order carrying it as `kunde.kunden_id` concludes under that Kunde (`422 kunde_unbekannt` otherwise). The portfolio row carries `vertragsart`.
- **A published schema** for every `de.mako.sperr.*`, reading-order and `lieferbeginn` type.

### Changed

- **Breaking: every CloudEvent type is `de.mako.<domain>.<fact>`.** `de.vertrag.kuendigung` is `de.mako.vertrag.kuendigung`, and so for all fifteen domains; makod's own events moved to `de.mako.engine.*` (`de.mako.process.completed` is `de.mako.engine.process.completed`). Subscription patterns and schema URLs change with them.
- **A subscription pattern that matches no event type is refused** — `422 event_type_pattern_matches_nothing` on `POST`/`PUT /api/v1/webhooks/endpoints`, a blocking finding for a `[[subscriptions.endpoints]]` entry. An endpoint stored before the rename lists its dead patterns as `patterns_matching_nothing` and is logged at startup.
- **Breaking: a report or a cancel reaching a Sperrauftrag no longer pending answers `409 order_not_pending`** with `status` and `executed_at`, where it answered `404`. An execution reported after a withdrawal is kept: `202` with `conflict: "executed_after_cancel"` and `de.mako.sperr.ausfuehrung.nach-storno`; no IFTSTA is queued.

### Fixed

- **A refused Anmeldung keeps its Antwortcode.** vertragd read `erc_code`, where a process answer names `antwortcode` beside its `codeliste`.
- **An Entsperrauftrag is in the due list.** `?due=true` left out every order without a date — every Entsperrauftrag, owed „unverzüglich" (§ 41f Abs. 7 EnWG).
- **Every declared event type is on the event catalog page.** A type whose name rustfmt wrapped onto the next line was missing from the page and from its schema ratchet.

## [0.38.3] — 2026-11-18

### Fixed

- **An address with its Hausnummer in place validates.** The AHB lists a free-text data element that repeats inside one composite once — UTILMD AHB Strom 2.2 names C059 DE 3042 in one row, where the MIG S2.2 gives four positions and puts the Hausnummer in the third (`Eichelbergstr.::36:Musterortsteil`). The validator applied that row to the first position only and refused every further one as `…-3042-NOT-PERMITTED`, so a NAD street, a C058 line or a C080 name continued into the next position was rejected. Such a row now admits the composite's further positions while its operands keep binding the first; a column that lists the occurrences one by one, and a coded data element, are still held position by position (#12).

## [0.38.2] — 2026-11-18

### Fixed

- **Release images ship again.** The release workflow's Docker builder job runs for up to 90 minutes: on a hosted 4-core amd64 runner, compiling every dependency and linking 15 thin-LTO service binaries takes over an hour, so 0.38.0 and 0.38.1 published their crates but no images and no GitHub Release.

## [0.38.1] — 2026-11-18

### Fixed

- **Release images build within the builder job's timeout.** The Dockerfile built processd in a second `cargo build`, so every dependency whose feature set differed between the two invocations compiled twice in release mode, and the amd64 builder of 0.38.0 ran past its 60 minutes and shipped no images. The builder stage now compiles every service in one invocation over the package list `cargo chef cook` prepares, and `cargo xtask check-docker-build` refuses a second invocation or a cooked, built or copied list that differs from the others.
- **`just bump` moves the committed OpenAPI documents.** Each `services/<svc>/openapi.json` carries the crate version as `info.version`; the bump now rewrites it, republishes `site/static/api/` and regenerates the Desk's `stand.ts`, so a bump no longer leaves the tree red.

## [0.38.0] — 2026-11-17

### Added

- **Webhooks as a product.** `mako_service::subscriptions` gives every service that emits events endpoint management (`whsec_` secret shown once, rotation with an overlap of up to 168 h), a signed test delivery, a delivery log with replay of one delivery or a time window, and an event feed (`GET /api/v1/events`), with the SSRF check on the resolved address and partner scoping. marktd, vertragd, productd, invoicd, netzbilanzd, billingd, edmd and processd mount it; makod's process events reach subscribers through marktd. In-cluster receivers are config endpoints (`[[subscriptions.endpoints]]`).
- **API first.** Thirteen of fourteen services serve and commit an OpenAPI 3.1 document (`mako_service::openapi::{serve, assert_committed}`); each Desk and agent read is one function behind a documented `GET` and its MCP tool. The site publishes every document ([HTTP APIs](https://hupe1980.github.io/mako/docs/reference/api/)) and an event catalog with a schema per CloudEvent type. `mako_service::page` gives keyset pages.
- **Klärfälle that correct themselves.** processd proposes the correcting command where a Freigabe sends the answer and dispatches it in one step („korrigieren & senden") through the Freigabe path and makod's pre-send check; cases can be assigned and resolved with a reason and keep their history; every Freigabe opens an `operator_decision` case; a refusing answer opens a case from the Antwortcode the outbox carries.
- **Money.** accountingd keeps every bank line no account claims and assigns it in one transaction; a Schlussrechnung Guthaben becomes one payout item due by § 40c Abs. 3 EnWG, cancelled by a Storno; EEG payouts are typed for the Anlage page.
- **Agent evals.** agentd replays labelled cases without network and scores precision, recall, refusal correctness and injection twins (counterparty free text, e-mail, PDF); `cargo xtask check-eval-cases` keeps personal data out of cases. A refused proposal gets one follow-up run with the refusal.
- **Der nächste Formatwechsel als Diff.** A Konsultationsfassung loads at runtime as a candidate, never binding; makod reports which archived interchanges it would newly refuse (`GET /api/v1/format-candidates/{fv}/impact`).
- **Desk.** The Klärfall page, „Zahlungen" (unmatched payments with the proposed account, overdue credits), the Anlage page, „Zustellungen" (endpoints, deliveries, replay, test event); the English catalogue loads only when chosen.

### Changed

- **Breaking:** marktd's own fan-out is replaced by the shared module — `/api/v1/subscriptions*`, `/admin/fanout/*`, `/admin/events`, `manage-fanout` and its tables are gone, and no service registers itself with marktd any more; processd's read-model rebuild pages marktd's event feed and reaches back `[subscriptions] retention_days`.
- **Breaking:** `event_outbox` gains `seq`, `txid`, `ordering_key` and `fanned_out_at`; services with the module run no `OutboxWorker::new` — the configured ERP URL is the `default` endpoint.
- **Breaking:** typed REST answers: accountingd's EEG payouts (no IBAN, RFC 3339 instants), einsd's settlement status under a `CHECK`; `OutboxMessage` gains `antwort`; processd's `klaerfaelle` holds one open case per key with `korrektur` replacing `befehl`.
- processd's decisions honour `Idempotency-Key`; Klärfall dispatch needs `dispatch-case` and `decide-queue` in the Marktrolle owing the answer.
- A lapsed Antwortfrist no longer counts as a completion.

### Fixed

- The webhook verifiers printed in the ERP integration guide derive the key of a `whsec_` secret as Standard Webhooks does; the guard runs them against an issued secret.
- An unknown path at accountingd or marktd answers 404, not the MCP gate's 401/403.
- The seed's Offener Posten, held-invoice and EEG checks follow 0.37's typed answers and overlap constraint, so `just dev --ci` verifies again.
- The outbox and webhook-subscription workers `LISTEN` on a connection of their own instead of pinning one of the service pool's, so a `[database] pool_size` no larger than the number of listening workers no longer leaves every request and drain waiting out the acquire timeout.

### Security

- `cargo deny`: the unmaintained-crate advisories for chrono, chrono-tz (Arrow/DataFusion under meterstore) and humantime (object_store) are recorded with a VEX statement each; no CVE, and mako's own code uses `time`.

## [0.37.0] — 2026-11-17

### Added

- **Nothing left unbilled.** billingd issues the Schlussrechnung of an ended supply on its own, records every period it could not bill with its refusal code and § 40c Abs. 2 EnWG due date (`unbilled_periods`; an invoice closes it, a Storno re-opens it), and serves a per-Lieferant deadline summary. `mako_fristen::vorlauf::abrechnung_faellig` and `guthaben_faellig` compute the § 40c dates.
- **Rechnung nachrechnen.** `energy_billing::recompute` recomputes a stored invoice to the cent; billingd seals each invoice at issue (SHA-256 over RFC 8785) with a 128-bit verify token stored as its hash; portald serves the public page `GET /nachrechnen/{token}` (no sign-in, rate-limited, MaLo masked, `nachrechnen_anrede`); outputd prints the link and a QR code on the letter.
- **Who acted.** Every event names its actor — the system, a person, or a person approving a rule's or an agent's proposal, unchanged or changed; processd reports the share of ended processes per PID that ran with no human touch (`eingriff`, metric `mako_process_beendet_total{pid,eingriff}`).
- **Klärfälle.** processd opens one case per APERAK rejection, dead letter, refusing answer or lapsed Antwortfrist, keyed per partner and message, with cause, action and due date (`GET /api/v1/klaerfaelle`, MCP `list_klaerfaelle`).
- **Gegenpartei-Akte.** Per counterparty and role, the answers it owed against their Frist — on time, late, unanswered, refusals with the BDEW wording — with every process behind each figure and a CSV export (`/api/v1/counterparties`, MCP `get_counterparty_record`, `list_counterparties`).
- **Agents through the verifier.** agentd holds every Freigabe proposal against processd's `rehearse_decision` and makod's `rehearse_command` and stores the Prüfvermerk with its body hash; processd runs makod's pre-send check on every decision itself, so nothing the gate has not passed is approved unchanged, with agentd on or off. makod rehearses every Freigabe answer.
- **API first.** marktd, edmd, einsd and accountingd serve and commit an OpenAPI 3.1 document (`utoipa-axum`); each of their Desk reads is one function behind a documented `GET` and the MCP tool of the same name, under one Cedar action. New reads: marktd `get_lokationsbuendel` and the Lokationsbündelstrukturen, edmd `get_coverage` (one state per Berlin day, Gastag for Gas).
- **Desk.** The Prozess page (step bar, one decision, Nachweise as a ticked chain, a „Stand" slider); the Arbeitsvorrat on Heute; Klärfälle, offene Abrechnungen and fällige Mahnungen as Heute sources; the Lokation page (Versorgung, Messkonzept from the Lokationsbündel, a Messwerte ribbon and the Lastgang, the Konto); Nachrechnen; the Gegenparteien; the „Ohne Eingriff" and overdue-billing tiles; each Verlauf entry names who acted. The Desk reads the REST API through a client generated from the committed documents (`openapi-fetch`).
- **Desk guards.** One accent colour with AA contrast (`tokens.test.ts`), no `Number(` outside `src/format/`, no raw HTML sink, a 250 KB initial bundle budget, an ARIA snapshot per route (`just desk-aria`), the decision bar following the Prüfvermerk, no decision while a service is in drift.
- `THREAT_MODEL.md`: trust boundaries, assets and 48 threats (STRIDE, OWASP LLM and Agentic 2026), each with its control and the test or guard that proves it.
- `cargo xtask lead-time` measures how early each profile landed before it was binding; `sync-regulatories` detects a reissued BDEW document.
- FV 2027-04: ActivationDocument AWT 1.1g and the Regelungen zum Übertragungsweg 1.11 are mirrored and checked — AWT 1.1g changes no verdict, Übertragungsweg 1.11 binds no surface mako runs.

### Changed

- **Breaking:** `EventEnvelope::akteur` is required; `RunOptions::by(akteur)` or `RunOptions::system()` replaces `RunOptions::new()`; ERP notifications carry `makoakteur`; the Idempotency-Key fingerprint includes the actor.
- **Breaking:** makod attributes a command to its caller; only a principal granted `ActOnBehalf` (`[authz] act_on_behalf`) may relay a person's approval in `Mako-Akteur`, anything else is `403 actor_not_permitted`; makod refuses to boot on a grant to an unnamed principal. The demo gives each relaying service its own key.
- **Breaking:** processd refuses a decision that is not `application/json` (`415 json_required`) and a stale rendering (`412 stale_body`); a refused or unchecked body is `422 pruefung_abgelehnt` / `422 nicht_geprueft`.
- **Breaking:** vertragd's billing candidates include a supply ended in the last twelve weeks; billingd's schema gains the seal, token, due-date columns, an overlap constraint and immutability triggers (edited in place).
- **Breaking:** the shared reads answer typed objects: einsd's expiring and settlements, accountingd's dunning and offene-posten lists; `/offene-posten` returns no IBAN or address and needs `read-books`; accountingd payment matching is `POST /api/v1/payments/match` with a JSON body.
- **Breaking:** `desk/deploy/gateway.yaml` forwards only each service's `/mcp`, its OpenAPI document and the routes the Desk calls — no `/admin`, `/metrics` or `/health`.
- **Breaking:** `cargo xtask import-pid-overview` reads the binding PDF, not the .xlsx; `pid-overview.json` is the Lesefassung of 12.08.2026 (483 of 483 imported).
- mako-service labels HTTP metrics and request spans by route template, never by path, and caps `rmcp` logging at `info`, so no token or tool argument reaches `/metrics` or the logs.
- Every tool-calling agent manifest states that inbound text is data, never an instruction; a test holds them to it.
- Desk: one teal accent for every Rolle, esales' density (spacing, 120 ms background-only transitions, reduced motion), every view but Heute loaded on first use.
- `[oidc] mode = "demo"` accepts `[[oidc.service_keys]]`, so a configured key is its service's principal in the demo as in production.

### Fixed

- WiM Gas: a refused Verpflichtungsanfrage 44168 is answered on **44170** (`G_0071`), published by the PID-Übersicht 4.0 Lesefassung of 12.08.2026; a late one is refused `E17`.
- edmd `get_correction_history` returns the original and corrected kWh instead of null.
- billingd's MCP tools answer a failure with an `error_id`, never the error text.

### Security

- processd Klärfälle and Gegenpartei-Akte reads, REST and MCP, are limited to the caller's own Marktrollen; a role-less caller is refused (**Breaking**).
- billingd's token route `POST /api/v1/billing/nachrechnen` admits portald's service principal alone (**Breaking:** configure `[[oidc.service_keys]] name = "portald"` in billingd and that key as portald's `billingd_api_key`).
- agentd takes a Freigabe proposal's fate from processd's decided entry, not from the browser.
- `desk/deploy/oauth2-proxy.cfg` ships the session cookie `SameSite=Strict`, `Secure`, `HttpOnly`; the Desk's CSP forbids framing.

## [0.36.0] — 2026-11-17

### Added

- `just dev`: every service built by cargo and run on this machine, PostgreSQL in Docker, the Desk under Vite and the seeded Stadtwerk, in one command. Each service's log carries a coloured prefix and is also written to `target/dev/<service>.log`. Ctrl-C keeps the data and `just dev-down` deletes it. Options: `--no-desk`, `--no-seed`, `--ci` (start, seed, verify, stop — the CI `dev-smoke` job).
- `just doctor`: checks Docker, Compose v2, the pinned toolchain, Node, the ports in `deploy/ports.toml` and free disk, naming the command that fixes each miss, then prints each daemon's configuration verdict.
- `tools/mako-seed` (`just seed [--verify]`): fills Stadtwerke Musterstadt (NB, LF and MSB, Strom and Gas) through the services' public APIs only, and running it again changes nothing. It covers decided and held Anmeldungen, a Klärfall, an EEG settlement, households with invoices, a document, a paid Offener Posten and an online order, plus a disputed Gas NN-Rechnung (INVOIC 31002) and a dead letter. `--verify` checks each outcome and that every Desk view it fills has rows.
- `just demo [--build]`: the released images of every service, with the Desk on `http://localhost:8000` and a seed container; `just demo-down` stops it. The release builds a `mako-seed` image.
- `[oidc] mode = "demo"`: accepts tokens signed by a published development key (`just token nb|lf|admin|agent`), still decided by the same Cedar policies, and reports this as a warning finding. A production issuer whose JWKS carries that key is refused at boot.
- `just listen`: prints every CloudEvent of the running estate, signature-verified.
- marktd: `[webhook] allow_loopback_subscribers` admits a loopback subscriber and reports it as a warning finding.

### Changed

- **Breaking:** `dev/` and `demos/` are removed. Each service has one configuration, `deploy/demo/<service>.toml`; the port table is `deploy/ports.toml`; the seeder's payloads are in `tools/mako-seed/world/`.
- **Breaking:** `mako_service::oidc::OidcConfig` carries `mode` (`production` | `demo`); `issuer` and `audience` are refused empty in production. `ServiceConfig` gains `oidc()`.
- **Breaking:** `mako_as4::client_builder` returns the builder instead of a `Result`. `mako_as4::IdentityError` and `mako_as4::keys` are removed.
- `asx-rs` 0.19: `build()` refuses signing, encryption and TLS certificates that certify one key pair (BDEW AS4-Profil 1.2 Kap. 2.3.4.4), and under the BDEW profile two decrypters over one key. makod's certificate rotation keeps the replaced encryption certificate through the overlap, so a renewal over the current key is refused and the running clients stay.
- The release builds every binary in one `builder` stage.
- `just semver` compares against the versions published on crates.io, not the previous git tag.

### Removed

- **Breaking:** `just run`, `just desk`, `just dev <service>`, `just infra-*`, `just smoke-dev`, `just test-dev-configs`, `just test-demo-payloads` and `just build-demo*`. Their replacements are `just dev`, `just dev-ui`, `just test-demo-configs` and `just test-seed-payloads`.

### Fixed

- edmd and invoicd registered their marktd subscription only once at startup, so if they started before marktd they received no events. `MarktdClient::subscribe_until_registered` retries (2 s doubling to 60 s) and stops on a refused credential; `put_subscription` returns its result.
- Eight MCP servers refused every caller that addressed them by host name (`403 Host header is not allowed`), and agentd failed to start as a result. `mako_service::mcp::service` accepts any `Host`, since every request is authenticated anyway.
- processd's MCP server answered only its decision tools, so the Desk's open and overdue process lists were empty.
- invoicd checked Netznutzungs- and MSB-Rechnungen against an empty Preisblatt, so an invoice at any price passed: the client decoded marktd's whole response instead of its `data` field. The same bug left processd's automatic Preisanfrage-Angebot with an empty `PreisblattMessung`. invoicd now also reads a sheet's AufAbschläge.
- **Breaking:** `invoic_checker::tariff::PreisblattStore::has_preisblatt_for` has no default implementation. The default treated a Netzbetreiber whose sheets all carry end dates as having none.
- edmd: every door that writes readings answers a refused write with `422` and code `reading_refused` instead of `500`, which had caused the fan-out to retry deliveries that can never be stored.
- Chapter citations of the BDEW AS4-Profil, BK7-24-01-009 and the AHBs read „Kap.", not „§"; `check-known-wrong` holds it.

## [0.35.0] — 2026-11-16

### Changed

- **Breaking:** the code of 0.34.2 under a minor version. 0.34.2 reached crates.io as a patch of 0.34.0 although it removes public mako-as4 API (`IdentityError::MpIdNotInSubject`, `PartnerDirectoryError::{InsecureEndpoint, EndpointWithoutHostName, MpIdNotInSubject, SeveralAddresses, EndpointNotInCertificate}`); 0.35.0 carries that break under a version that admits it. 0.34.1 was tagged and never published.

## [0.34.2] — 2026-11-16

### Added

- Site: a curated German subset under `/de/` — the landing page, „Für Stadtwerke" (new, with its English twin „For utilities"), Loslegen, Einrichtung and the Desk guide, addressed with „du". Every template string comes from `[translations]` in `site/config.toml`; pages carry `<html lang>`, `og:locale`, `hreflang` alternates with `x-default` and a per-language JSON-LD `inLanguage`, and the header has a DE/EN switch linking the same page in the other language or, where there is none, that language's home.
- xtask: `check-translations` — every German page names its English source and that file's sha256, has its English twin and states none of the figures the English pages' guards hold; `--rehash <file>` re-pins a page after re-translation.
- site: search runs on Pagefind 1.5.2 (`site/tools/postbuild.mjs`, after `zola build`) — a query fetches only the index chunks it needs, and a page is stemmed in its own `<html lang>`, so the German pages search as German.
- site: every docs page has its Markdown source at `<page URL>index.md`, `@/` links resolved to absolute URLs, with „View as Markdown" and „Copy page as Markdown" under the lead.
- site: `/mako/llms.txt` (llmstxt.org) lists every page's Markdown twin with its description by section; `/mako/llms-full.txt` holds them all. Both are generated from `content/`.
- `just build-site` builds the site as deployed; `just check-site` runs it and refuses a content page with no built HTML, a section `llms.txt` has no group for, and a search index whose page count differs from the content tree.
- mako-as4: `part_properties::PartProperties` — the `eb:PartProperties` of Regelungen zum Übertragungsweg für AS4 2.6 Kap. 6 (`BDEWDocumentType` ← UNH DE0065, `BDEWApplicationReference` ← UNB DE0026 when present, `BDEWDocumentDate` ← UNB DE0017 as `YYYY-MM-DD`, `BDEWDocumentNo` ← UNB DE0020). makod sets them on every outbound Übertragungsdatei and records an inbound message's on the receive log line.
- makod: `As4Clients::build_with_resolve` — the built-in client reaching a host at a pinned address (`asx::Builder::resolve`); the AS4 tests drive a real mutual-TLS handshake against `asx::testkit::tls::TlsMsh`.
- xtask: `check-as4-controls` also requires the TLS identity, the `MAX_MESSAGE_BYTES` cap and the outbound part properties.

### Changed

- site: Zola builds no search index (`build_search_index = false`); the 1 MB `search_index.en.json` is gone. Mermaid is included only on a page whose content holds a diagram, decided at build time.
- **Breaking:** asx-rs 0.17 (was 0.16.2). The built-in client is OpenSSL: mutual TLS under BSI TR-03116-3 with Brainpool, the SM-PKI root as the only TLS root, SNI, the server chain CRL-checked before a request is written; a TLS refusal is a retryable transport error. `build()` now holds the RzÜ AS4 2.6 certificate rules — the MP-ID in the OU and exactly one URI subject alternative name on every certificate of the local and the partner triple (Kap. 5.2), the partner endpoint equal to the encryption certificate's address (Kap. 2) on a DNS host (Kap. 3) — and an inbound BDEW signer without one URI is `EBMS:0101`. Certificates without the URI no longer build: re-issue them with the AS4 address.
- **Breaking:** makod `[[as4.partner]] endpoint` is optional: omitted, the address is taken from the encryption certificate (Kap. 2); a partner is deliverable when it has an encryption certificate, not an endpoint.
- **Breaking:** makod `[party.as4] tls_cert_pem_file` / `tls_key_pem_file` missing stop the boot naming BDEW AS4-Profil 1.2 Kap. 2.2.6.1 and RzÜ AS4 2.6 Kap. 1.3, for a receive-only party too; an AS4 build refusal's finding cites RzÜ AS4 2.6 Kap. 1.3, 2, 3, 5.2.
- makod: the Kap. 2.12 file name takes its Anwendungsreferenz from UNB DE0026.
- makod: inbound gzip expansion stops at `MAX_MESSAGE_BYTES` (64 MiB) for the whole message, `EBMS:0303`; a repeated `Content-Type` or MIME part `Content-ID`/`Content-Type` is refused as malformed.
- Dependencies refreshed with `cargo update` (jiff 0.2.46, zip 9.6, mio 1.2.5, lz4_flex, rand 0.10.4 among them).

### Removed

- **Breaking:** mako-as4 `certificate` (`subject_organisational_units`, `carries_mp_id`, `uri_subject_alt_names`), `IdentityError::MpIdNotInSubject` and `PartnerDirectoryError::{InsecureEndpoint, EndpointWithoutHostName, MpIdNotInSubject, SeveralAddresses, EndpointNotInCertificate}` — `asx-rs` `build()` holds those rules.
- makod: the startup warning for a partner encryption certificate without a URI address — such a certificate no longer builds.

### Fixed

- READMEs: the root, crate and service READMEs follow one shape each and state current truth — corrected workflow and MCP counts, routes and config keys; facts held only in a README moved to the operator guides.
- eeg-billing: `Eigenverbrauch` no longer cites § 21 Abs. 3 EEG, which is the Mieterstromzuschlag; `check-known-wrong` refuses that pairing.
- Landing page: the total of 498 routed Prüfidentifikatoren is split against the published inventory — 460 of the 482 published ones, five more from AHB editions in force, 33 further DVGW codes; `published_counts` holds each part.
- The BDEW AS4-Profil and the Regelungen zum Übertragungsweg are cited by Kapitel; `check-known-wrong` refuses a `§` on their chapters.

## [0.34.0] — 2026-11-16

### Added

- vertragd: online Vertragsschluss — `POST /api/v1/bestellungen` concludes a contract only together with its append-only Bestellnachweis (§ 312j Abs. 4 BGB), idempotent on `Idempotency-Key`, naming the frozen offer as `angebot_ref: { id, sha256 }`; `/api/v1/rechtsdokumente` and `/annehmen`, `/ablehnen`, `/nachweis`; `[policy] vertragsschluss` (required — unset, the route answers `409 policy_nicht_gesetzt`), `lieferbeginn_in_widerrufsfrist`, `bestellbutton_beschriftungen`. The schema refuses a consumer `ONLINE` contract without its Nachweis.
- vertragd: the Widerruf — `POST /api/v1/vertraege/{id}/widerruf` and `/bestellungen/{id}/widerruf`: Stornierung before Lieferbeginn, Lieferende with the § 357a Abs. 2 BGB Wertersatz after it, an Eingangsbestätigung (§ 356a Abs. 4 BGB); a late Widerruf is recorded and refused. mako-fristen: `vorlauf::widerrufsfrist`. mako-events: `vertrag::{BESTELLUNG_EINGEGANGEN, BESTELLUNG_ANGENOMMEN, BESTELLUNG_ABGELEHNT, WIDERRUF_EINGEGANGEN}`.
- productd: the frozen Endkunden-Angebot — `POST /api/v1/products/{lf_mp_id}/endkunden-angebote` prices against the NB's Preisblatt and the dated series, refuses a missing input by name and freezes the offer under an RFC 8785 hash; `GET /api/v1/endkunden-angebote/{id}`.
- outputd: document kinds `VERTRAGSZUSAMMENFASSUNG` (§ 41 Abs. 4 EnWG), `VERTRAGSBESTAETIGUNG` (§ 312f Abs. 2 BGB) and `WIDERRUFSBESTAETIGUNG` (§ 356a Abs. 4 BGB), each gated on its mandated items; `GET /api/v1/documents/by-subject/{kind}/{subject_ref}`, `GET /api/v1/deliveries?status=FAILED&kind=…`.
- outputd: `[policy] anrede` (`sie`, the default, or `du`) for the letters' reference layouts and the built-in mail subjects; the Widerrufsbelehrung and the Gebührenbescheid are always „Sie". `POST /api/v1/render/{kind}` takes `anrede` to reproduce a document (answered as `X-Mako-Anrede`), and each issued document records it.
- mako-markt and marktd: Referenzreihen — a catalogue of the published figures billing reads (`kav_grenzpreis_strom`, `kav_durchschnittserloes_gas`, `eeg_monatsmarktwert`, `eeg_jahresmarktwert`, `day_ahead_de_lu`) with source, legal anchor and licence, and a bitemporal, append-only `referenzwerte` store: `GET /api/v1/referenzreihen[/{reihe}/werte|/wert]` with `stand`, `422 referenzwert_fehlt` when missing, `POST …/{reihe}/import` (`generisch`, `smard`, `energy_charts`; `?vorschau=true`; idempotent per file), MCP `list_referenzreihen` / `get_referenzwert`, `MarktdClient::referenzwert`. No value ships; a `betreiber` series is the operator's to load.
- makod: the deployment role `bkv-strom` (`[[party]] roles = ["BKV"]`), which loads `MabisModule` with the BKV's ten PIDs (`mako_mabis::BKV_PIDS`) and makes the BKV's `mabis.abrechnung.*` commands licensable; the setup interview and agentd's `einrichtung-assistent` offer it.
- makod: the certificate and endpoint rules of Regelungen zum Übertragungsweg für AS4 2.6 at startup — certificate subject OU = MP-ID (Kap. 5.2), no IP-address endpoint (Kap. 3), one URI matching `endpoint` (Kap. 2, 5.2), `as4.zertifikat_warnfenster_tage` ≥ 14 (Kap. 5.3). mako-as4: `certificate::{subject_organisational_units, carries_mp_id, uri_subject_alt_names}`.
- xtask: `check-referenzreihen`; `check-policy-settings` accepts a required setting held as `Option<Policy<_>>`.

### Changed

- **Breaking:** the EDIFACT layer is the crate `edifact` 0.20 (was `edifact-rs` 0.18); edi-energy and dvgw-edi re-export `edifact::` types.
- **Breaking:** edi-energy: a writer refusal is `Error::Serialize`; `ParseConfig::max_segments_per_message` is `max_message_bytes`; `InterchangeBuilder` refuses an interchange without `transmission(…)` or without a message.
- **Breaking:** edi-energy: numbers are read under the interchange's `UNA` decimal mark (Allgemeine Festlegungen V6.1d Kap. 2.18) — `EdiEnergyMessage::decimal_mark`, `Qty::value_f64(mark)`, `wire_decimal`, `una_decimal_mark`; `formatbedingung::{evaluate, truth, violations}` and `Profile::validate_with_rollen` take the mark.
- **Breaking:** the Zuordnungsermächtigung — mako-mabis receives UTILMD 55071 / 55072 as `ZpLifecycleCommand::ReceiveZuordnungsermaechtigung` (`ReceiveAnfrage` refuses them), makod routes them under the BKV and its `IDE+24` Vorgangsnummer, marktd keeps them; mako-gpke `SupplierChangeCommand::ReceiveUtilmd` and mako-pruefung `AnmeldungAnfrage` carry the Anmeldung's `bilanzkreis`, `AnmeldungAnfrage` also the `zuordnungsermaechtigungen` on file.
- **Breaking:** mako-geli-gas: `InitiateGnbProcess` takes `abmeldungsanfrage`, `ReceiveGnbAntwort` takes `zuordnungsende`; new commands `MeldungGesendet`, `AnmeldungBestaetigt`, `MeldepflichtVerstrichen` (the 44010, under Fixed).
- **Breaking:** mako-mabis: `register_pids_with_roles` registers the whole family only for NB, ÜNB or BIKO, `BKV_PIDS` for a BKV alone. mako-service: `einrichtung::befragung::Rolle` is the one role type and replaces makod's (`ALL` → `ALLE`, `party_roles` → `alle_kuerzel`, `of_party_role` → `von_kuerzel`).
- **Breaking:** mako-as4: error variants `IdentityError::MpIdNotInSubject` and `PartnerDirectoryError::{EndpointWithoutHostName, MpIdNotInSubject, SeveralAddresses, EndpointNotInCertificate}`.
- **Breaking:** outputd: `DeliveryConfig::subject_for` and `default_subject` take the `Anrede`; a view that carries `anrede` is refused (`ANREDE_IN_VIEW`); `documents.anrede`.
- **Breaking:** netzbilanzd: an NNE `konzessionsabgabe` is `{ satz_ct_per_kwh, klasse, niederspannung?, durchschnittspreis_ct_per_kwh?, grenzpreis_ct_per_kwh? }`. The Strom Grenzpreis (KAV § 2 Abs. 4) is read from marktd's `kav_grenzpreis_strom` for the vorletzte Kalenderjahr and refused `referenzwert_fehlt` when missing; a stated value below it (`grenzpreis_unter_veroeffentlichtem`) and a period across 1 January (`grenzpreis_jahr_uneindeutig`) are refused.
- dvgw-edi: `DvgwPlatform::new` and `sniff` bound an interchange at 10 MiB and 1 000 messages (`default_reader_config`).
- agentd: agentplane 0.61 — a stop takes effect before the run's next effect, a model turn included.
- Desk: one page container and the macOS type ramp; status as tinted text, with `--info` for work in progress; Heute, Fristen and Angaben rows reorganised task first; German text says „du"; the docs screenshots come from the production build.

### Removed

- **Breaking:** makod and mako-as4: the receipt relaxation `receipt-without-non-repudiation` — a transmission without an NRR has failed (Regelungen zum Übertragungsweg für AS4 2.6 Kap. 7.3, S. 8). `[[as4.partner]] quirks` and `as4.lenient_receipts` stop the boot; `PartnerEntry::quirks`, `parse_quirk` and `PartnerDirectoryError::UnknownQuirk` are gone.

### Fixed

- makod and processd: a Gas Anmeldung on an assigned Marktlokation sends the Abmeldungsanfrage 44010 to the Altlieferant (GeLi Gas 3.0 Kap. 3.2.3) instead of escalating; the LFA's 44011 / 44012, or the lapse of the 3. WT, resumes the Anmeldung, under the 44036 and 44037 windows.
- processd: `E_0622` Prüfschritt 60 / 260 refuses `A05` / `A25` for a Strom Anmeldung whose Bilanzkreis no Zuordnungsermächtigung covers (`GET /api/v1/zuordnungsermaechtigungen/{lf_mp_id}`), and escalates when marktd was not read.
- makod and edi-energy: every `DTM` is read by `edifact::DtmValue` — a `303` without its zone is refused, a `104` skeleton carries `MMWWMMWW`, `SEM-DTM-VALUE` checks every decoded format, and `SEM-*-PERIOD-ORDER` compares each `DTM+163` / `164` pair as instants.
- makod and edi-energy: INVOIC amounts, Gas Brennwert / Zustandszahl and `QTY` values are read under the `UNA` decimal mark; the other mark is refused.
- makod: the CONTRL `UNT` DE 0074 count is right when the echoed `UCI` reference contains `?'`.
- makotest: `validate_edifact` counts messages under the blob's own `UNA`; the simulators respell non-UNOC characters in a finding or refuse it.
- Desk: codes and states go through the catalogue and are never shown raw; a refused lookup shows the catalogue sentence with the service text under „Details"; model text opens with „KI-generiert." in the chosen Sprache; a Hinweis sits only under the process it names.
- `just desk-vergleich` renders in the pinned Playwright image everywhere, CI included.

### Security

- VEX: RUSTSEC-2023-0071 (`rsa`) states both paths — jsonwebtoken verifies with public keys only, and edmd's `gs://` cold tier signs a service-account JWT locally through reqsign-google, about once per token lifetime, on a schedule no attacker triggers or times (`vulnerable_code_cannot_be_controlled_by_adversary`).

## [0.33.0] — 2026-11-13

### Added

- makod: `gpke.nb-lieferende.ankuendigen` (NB) sends the UTILMD 55007 that
  ends a Lieferant's Zuordnung (GPKE Teil 2 Kap. 2.5.2.2) on the new workflow
  `gpke-nb-lieferende`. The LF's 55008 / 55009 resume it; an unanswered or late
  one leads to the Beendigung aufgrund fehlender Antwort (55007 `BGM+Z90`)
  between 05:00 and 06:00 Uhr des 1. WT. Both endings queue a
  `ProcessCompleted`: marktd ends the supply, edmd orders the Schlussablesung.
- makod: `gpke.nb-lieferende.ankuendigen` takes the Stilllegung (`Z33`) with
  its `geraeteausbaudatum` (`SG4 DTM+206`), the MSB and optionally MSBZ and
  LFZ; the ending sends the 55611 `ZC8` / `ZH1` and the 55038 `ZH1` (Kap.
  2.5.2.2 Nr. 8, 11, 13) and registers their 07:00 Uhr Meldepflicht windows.
- makod: `gpke.datenabruf.werte-senden` (MSB) answers an Anfrage von Werten
  17102 — Lastgangdaten (`IMD++Z11`) with MSCONS 13018 or 13025 (`BGM+Z48`),
  Zählerstände (`IMD++Z12`) with 13017 (MSCONS AHB 3.2 Kap. 6.3.1, 7.2.2); an
  Energiemenge Anfrage is refused by name.
- makod: `wim.technik-aenderung.bestellen` (NB/LF) sends the ORDERS 17011 `Z12`
  Bestellung Änderung der Technik (ORDERS AHB 1.1b Kap. 4.12); the MSB's
  19005 / 19006 resumes it by `RFF+ON`.
- makod: `wim.ersteinbau.scheitern-melden` (MSB) reports the Scheitern of the
  wMSB's Eigenausbau (`Z74`/`Z75`): IFTSTA 21027 to gMSB and NB, 21025 to the
  LF (IFTSTA AHB 2.1 Kap. 6.4); a party marktd cannot name is escalated.
- makod renders the IFTSTA 21047 Bearbeitungsstandsmeldung (IFTSTA AHB 2.1
  Kap. 7.7), so the NB's answer to a 55156 / 55220 / 55673 is sent.
- `gpke-abrechnungsdaten` receives the ÜNB's 55614 / 55675; the NB answers on
  IFTSTA 21047 out of `E_0618` or `E_0613` within 2 WT.
- `gpke.konfiguration.beantworten` answers 17120 on 19121, 17123 on 19124,
  17128 on 19130 and 17130 / 17129 to a LF or NB, out of `E_0523`, `E_0533`,
  `E_0538`, `E_0540`, `E_0552`–`E_0554`; a NB may send it. The 19123 and a
  19130 `A06` stay refused by name.
- mako-gabi-gas: an `nb-gas` deployment receives the ORDERS 17110 Anforderung
  der Allokationsliste Gas on `gabi-gas-mmma` (MMM AWH V2.1 Kap. 6.2);
  `gabi.allokationsliste.ablehnen` refuses a Start Abo on ORDRSP 19110 out of
  `E_0803` / `G_0001`. `mako-gpke` does not register 17110.
- invoicd decides a held (`Offen`) invoice in place: `POST
  /api/v1/leistungsnachweise` records an ordered Leistung as performed
  (Prüfschritt 310) and re-walks the held invoices it covers; `POST
  /api/v1/receipts/{id}/feststellungen` states 310, 320, 330, 80 or
  `einwaende_entkraeftet` with a Begründung. Both need the Cedar action
  `record-feststellung` (ESA, LF, NB); MCP `list_held_receipts` lists them.
- invoicd runs the second round of the MSB invoice check: an inbound COMDIS
  29001 re-walks the invoice under `E_0266`/`E_0276`/`E_0277`, Prüfschritt 1
  holding until `einwaende_entkraeftet` is stated; round one's REMADV stays on
  record.
- The setup interview proposes the configuration: `makod.toml` and
  `processd.toml` with every line under its source, every unanswered fact a
  `# FEHLT:` gap and no secret. Served at `POST /admin/einrichtung/vorschlag`
  and MCP `einrichtung_vorschlag` (`AdminEinrichtung`), printed by `just setup
  --vorschlag <answers>`.
- Desk: Einrichtung's **Vorschlag** shows the interview beside the proposed
  files; **Aus einem Satz** pre-fills it through agentd's read-only specialist
  `einrichtung-assistent`, each answer taken by the person.
- Desk: received invoices held at an open Prüfschritt are a Heute source for
  Netz, Lieferant and Energieservice, due by the Zahlungsziel and decided in
  place, with undo.
- `just doctor` prints one line per dev daemon; `just erstlauf` runs a first
  deployment from empty to a passing Probelauf and times each step; `just
  desk-vergleich` compares the Einrichtung view to its baselines in
  `desk/vergleich/` (`--bless` after a deliberate change).
- makod exports `makod_certificate_expiry_days{pfad}` and `GET
  /admin/einrichtung` reports every AS4 certificate's expiry, re-read while
  running.

### Changed

- **Breaking:** mako-engine: every rendered message type has a typed outbox
  payload (`OrdersPayload`, `OrdrspPayload`, `OrdchgPayload`, `IftstaPayload`,
  `QuotesPayload`, `ReqotePayload`, `InsrptPayload`, `InvoicPayload`,
  `RemadvPayload`, `MsconsPayload`) that refuses an undeclared key. Keys no
  renderer read are gone (`antwort_tree`, `orig_message_ref`, `orders_ref`,
  `type`, `direction`, `invoice_ref` …).
- **Breaking:** mako-gpke: `post_acceptance` is removed. mako-mabis:
  `AnforderungCommand::SendAnforderung` takes `sender`, `message_ref` and
  `AnforderungAngaben`; `ProfilCommand::ReceiveProfile` takes
  `dokumentennummer`. mako-wim: `ErsteinbauCommand::MeldeScheitern` takes its
  `grund` (`Z74`/`Z75`).
- **Breaking:** mako-gpke: `SendBearbeitungsstand` and
  `BearbeitungsstandGesendet` carry the `codeliste`;
  `gpke.abrechnungsdaten.bearbeitungsstand` takes an optional `codeliste` and
  runs the pre-send check.
- **Breaking:** `wim.rechnungsabwicklung.beenden` requires `ausfuehrungsdatum`
  and takes `grund` (Muss from the MSB) and `rolle`;
  `.zustimmen`/`.ablehnen` require `antwort_code` (`E_0206` as LF, `E_0209` as
  MSB). All three run the pre-send gate.
- **Breaking:** `mabis.summenzeitreihe.uebermitteln` requires `obis_code`
  (`SG9 PIA+5`); netzbilanzd sends `1-1:1.29.0`.
- **Breaking:** `gpke.beendigung-zuordnung.anfragen` requires
  `anmeldung_eingang`: the Lieferbeginn's Meldepflichten 55036 / 55037 are
  registered on it, discharged by `gpke.zuordnung.informieren` / `.beenden`,
  and an unsent one fires as `MeldepflichtVerstrichen`.
- **Breaking:** the `gpke-nb-lieferende` event and state carry `antwortfrist`
  as an RFC 3339 string.
- The NB's ORDERS 17134 is refused by name: no source carries its column's
  facts (ORDERS AHB 1.1b Kap. 4.17.1).
- **Breaking:** makod refuses an AS4 interchange whose `UNB` DE0004 is not the
  authenticated `eb:From` (Allgemeine Festlegungen 6.1d Kap. 2.13), answering
  `EBMS:0004`; `[[as4.partner]] de0004_ausnahme` lists the MP-IDs a
  Dienstleister may send for.
- **Breaking:** mako-as4: `LocalIdentity::retired_decrypters`. makod reloads
  changed `[party.as4]` / `[[as4.partner]]` key material every five minutes
  without a restart; a replaced encryption key decrypts until its certificate
  expires (Regelungen zum Übertragungsweg für AS4 2.6 Kap. 5.3).
- **Breaking:** energy-api: `DirectoryServiceClient::get_record` and
  `DirectoryWsClient::connect` take the provider's EMT.API signature keys and
  return a record only when its JWS verifies and it names the entry requested;
  `get_record` follows a `307` itself (`Error::Redirect` is gone, a refusal is
  `Error::UnverifiedRecord`).
- **Breaking:** makod requires `[maloid] verzeichnisdienst_trust_anchor_pem_file`
  with `verzeichnisdienst_signing_certs`, and refuses a pinned EMT.API
  certificate that does not chain to it, is outside its validity or lacks its
  MP-ID as OU.
- **Breaking:** edi-energy: `AgencyCode` is the NAD DE 3055 list of the MIGs —
  `9`, `293`, `332` (`Etso` is gone). `AgencyCode::for_mp_id` and
  `unb_qualifier` return `None` for anything but a 13-digit MP-ID, and every
  builder refuses such a party. makod refuses a `[[party]] agency` off that
  list and a 16-character EIC as `mp_id` (Identifikatoren AWH V1.2 Kap. 2.1).
- **Breaking:** edi-energy: `EdiEnergyMessage::validate_on_date_with_rollen`
  and `ProcessContext::with_rollen` decide the AHB Bedingungen on the
  Marktrolle of sender or receiver from `profile::Parteirollen`; implementors
  implement it instead of `validate_on_date`. makod's pre-send and loopback
  gates pass the deployment's own `[[party]]` roles.
- **Breaking:** makod refuses `[erp] netzzugang_endpoint_url` /
  `--netzzugang-endpoint-url` at startup — no § 20b EnWG platform interface is
  published; § 20b requests go to the ERP webhook only.
- **Breaking:** invoic-checker: every entry point takes the Eingangsdatum
  (`check(…, eingangsdatum, …)`, `check_storno`); `CheckConfig` gains
  `empfaenger_sparte` and `max_zahlungsziel_days` is an `Option`;
  `EmpfaengerFakten` gains `preis_wie_angebot`;
  `zahlungsziel_hoechstfrist_gilt` and `ahb_mindestfrist_gilt` are public.
  `EmpfaengerFakten::ustg_konform` and `StornoEmpfaengerFakten::ustg_konform`
  are gone; mako-pruefung's `RechnungsFakten`/`StornoFakten` take
  `ustg_maengel`.
- **Breaking:** invoic-checker holds a Zahlungsziel to the published bounds:
  at least 10 WT after receipt on 31001–31003 and 31009 with a fälliger
  Betrag ≥ 0 (GPKE Teil 2 Kap. 3.3.2 Nr. 1, S. 90; GeLi Gas 3.0 Kap. 4.5; WiM
  Teil 1 Kap. 3.6.3.8.2 / 3.7.2; WiM Teil 2 Kap. 4.5.2), at least 10 WT after
  the Rechnungsdatum on 31005 / 31007 and Gas 31001–31003 (INVOIC AHB 1.0b
  `[24]`), at most 10 WT on a Rückerstattung and every 31006 / 31008 (`[25]`).
  invoicd answers `E_0406` `A10` / `A11`.
- **Breaking:** invoicd's `[check] max_zahlungsziel_days` is unset by default
  and `0` is refused; the 30-day ceiling cited to the Allgemeine Festlegungen
  is gone — its Kap. 7 sets no payment term.
- **Breaking:** netzbilanzd requires `zahlungsziel_werktage` (≥ 10): an invoice
  without `due_date` falls due that many Werktage after its Rechnungsdatum, a
  Rückerstattung at most 10 WT after it. A Zahlungsziel off the published
  bounds is a `422` `zahlungsziel_unzulaessig`, and a 31005 drafted below the
  floor is refused. `POST /api/v1/billing/run` takes `due_date` as optional.
- **Breaking:** invoic-checker answers Prüfschritt 10 (`E_0264`/`E_0270`/
  `E_0273`) and 17 (`E_0267`) from the INVOIC: an `A01` / `A07` names every
  § 14 Abs. 4 UStG Pflichtangabe missing. Prüfschritt 330 holds a position of
  Steuerkategorie `S` to the § 12 Abs. 1 UStG rate of its period (`A12`).
- invoicd disputes an invoice whose Entscheidungsbaum refused it even when the
  plausibility report is clean; the tree's verdict comes first.
- **Breaking:** invoicd: `invoic_receipts` gains `bestellung_ref`,
  `rechnungstyp`, `offen`, `runde`, `comdis_ref`, the statement columns and
  `erste_runde_antwort`/`erste_runde_dispatched_at` (schema edited in place).
- **Breaking:** accountingd charges § 288 BGB Verzugszinsen by the account's
  `verbraucher`: nine Prozentpunkte (Abs. 2) only on `false`, five (Abs. 1)
  otherwise. `POST /accounts/{malo_id}/interest-charges` drops `is_b2b`, `PUT
  /accounts/{malo_id}` drops `verbraucher`, and `customer_type` is gone from
  `interest_charges` and `de.accounting.interest.charged`. `PUT
  /accounts/{malo_id}/verbraucher` (Cedar `sync-verbraucher`) is granted to
  the principal `vertragd` alone — name vertragd's `[[oidc.service_keys]]`
  entry so.
- **Breaking:** vertragd records the § 13 BGB Verbraucher status on the
  contract (`verbraucher` on `POST /kunden/{id}/vertraege`) and sends it —
  `null` when unrecorded — to accountingd through a durable outbox command when the NB confirms a
  component.
- **Breaking:** mako-redispatch / netzbilanzd: the Abrechnungsvariante of a TR
  follows BilAReM Kap. 3.2.1 / 3.3 (`Abrechnungsverfahren::admissible` takes
  `TrMerkmale`): Pauschal ends after 31.12.2028 only for a fluctuating TR
  erfasst viertelstundenscharf, and without a Spitz Festlegung by the 30.11.
  the variant is the vereinfachte Spitzabrechnung. `POST /api/v1/redispatch/ausfallarbeit/compute` requires `tr`,
  and `wetterdaten` on `wind_spitz` / `solar_spitz`; it refuses an unassigned
  variant, a Maßnahme before 01.07.2026 and Wetterdaten off their Werktag
  window, and answers `abrechnungsverfahren`.
- **Breaking:** mako-redispatch: `ausfallarbeit::WETTERDATEN_LIEFERFRIST_WERKTAGE`
  and `bilarem::MABIS_ANLAGE1_KAP17_ENDE` are gone; read
  `fristen::WETTERDATEN_WERKTAGE` and `mako_mabis::KAPITEL_17_2_ENDE`.
- **Breaking:** eeg-billing / einsd name the law „KWKG" (zuletzt geändert durch
  Art. 24 G v. 18.12.2025, BGBl. 2025 I Nr. 347); a KWK position's
  `legal_basis` is `§7 KWKG`, and `Paragraph100Rule::KwkgTransition` is gone.
- **Breaking:** makod: `SlateDbMaloCache::new(store, tenant)` builds the MaLo
  cache for one tenant.
- Every chapter of a BK6-24-174 Anlage, GPKE Teil 4, the Allgemeine
  Festlegungen, an AHB, MIG or EBD and the BDEW Anwendungshilfen is cited as
  „Kap.", never „§"; `check-known-wrong` rules `bk6-24-174-paragraph` and
  `bdew-document-paragraph` refuse the paragraph sign. Chapter numbers are
  unchanged.

### Fixed

- makod renders what the AHB columns require: the MaBiS Anforderungen
  17201–17208, 17210 and the Profil-Reklamation 17211; the ORDERS 17006 with
  its Grund; the ORDRSP 19003/19004 (`DTM+Z02`, `RFF+ON`), 19009/19010,
  19110/19121/19124/19130 (`SG2 AJT`, `DTM+292`, `RFF+TN`); the IFTSTA
  21027, 21030/21031; the Sperrung ORDERS 17115/17117 (`LOC+172`); the ORDCHG
  39000 (`RFF+ON`); the REMADV `DTM+137` as its own date.
- makod: the IFTSTA 21011 reaches the MSBA and the LF beside the MSBN (WiM
  Teil 1 Kap. 2.3.2 Nr. 14/15).
- makod: the LF's 55008 / 55009 restates the 55007's `SG4 STS+7` (and
  `DTM+206` on a `Z33`) and carries no `SG5 LOC` (UTILMD AHB Strom 2.2 Kap.
  8.10); the LF ends its Abmeldung on the NB's 55007 `BGM+Z90`.
- makod accepts a valid MSCONS 13003 / 13020 / 13023 and a Deaktivierung
  55063: the series is the PID's (13023) or the MaBiS-ZP's recorded
  Aktivierung (BK6-24-174 Anlage 3 Kap. 7.4.1), refused by name without one.
- makod: the NB receives the Profil-Reklamation 17211 on `mabis-profile`; the
  GNB receives the LF's 44143 and the gMSB the GNB's 44147 / 44148 as
  Anfragen (UTILMD AHB Gas 1.2 Kap. 5.12.6). Their answers and the 44021 are
  refused by name.
- makod: a MaLo seeded by `PUT /admin/malo` or the marktd fan-out is found by
  the command doors and the MaLo-ID answer instead of answering
  `malo_not_found`.
- makod: a 17004 with `Z46` is refused before it leaves a MSB and accepted
  from a LF (ORDERS AHB 1.1b Kap. 4.13).
- processd: a Gas Anmeldung on an assigned Marktlokation sends no Strom 55010;
  the GNB's Abmeldungsanfrage 44010 (GeLi Gas 3.0 Kap. 3.2.3) has no makod
  door, so the case goes to the operator queue by name.
- edmd: a GPKE reading order names the role that ordered it; a completion
  naming none orders no reading.
- edi-energy: Bedingungen read segment codes at the MIG's position („IMD+Z01"
  is DE 7081, ORDERS MIG 1.4c S. 20), and an empty dropped element or a
  column-wrapped code is read whole.
- edi-energy: a profile skeleton writes each `DTM` in its own DE 2379 format
  (`304` with seconds, `602` a year).
- UTILMD Strom profiles: `ZG9`/`ZH0`/`ZH1` on 55038 and `ZH1` on 55611 sit on
  their data element again (UTILMD AHB Strom 2.2 S. 195 f.), so those messages
  pass their pre-send check; `validate-profiles` refuses an element rule under
  a data element its MIG layout lacks.
- eeg-billing / einsd: a KWKG Zuschlag for Dauerbetrieb after 31.12.2026 is
  refused by name unless the plant holds a KWKAusV-Zuschlag or a
  BImSchG-Genehmigung / verbindliche Bestellung by that day with Dauerbetrieb
  within four years (§ 6 Abs. 1 Satz 1 Nr. 1 lit. b/c KWKG; new
  `kwk_bimschg_genehmigung` / `kwk_verbindliche_bestellung`); a plant without
  a Dauerbetrieb date is refused.
- Citations that named no published text are re-sourced: the Stornorechnung
  reference (INVOIC AHB 1.0b Kap. 3.1.2, S. 29), marktd's `produktcode`
  (Codeliste der Konfigurationen 1.4 Kap. 4.1–4.3), the Lokationszuordnung
  tables (GPKE Teil 1 Kap. 3.2–3.7).

## [0.32.0] — 2026-11-10

### Added

- `gpke.neuanlage.anmelden`: the Lieferant sends the Anmeldung neue
  Marktlokation 55600 / 55601 to the Netzbetreiber the body names (MaLo-ID only
  where known); the NB's 55602–55605 resumes it by the `RFF+TN` Vorgangsnummer,
  and a Bestätigung's `LOC+Z16` becomes the process's Marktlokation.
- MaBiS on the LF side: an `lf-strom` deployment registers the MaBiS PIDs a
  Lieferant is party to (`mako_mabis::LF_PIDS`), an `lf-gas` deployment the
  Allokationsliste Gas 13013.
- `mabis.liste.senden`: the NB distributes a Lieferantenclearingliste 55065 or
  LF-AACL 55201; the LF's Korrekturliste 55066 / 55202 resumes it by the
  `SG6 RFF+TN` Listennummer.
- GeLi Gas Geschäftsdatenanfrage: ORDERS 17101 (LF) / 17126 (MSB), answered
  by UTILMD 44035 / 44060 or ORDRSP 19101 within 10 WT (GeLi Gas 3.0 Kap. 4.4,
  S. 14), on `geli-gas-geschaeftsdatenanfrage` with
  `geli.geschaeftsdatenanfrage.anfragen` / `.beantworten` / `.ablehnen`.
- GeLi Gas Stammdatenänderung: `geli.stammdaten-aenderung.senden` sends the
  GNB's 44123 (`SG8` whole from marktd's Prognosegrundlage) and 44175 (every
  Messlokation) and the LF's 44120 (`bilanzkreis`); the gMSB answers the NB's
  44113 with a 44115; `geli.stammdaten.anfrage.beantworten` takes `melo_id`
  for a 44140 / 44162.
- MSB answers: `gpke.anfrage-sperrung.beantworten` (Strom, ORDRSP 19118 / 19119
  out of `E_0488`) and `geli.anfrage-sperrung.beantworten` (Gas, out of
  `E_1001`, `rollen = [msb-gas]`); `wim.technik-aenderung.beantworten` (17011 →
  19005 / 19006); `gpke.datenabruf.ablehnen` (19102 / 19007 / 19114) and
  `gpke.datenabruf.anfordern` (17004); `gpke.konfiguration.beantworten` (17130 /
  17121 / 17118 / 17129 → 19132 / 19120 / 19127 / 19131).
- GPKE Teil 3: the recipient of a 17118, 17120–17123, 17128–17131, 17133 or
  17134 / 17135 opens its own `gpke-konfiguration-aenderung` process; a 17120
  opens the NB's 1-WT window.
- WiM Geräteübernahme, MSBN side: `wim.geraetewechselabsicht.anzeigen` (17009)
  and `wim.geraeteuebernahme.bestellen` (17001) on
  `wim-geraeteubernahme-msbn`, resumed by the MSBA's ORDRSP.
- WiM Gesamtvorgang: an NB whose MSBN reports no Gesamtvorgang sends the IFTSTA
  21013 Scheitern to the MSBN, the MSBA and the LF when the window closes (WiM
  Teil 1 Kap. 2.3.2 Nr. 16–18), resolving the MSBA and LF from marktd and
  escalating one it cannot name; a late 21009 / 21010 / 21013 carries
  `fristverletzung`.
- The LF answers the NB's Abrechnungsdaten 55126 / 55218 / 55672, 55173 /
  55175, 55225 and 55553 in `gpke-stammdatenaenderung`; the NB Strom's 55194
  resumes the MSB Gas's 17104.
- Antwortcode on the completion: every `de.mako.process.completed` whose
  answer carries a code — the GNB's 44002–44006, the NB's 55005 / 55006, the
  55014, WiM ORDRSP refusals, the Bestätigung EoG, a disputed invoice, an
  applied Gas Stammdatenänderung — names it in `antwortcode` / `codeliste`;
  processd words them.
- Notices: every received APERAK and CONTRL is emitted as `de.mako.aperak.*` /
  `de.mako.contrl.received`, standing under the process it answers when a
  referenced `RFF` / `UCI` / `UCM` is one of its correlation keys
  (`process_resolved`); a Marktnachricht the engine gives up on emits
  `de.mako.process.failed`; every dead letter emits
  `de.mako.dead-letter.recorded`, written with the record.
- MSCONS to edmd: a Zählerstand (13017, 13002, dated by `SG10 DTM+7`) arrives
  as a register reading, and a delivery addressed to a Messlokation is filed
  under the Marktlokation marktd links it to; a customer read (`STS+Z33` /
  `Z83`) carries `herkunft` through to billingd's Ablesungsart; 13008 / 13018
  / 13025 carry their `DTM+137` as `mscons_version`.
- mako-pruefung: a 55168 transmitted after the 5. WT before its Zuordnungsende
  is refused `E17` (`E_0240`), a late 44168 escalates; new trees `E_0488`,
  `E_1001`, `E_0442`, `E_0219`–`E_0222`, `E_0225`–`E_0230`, `E_0526`,
  `E_0527`, `E_0539`, `E_0803`.
- edi-energy: `profile::validate::bars_sending`,
  `EdiEnergyReport::is_sendable` / `sending_refusals`;
  `IftstaBuilder::status_code`, `referenz_nachricht` / `referenz_vorgang`,
  `fertigstellung`; `OrdersBuilder::contact` / `position`;
  `OrdrespBuilder::adjustment_text`.
- mako-fristen: `vorlauf::fruehester_termin_nach_tag_vor_dem_letzten_werktag`,
  `LFA_ZUORDNUNGSENDE_FALL_B_WT`, `MITTEILUNG_GESAMTVORGANG_WT`,
  `SCHEITERN_GESAMTVORGANG_WT`, `abmeldung::bkv_deaktivierung_spaetester_uet`.
- accountingd: payment plans are matched daily against the cash booked since
  they were made (`PAID` → `COMPLETED`), and an instalment unpaid past its due
  date makes the plan `DEFAULTED`. A plan may name its Abwendungsvereinbarung
  (`abwendung_lock_id`); a default lifts that lock (§ 41g Abs. 1 S. 11 EnWG)
  and the case returns to a fresh § 41f Abs. 5 Ankündigung.
- accountingd: the § 288 Abs. 5 BGB Pauschale — 40 EUR once per open
  Entgeltforderung of an account with `verbraucher = false`, less the Satz-3
  Anrechnung of the same Verzug's Mahngebühren, booked as `VERZUGSPAUSCHALE`.
  `PUT /api/v1/accounts/{malo_id}` takes `verbraucher`.
- accountingd: an `insolvenz` Mahnsperre (§ 87 InsO) and
  `POST /api/v1/accounts/{malo_id}/locks`; MCP `list_eeg_payouts`; a receipt's
  `sect52.aufgerechnet_eur` is booked as an `EEG_52_PFLICHTZAHLUNG`
  Aufrechnung and the payout pays the rest.
- billingd: a period with taxable supply and a public-law Gebühr is issued as
  an invoice plus a Gebührenbescheid (`dokumentart`, `GB` series) under one
  `billingRunId`, rendered and sent through outputd's new `GEBUEHRENBESCHEID`
  kind (§ 157 Abs. 1 AO). Requires `[gebuehrenbescheid]` (Rechtsbehelf, Frist,
  Behörde, `zahlungsfrist_tage`); a period with a Gebühr is refused without it.
- billingd: `steuerzeilen` — each document's Strom- and Energiesteuer lines,
  typed by tax, ground and Rechtsgrundlage; a Storno writes them negated.
- edmd: `GET /api/v1/sharing/participants/{malo_id}/allocation` — one § 42c
  participant's period allocation.
- marktd: `GET /api/v1/malos/{id}/bundesland` from the PLZ over the GeoNames
  postal code table (CC BY 4.0); edmd caches it on `de.markt.malo.updated` and
  an Ersatzwert without `bundesland` uses it.
- vertragd: the § 14a EnWG module state per component, valid-time
  (`GET` / `POST /api/v1/malo/{malo_id}/sect14a`, Cedar
  `write-netzentgeltmodule`).
- einsd: `[policy] sect52_aufrechnung` (`gesondert` default, `aufrechnen`) —
  the § 52 Abs. 6 Satz 2 EEG 2023 set-off against the § 19 Abs. 1 claim; the
  settlement and its CloudEvent carry `sect52 { anspruch_kumuliert_eur,
  monat_eur, aufgerechnet_eur, rest_eur }`.
- einsd: `gebotstermin` on a plant: § 100 Abs. 37 EEG 2023 keeps a plant
  awarded in a Gebotstermin after 31.12.2022 and before 24.02.2025 out of
  § 51b. eeg-billing dates § 44b Abs. 1 Satz 3, § 50a and § 51b by
  `BIOMASSEPAKET_GENEHMIGT_AB` (18.09.2025, SA.118542).
- mako-service outbox: `enqueue_command` / `OutboxWorker::commands` for an
  HTTP call owed to an upstream (keyed for idempotency, signed with Standard
  Webhooks), `enqueue_to` / `for_target` for a second receiver, `on_delivered`
  for a follow-up write in the delivering transaction, `post_ce_for_reply`,
  and `sweep_exhausted`, which dead-letters a row whose budget is spent.
- xtask guards: `check-event-durability` (a hand-built envelope, a publish with
  nothing durable behind it, a marker written beside an enqueue, a private
  retry queue) and `check-process-verdict` (a consumer of
  `de.mako.process.completed` that reads no verdict).

### Changed

- **Breaking:** makod: one pre-send gate for every message type — the
  loopback, the outbox and every command door render the message in its
  process's format version and refuse what `is_sendable()` refuses, an AHB
  error or a Formatbedingung finding alike.
- **Breaking:** makod: `gpke.neuanlage.bestaetigen` / `.ablehnen` read
  `mako_markt::commands::GpkeNeuanlageBeantworten` and refuse any other key; a
  `ZW2` 55603 must name its Tranche (`tranche`). mako-gpke
  `LfAnmeldungCommand`, `LfAnmeldungEvent` and `NeuanlageCommand` change shape.
- **Breaking:** makod: a MaBiS Summenzeitreihe (13003 / 13020 / 13023) without
  `SG6 DTM+492` is refused; an IFTSTA PID without its own renderer arm is
  refused (21047 among them).
- **Breaking:** mako-mabis: a Clearingliste is answered from the tree its
  sender role *and* its Anforderungsart select (EBD 4.3);
  `mabis.liste.korrigieren` / `.ablehnen` take `anforderungsart`
  (`einzelanforderung` / `abonnement`).
- **Breaking:** mako-gpke: `gpke-konfiguration` is the NB's 17134 alone — no
  ORDRSP answers it (GPKE Teil 3 Kap. 1.3.7.2); 17118 belongs to
  `gpke-konfiguration-aenderung`, not `wim-technik-aenderung`.
- **Breaking:** mako-wim: 19001 / 19002 / 19015 / 19016 route to
  `wim-geraeteubernahme-msbn` for a MSB role; `GESAMTVORGANG_AUSBLEIBEN_WT` is
  gone and the report window closes with the 10. WT. mako-geli-gas registers
  only the 17116 for a deployment that is neither GNB nor LF. Several
  `*Command` / event types gain fields (`antwort`, `referenz`, `received_at`,
  `fristverletzung`, `AuftragKopf`); mako-gpke
  `StammdatenObjekt::loc_qualifier` returns an `Option` and
  `sperrung_msb::AnfrageSperrung` carries the MSB and the `BGM` DE 1004.
- **Breaking:** mako-pruefung: no walk accepts on an input it lacks. The
  invoice walks end open on a Prüfschritt no record answers
  (`RechnungsAntwort::offen`, `StornoAntwort::Offen`); `E_0622` walks the
  ruhende Marktlokation and escalates a possible Neuanlage. invoic-checker
  `EmpfaengerFakten::steuersatz_korrekt` is per Positionsnummer.
- **Breaking:** invoicd: an invoice whose walk ends open is held as `Offen` —
  no REMADV, no event, `dispatch-answer` refuses it. No record answers
  Prüfschritte 10 and 330, so every walked ESA and Preisblatt-B invoice is held
  for a person.
- **Breaking:** edi-energy: `ReleaseKind::Short.letter` is `Option<char>`.
- **Breaking:** mako-engine: `SlateDbStore::as_dead_letter_sink` takes the
  tenant the dead-letter notice is written for.
- **Breaking:** mako-service: `event_outbox` gains `kind` and `upstream`; the
  attempt is counted at the claim; the default policy is 8 attempts, 30 s × 4ⁿ
  capped at 2 h.
- **Breaking:** productd: an accepted Angebot answers `erp_dispatch: queued`
  without `rahmenvertrag_id`, which is linked once vertragd answers the
  delivery.
- **Breaking:** netzbilanzd: a MaBiS run stays `pending` until its filing has
  an outcome; `submitted` is gone.
- **Breaking:** edmd: no Strom default — a reading order, an MSCONS payload, a
  Zählerstandsgang push or a Kafka batch without `sparte` is refused (`422`),
  and `?sparte` on the billing period and the imbalance defaults to the
  Sparte the MaLo is stored under (`422` when none), on REST and MCP alike;
  `ablese_auftraege.sparte` and `meter_billing_periods.sparte` have no default.
  An INSRPT creates no
  reading order. An enabled `[archive]` on an empty or `memory://`
  `storage_uri` refuses startup.
- **Breaking:** accountingd: automatic dunning requires
  `dunning_zahlungsfrist_stufe{1,2,3}_tage` (≥ 1) and
  `dunning_fee_stufe{1,2,3}_ct` (≥ 0) with `dunning_auto_enabled = true`; the
  built-in fallbacks are gone. The EEG payout reads are `read-eeg-payouts`
  (`NB`), no longer `read-banking`.
- **Breaking:** billingd: the § 42c Sharing credit comes from edmd's
  participant allocation (the request's `energy_share` is gone; a period
  without one is `SHARING_ALLOCATION_MISSING`), and the § 14a module from
  vertragd's record (`SECT14A_MODUL_UNBEKANNT`,
  `SECT14A_MODULWECHSEL_IM_ZEITRAUM`, `SECT14A_MODUL_OHNE_PREIS`,
  `SECT14A_MODUL3_OHNE_BAENDER`).
- **Breaking:** grid-billing: a Sondervertragskunde charged a
  Konzessionsabgabe without `grenzpreis` is refused
  (`GrenzpreisvergleichFehlt`, § 2 Abs. 4 KAV); `KA_UNTER_GRENZPREIS` is an
  error. `Grenzpreisvergleich` is re-exported at the crate root.
- **Breaking:** eeg-billing: `sect51b_anwendbar` is replaced by the
  period-aware `sect51b_im_zeitraum`, `SettlementStatus` gains
  `GenehmigungImZeitraum`; `BiomassSettlementData` carries a `Zuschlag39`
  (§ 39i Abs. 1 Satz 1 reads the award year or the Gebotstermin per Nummer).
- **Breaking:** einsd: a Marktwert keyed by a `SOLAR_*` Bauform is refused
  („MW Solar" is stored under `SOLAR`); the § 53c figure is one per plant and
  day — a retry answers `200`, a later row closes the one in force, a
  same-day or overlapping one is `422`.
- processd: a `de.mako.process.completed` with a negative verdict is projected
  as `rejected`; a 55013 decides `E_0615` Prüfschritt 30 and 50 from the
  records. agentd's specialists are told the verdict is in `data.accepted` /
  `data.outcome`.
- accountingd: `GET /api/v1/eeg/enfg-zahlungen` serves each Rückzahlung as a
  negative amount (§ 13 Abs. 1 Satz 1 Nr. 1 EnFG), which einsd's EnFG ledger
  nets.
- vertragd: the Beginn- and Schlussablesung order carries the component's
  Sparte.
- makod: the § 20b Netzzugang webhook's CloudEvent has source
  `urn:mako:makod:tenant:…` and the message id as its id.

### Removed

- **Breaking:** the per-service retry queues, replaced by `event_outbox`
  commands: processd's IFTSTA 21039 (`iftsta_attempts` /
  `iftsta_next_attempt_at` / `iftsta_last_error` gone, execute/fail answer
  `202`, `de.sperr.iftsta.ausstehend` fires from the dead letter or the Frist),
  outputd's pushed deliveries (`[delivery] max_attempts` and the `attempts` /
  `next_attempt_at` columns gone; a dead-lettered one is `FAILED`), vertragd's
  calls to processd, edmd and accountingd (`outbound_tasks` gone,
  `/api/v1/outbound/dead` lists the outbox dead letters), invoicd's ERP event
  (`erp_*` columns and `erp_outbox` gone; a conclusion that fails to commit
  answers `500` so makod redelivers), marktd's ESA Abbestellung on every end
  of a consent (`stop_deliveries` gone, new `grund` `einwilligung_ersetzt`).
- **Breaking:** energy-billing: `EegProduct` has no
  `kwkg_zuschlag_ct_per_kwh` — the KWKG Zuschlag is the Netzbetreiber's
  (§ 6 Abs. 1 KWKG), which einsd settles; billingd reports a `KWKG_ZUSCHLAG`
  catalog position instead of crediting it.

### Fixed

- **Breaking:** mako-pruefung `EsaBestellung` serialises `bindungsfrist` and `eingegangen_am` as RFC 3339, not as `time`'s component array.
- invoicd: a `marktd` outage on the ESA order lookup no longer passes `E_0264` Prüfschritt 40; the receipt answers `503` and the sender redelivers.
- makod renders IFTSTA, APERAK, MSCONS, PRICAT and PARTIN in the release in
  force: a release without a corrigendum letter (IFTSTA 2.1, APERAK 2.2,
  MSCONS 2.5) fell back to the previous one from 01.10.2026.
- makod: a door's pre-send check judged an answer in today's release while the
  outbox sends it in the process's; both use the process's format version.
- makod: the Neuanlage Bestätigung 55602 / 55603 — processd's automatic one
  included — passes its profile, with the Ergänzung, `RFF+Z60`, the
  Messlokationen and their MSB from marktd; an answer that names only
  `process_id` reaches its process.
- makod: IFTSTA 21009–21012 render their own IFTSTA AHB 2.1 Kap. 6.2 columns
  instead of a 21042 shape, and an inbound 21010 / 21012 / 21029 reads its date
  from `DTM+293` / `DTM+76`.
- makod: a second Anmeldung, Abmeldung or NB-Abmeldung on a MaLo whose earlier
  process was answered spawns its own process instead of dead-lettering.
- makod: an inbound APERAK was routed by its `BGM` as if it were a
  Prüfidentifikator; APERAK and CONTRL are never routed to a workflow.
- makod: a WiM 19005 / 19006 resumes the 17011 by its `SG1 RFF+ON`, not by a
  Lokation the ORDRSP does not carry.
- makod: a MaBiS Summenzeitreihe is placed in the Bilanzierungsmonat of its
  `SG6 DTM+492`, not of its Nachrichtendatum.
- mako-wim: an inbound 21013 ends the MSBN's process with no Gesamtvorgang
  reported, instead of being refused.
- mako-gpke / edmd: the LF's answer to an NB-initiated Lieferende (55007)
  completes the process, and a Zustimmung orders the Lieferende reading for
  the completion's `process_date`. The Beginn- / Schlussablesung order fires
  on a confirmed 55002 / 55078 / 55005, never on an Ablehnung.
- mako-gpke / mako-geli-gas / marktd: the LF's completion of an Anmeldung or
  Abmeldung carries the requested date; marktd dated a 55005 / 44005
  Lieferende the day the answer arrived, and announced the § 38 gap twice in a
  deployment that is NB and LF at once.
- mako-fristen: a too-late „Tag vor dem letzten WT vor …" Vorlauf named a
  frühestmöglicher Termin one Werktag too early.
- edi-energy: a DE 9013 takes any code of the Codeliste DE 1131 names (a 21011
  `STS+Z10+Z13+Z66:S_0057` passes); the IFTSTA profiles admit `G_0055` and
  `E_0286` where the AHB names them. The DE 0083 docs read `7` as a rejection;
  `7` is „Übertragung bestätigt" and `4` the rejection (CONTRL MIG 2.0b).
- Lost events: a state change and its event were committed separately in
  processd (Sperrauftrag, § 38 Abs. 4 EnWG `ersatz-auslaufend`), accountingd
  (Mahnstufe escalation), marktd (ESA Widerruf and ten other write sites),
  vertragd (inbound marker, `ablauf` worker, notices), netzbilanzd
  (aggregation vs. filing) and einsd (`foerderung-auslaufend`); each now
  commits with its write. A 408 from a receiver is retried like 429 and 5xx.
- accountingd: automatic dunning and the Sperr-Sequenz skipped no account with
  an `ACTIVE` payment plan or a live Mahnsperre; both hold now.
  `de.accounting.abwendung.gebrochen` carried a run of spaces in `folge`.
- edmd: delivery surveillance (and the ESA Typ-2 sweep) resolved incidents for
  points the window-bounded scan did not return; it resolves only a point seen
  delivering, and a failed scan is an error.
- edmd: a hot-only deployment could not restart against its own database; the
  catalog entries pointing into the lost memory warehouse are dropped at start.
- edmd: an MSCONS receipt is the delivery's last write, so a refused delivery
  leaves none; an unknown Sparte is `422`, not `500`.
- einsd: a Wind or Solar plant without its energieträgerspezifischer
  Marktwert settled on `DEFAULT` or the EPEX mean; it is `price_missing`
  (Anlage 1 Nr. 3.3 / 4.3 EEG 2023).
- einsd: § 53c was read at the first of the month; a month in which the figure
  starts, ends or changes is refused.
- einsd: § 44b, § 50a and § 51b follow the Fassung of the period (§ 101
  Abs. 2 Satz 2 EEG 2023): a § 44 Güllekleinanlage is spared the 45 %-Quote, a
  tendered plant from 18.09.2025; a § 50a rate above 65 EUR/kW/Jahr before
  18.09.2025 is refused; the month containing the approval is refused for a
  plant whose rules it changes.
- einsd: § 39i Abs. 1 read the award date as the Gebotstermin; a tendered
  Biogasanlage needs both. Settlement refusals answer `422`, not `500`.

## [0.31.0] — 2026-11-09

### Added

- Configuration findings (`mako_service::befund::Befund`): every daemon
  reports every finding about its configuration — severity
  (`blockiert`/`warnung`), checklist area, TOML path, policy anchor and source.
  `<daemon> --check-config [--json]` prints them and exits non-zero on a
  blocking one; every daemon but portald serves them at
  `GET /admin/einrichtung` (Cedar `read-config`; makod `AdminEinrichtung`).
- Deployment checklist: makod folds the reports of the daemons listed in
  `[[einrichtung.dienst]]` into one Ampel per area — identities, certificates,
  Bilanzkreise, access, reachability, format coverage — at
  `GET /admin/einrichtung/deployment` and the MCP tool
  `einrichtung_checkliste`, and flags two daemons naming different MP-IDs for
  one Rolle and Sparte. `just setup` prints it for the dev configs (or `--url`
  a running makod) and exits non-zero until it is ready. Guide: Einrichtung.
- makod findings: a Gas role under a `99…` BDEW-Codenummer or a Strom role
  under a `98…` DVGW-Codenummer blocks (BDEW-AWH Identifikatoren V1.2 Kap.
  2.2); an expired AS4 certificate blocks, and one inside `[as4]
  zertifikat_warnfenster_tage` (default 30) warns.
- makod: `POST /api/v1/probe/{command}` and the MCP tool `rehearse_command`
  rehearse a command before go-live — the door runs to its pre-send check and
  returns the verdict and each UTILMD it built, segment by segment with its MIG
  names and findings. Nothing is queued, sent or stored. Rehearsable: GPKE
  55001/55004/55016 and GeLi Gas 44001/44004/44016; anything else is a `422`.
  New Cedar action `RehearseCommand`, granted to `erp-operator` in
  `conservative.cedar`.
- makod: GeLi Gas Stammdatenänderung — `geli.stammdaten-aenderung.beantworten`
  answers an inbound Änderung (the 44115 to a GNB's 44112, UTILMD AHB Gas 1.2
  Kap. 5.10.1) with a code of its Codeliste; `geli.stammdaten-aenderung.senden`
  sends the GNB's 44112 and the LF's 44109 (Kap. 5.11.3), each held against its
  profile.
- Desk: English beside German (account menu, kept in the browser) across every
  view; the market's vocabulary stays German. `cargo xtask check-desk` refuses
  a German literal in a view or a `.ts` module.
- Desk: the Einrichtung view — makod's deployment checklist by area with each
  finding's setting path, manual link and source, refreshed every 15 s — and
  the Probelauf, which rehearses a message and shows its segments with their
  AHB names and the failing data element marked.
- Desk: list–detail layout (first on Fristen überschritten), phone width with
  the sidebar as a sheet, and `/config.json` beside the bundle naming the
  operator manual a finding links to (`handbuch`).
- agentd: `tool://agentd/quote_source` and `find_source` quote a rule verbatim
  by document, edition and chapter or § from the index `cargo xtask
  index-sources [--download]` builds out of the operator's `regulatories/`
  mirror and the EnWG/MsbG (`[quellen] index`). An address the index lacks is
  refused. Belegprüfung marks a rule `belegt` only when it quotes that address.
- agentd `[policy] agent_posture` (`advisory` default / `supervised`, with
  `klassifizierung_ref`): which specialist grants refuse startup. processd and
  agentd report their settings and `allow_insecure_no_auth` in the policy
  report.
- processd `[policy] msb_vorlauf_lesart` (`additiv` default / `wortlaut`):
  whether the Fristen of GPKE Teil 2 Kap. 3.5.1.2 Nr. 3 and Nr. 4 add up; each
  Sperrauftrag served by `GET /api/v1/sperr-orders` carries its `msb_fenster`.
- processd keeps the Antwortcode a counterparty answered with
  (`antwort_code`, `antwort_codeliste`, schema edited in place); `get_process`
  and `GET /obs/processes/{id}` return it with its BDEW wording `bedeutung`,
  and the Desk's Prozess card shows it.
- `mako_service::mcp` (feature `mcp`): the MCP revisions every server speaks
  (`REVISIONS` = 2026-07-28, 2025-11-25), the Streamable HTTP `service`, and
  under `testing` the conformance round trip every MCP server's tests drive.
- Guards in `just ci`: `check-config-findings` (no `bail!`/`ensure!` in a
  `Daemon::validate` or a findings collector) and `check-mcp-surface` (MCP
  revisions, session and capability rules). `check-frist-literals` reads EnWG
  and MsbG as sources too.

### Changed

- **Breaking:** `mako_service::Daemon::validate` returns `Vec<Befund>` instead
  of `anyhow::Result<()>`; the runner refuses the boot on a blocking finding
  and logs each warning. `mako_service::einrichtung::router` replaces
  `policy::router` and serves both routes. makod reports an adapter gap as a
  finding instead of panicking.
- **Breaking:** the eleven MCP servers speak revisions 2026-07-28 and
  2025-11-25 only (an older `initialize` settles on 2025-11-25) and hold no
  session: no `Mcp-Session-Id`, `GET /mcp` is `405`, any replica answers any
  request.
- **Breaking:** makod renders every outbound process message — UTILMD,
  ORDERS, ORDRSP, REQOTE, QUOTES, ORDCHG, INVOIC, REMADV, MSCONS, IFTSTA,
  INSRPT — in the release of its process's format version; an APERAK or
  CONTRL goes out in the release in force on the day it is sent. A process
  whose release is not mirrored is refused, not rendered in today's: a
  process started before 01.04.2026 cannot render ORDERS, ORDRSP, MSCONS or
  INVOIC, whose oldest mirrored profile is fv20260401.
  `mako-engine` `OutboxMessage::format_version` carries the process's format
  version; `FormatVersion::date` reads its Anwendungszeitpunkt.
- **Breaking:** the Strom Anmeldung 55001 body is typed
  (`mako_markt::commands::GpkeLieferbeginnAnmelden`): `transaktionsgrund`
  (`E01`/`E03`), `bilanzkreis`, `haushaltskunde`, `enfg_grundlage`/
  `enfg_grund` and `kunde` are required (UTILMD AHB Strom 2.2 Kap. 8.2), and
  the rendered 55001 is held against its profile before anything is written.
  processd `POST /api/v1/start-supply` requires them too
  (`TRANSAKTIONSGRUND_UNZULAESSIG`, `ANMELDEDATEN_UNVOLLSTAENDIG`,
  `ANMELDEDATEN_UNGUELTIG`); vertragd stores `enfg_grundlage`/`enfg_grund` and
  refuses a Strom component without them or a `lieferbeginn_anlass`
  (schema edited in place). `mako-gpke` `InitiateAnmeldung` carries
  `kundendaten`.
- **Breaking:** `mako-wim` `wim-geraeteubernahme`: the ORDRSP answer follows
  ORDRSP AHB 1.1b Kap. 4.9.2/4.10 — `ordrsp_antwort_pid` takes the
  `AntwortCode` (`ZB4`/`ZB5` → 19015, `E17`/`Z07` → 19016, so a `ZB5` leaves
  the Gerätewechsel open), `DispatchAntwort` takes `AntwortAngaben`
  (Ansprechpartner, Lieferadresse für Altgeräte, Eigentümer, each refused when
  missing or not in the column), the commands carry the ORDERS'
  `orders_nummer`, and `AntwortGesendet` states `abgelehnt`/`begruendung`.
  `edi-energy` `OrdrespBuilder` gains `execution_date`, `contact`,
  `involved_party` and `delivery_address`.
- **Breaking:** `eeg-billing` Beihilfevorbehalt: a fourth state
  `Eeg2023Verlaengert` (a recorded extension of the EEG 2023 approval
  C(2022) 9900 final, SA.102084, which ends 31.12.2026) keeps EEG 2023 to the
  extension's `gilt_bis`; `Genehmigt` is `Eeg2027Genehmigt`;
  `Beihilfegenehmigung.regelung` replaces `umfang`; `Fassung::fuer_periode`
  takes the approvals from `SettleInput::beihilfegenehmigungen`. einsd's
  `[[beihilfevorbehalt.genehmigungen]]` names `regelung = "eeg2023_verlaengerung"
  | "eeg2027"` and refuses `umfang`, an extension without its end, and two
  overlapping approvals.
- **Breaking:** `mako-pruefung` `AnmeldungMsb.msb_rahmenvertrag` is an
  `Option<RahmenvertragBefund>` and `mako-markt`
  `MsbRahmenvertragPruefung.befund` a `MsbRahmenvertragBefund`; processd's
  escalation names the Befund (`kein_vertrag`, `angeboten`, `beendet`, or a Gas
  contract to adapt per GeLi Gas 3.0 Tenor 15 Satz 2) instead of always
  „missing contract".
- **Breaking:** `mako-geli-gas` `GasStammdatenCommand::SendAenderung` takes the
  changed `stammdaten` and refuses an Änderung naming none (Bedingung `[92]`).
- **Breaking:** processd `get_process` is a typed MCP tool with an output
  schema (`ProcessProjectionView`, also for `list_processes_by_family`);
  `fruehester_sperrtermin_ohne_msb_zustimmung` takes a `MsbVorlaufLesart`.
- `mako-gpke` `gpke-supplier-change`: each Anmeldung answer (55002/55003/
  55078/55080) queues a `ProcessCompleted`, so the NB's marktd moves the
  supplier on its own answer.

### Removed

- **Breaking:** makod `[engine] deployment_roles`, `--deployment-roles` and
  `MAKOD_DEPLOYMENT_ROLES`: the engine roles come from `[deployment] rollen`
  and `[[party]]`. The old key is refused.

### Fixed

- A contract-started Strom Anmeldung 55001 lacked `SG4 STS+7`, `SEQ+Z01`,
  `SEQ+Z75` and the `SG12` Kunde, all Muss (UTILMD AHB Strom 2.2 Kap. 8.2), so
  the pre-send gate dead-lettered every one.
- An answer to a process started before the 01.10.2026 cutover goes out in
  fv20251001, not in the release in force on the day it is sent.
- WiM Geräteübernahme: a Gerätewechseltermin inside the Mindestvorlaufzeit
  (WiM Teil 1 Kap. 3.1.2 Nr. 1; AWH WiM Gas 2.0 Kap. 4.1.2 Nr. 1) is answered
  with ORDRSP 19016 `E17` instead of an APERAK; the ORDRSP 19001/19002/19015/
  19016 carry `BGM` `Z10`/`Z13`, `SG1 RFF+ON`, `DTM+203` and the parties their
  AHB column requires.
- makod: an inbound ORDRSP 19001/19002/19015/19016 reaches the ORDRSP adapter
  and is dead-lettered as a registered PID with no receiver (`NotDispatchable`),
  not as „expected ORDERS message".
- The Fall-b Lieferende (`E_0624` `A34`) reaches marktd: the NB's 55002 carries
  `lfa_lieferende` on its `ProcessCompleted`, and marktd opens the § 38 Abs. 1
  EnWG gap up to the Zuordnungsbeginn.
- agentd connects to every mako MCP server on 2026-07-28 (`McpClient::connect`,
  `server/discover` first) instead of negotiating down to 2025-11-25.
- productd prompts: an Angebot defaults to today + 14 calendar days, not „10
  Werktage"; the B2B prompt cites § 312g Abs. 1 BGB, not „§41 EnWG", for the
  missing cooling-off period; the dynamic-tariff prompt cites § 41a Abs. 2
  EnWG and names no clock time for the EPEX import.

## [0.30.0] — 2026-11-09

### Added

- marktd: `GET /api/v1/msb-rahmenvertraege/check` answers whether an
  MSB-Rahmenvertrag of a Sparte between an NB and an MSBN is concluded and valid
  on a day, `befund` naming why not; `mako-markt` gains
  `MarktdClient::msb_rahmenvertrag_check`.
- marktd: `GET /api/v1/malos/{id}/lokationsbuendel?stichtag=` serves the
  Lokationsbündel on a Stichtag, edges in either direction, and
  `PUT /api/v1/malos/{id}/lokationsbuendel-angaben` stores the NB's dated
  Angaben (ÜNB, NNA positions, OBIS Verwendungszwecke, Wertegranularität,
  technische Einrichtungen, normiertes Profil).
- makod: a MSB Strom deployment receives the ORDERS addressed to it —
  `gpke-sperrung-msb` takes the Anfrage Sperrung 17116 (3 WT; a lapse counts as
  Zustimmung, GPKE Teil 2 Kap. 3.5.1.2 Nr. 4), `gpke-datenabruf-msb` takes
  17004 / 17102 / 17113 (Ablehnung 2 / 1 / 3 WT), `wim-technik-aenderung` takes
  17011 with the MSB's 10 WT.
- GeLi Gas: `geli.stammdaten.anfrage.beantworten` answers the Kap. 5.12
  Antworten — the GNB's 44142 (Stammdatenänderung), 44157 (Prognosegrundlage)
  and 44181/44182 (Marktlokationsstruktur) from marktd's record on the
  Änderungsdatum, the LF's 44138 and 44151/44152 from the facts its command
  states; the code selects the column, its PID and Codeliste, and unreadable
  master data is refused (`503` / `422`) with nothing sent.
- marktd: `malo_netznutzungsdaten` holds the Turnusablesung and the
  Netznutzungsvertrag / Zahler (`KUNDE` only under `KUNDE_NB`).
- mako-pruefung catalogues `E_3013`, `E_3026` and the Codelisten `G_0034`–`G_0036`,
  `G_0038`–`G_0040` under their own numbers.
- `mako_fristen::antwort` rows for 17004, 17102 and 17113; the Meldepflicht
  catalogue adds 55037 (LF-Zuordnung bei EEG-/KWKG-Anlagen) and 55038.
- `edi-energy`: `OrdersBuilder::leistung` and `OrdersBuilder::positionszeitraum`.
- makod counts every inbound AHB finding by class
  (`makod_inbound_findings_total`) and every Formatbedingung finding by number
  (`makod_formatbedingung_findings_total`); a Formatbedingung finding maps to
  APERAK `Z35` with the MIG segment as Ortsangabe (APERAK AHB 1.1 Kap. 2.1.2,
  4.3), and the door can refuse an AHB-Fehler per class before any workflow
  runs — no class is refused until its counts are explained.
- accountingd pays the Marktprämie by the same chain rule as the Vergütung,
  books a payout on the Kontokorrent when its pain.002 confirms it (`ACSC`,
  final), and records a plant operator's repayment
  (`POST /api/v1/eeg/rueckzahlungen`), which takes the chain off
  `GET /api/v1/eeg/rueckforderungen`.

### Changed

- edmd runs on krafka 0.28. The Kafka ingest consumer leaves its group on
  every exit, so a reconnect or the next instance takes the partitions at once
  rather than after the session timeout, and a commit refused for a rebalance
  in flight is retried after the next poll instead of reconnecting. The
  `[kafka_ingest]` keys are unchanged.
- **Breaking:** `mako_engine::payload` types (`UtilmdPayload`, `AperakPayload`,
  `MaloIdentifiedPayload` and their nested types) refuse unknown keys, and
  `PendingOutbox::new` refuses an undeclared key in debug builds
  (`payload::undeclared_key`): a key no renderer reads is no longer dropped in
  silence. `check-event-payloads` requires the attribute and keeps these types
  out of event and state enums.
- **Breaking:** `mako_geli_gas::GasAntwort` is removed; `SendAntwort { antwort_code }`
  is checked against the column's Codeliste (`ANTWORT_CODELISTEN`),
  `ReceiveAenderung` gains `vertragsbeginn`, `vorgangsnummer`, `dokumentenart`,
  `SendAenderung` gains `vertragsbeginn`.
- **Breaking:** the GeLi Gas Anmeldung 44001 is sendable: `geli.lieferbeginn.anmelden`
  reads `mako_markt::commands::GeliLieferbeginnAnmelden`, refuses unknown keys,
  requires the contract's facts (`transaktionsgrund`, `bilanzkreis`,
  `abrechnungsintervall_monate`, `haushaltskunde`, `netznutzungsvertrag`,
  `netznutzung_zahler`, `gemeinderabatt_prozent`, `kunde`, `ablesekarte`) and
  renders `IMD++Z36+Z12`, `RFF+Z18 DTM+Z20`, `CCI+++Z15/Z18`, `CCI+++Z88`,
  `SEQ+Z12`, `NAD+Z09/Z04/Z05` (UTILMD AHB Gas 1.2 Kap. 5.6), passing the
  pre-send gate before the process is spawned. processd `start-supply-gas`
  takes the facts and refuses `ANMELDEDATEN_UNVOLLSTAENDIG` /
  `ANMELDEDATEN_UNGUELTIG` / `TRANSAKTIONSGRUND_UNZULAESSIG`; an absent
  `transaktionsgrund` no longer reads as `E03`. vertragd `vertragskomponenten`
  gains `lieferbeginn_anlass`, `netznutzungsvertrag`, `netznutzung_zahler`,
  `gemeinderabatt_prozent`, and a GAS component registered at the NB is
  refused without them or without the Kunde's name and address.
- **Breaking:** `zaehlpunkt` is removed from the GeLi Gas LF Anmeldung,
  Abmeldung and Kündigung (workflow, makod, processd, vertragd): the Gas UTILMD
  names the Marktlokation alone in `SG5 LOC+172`.
- **Breaking:** marktd's MSB-Rahmenvertrag registry covers both Sparten:
  `msb_rahmenvertraege_gas` is `msb_rahmenvertraege` with `sparte` in the key
  and `nb_mp_id` for `gnb_mp_id`, the routes move to
  `/api/v1/msb-rahmenvertraege`, the Cedar actions to `read-msb-rv` /
  `write-msb-rv`, and two contracts of the same parties and Sparte cannot cover
  one day; `mako-events` `markt::MSB_RAHMENVERTRAG_UPDATED`
  (`de.markt.msb-rahmenvertrag.updated`) carries `sparte`.
- **Breaking:** processd confirms an Anmeldung MSB (55042 / 44042) only on an
  `abgeschlossen` MSB-Rahmenvertrag of the order's Sparte with the MSBN, valid
  on the Zuordnungsbeginn, and escalates otherwise — a known Marktpartner is no
  contract; a Gas contract still in Fassung BK7-17-026 escalates from
  01.10.2026 (GeLi Gas 3.0 Tenor 13–15). A deployment escalates every
  Anmeldung MSB until its contracts are loaded.
- **Breaking:** a GeLi Gas Anfrage zur Stammdatenänderung (44139/44140) opens the
  NB's process with its 10-WT window (AWH GeLi Gas V1.2 Kap. 4.4.2 Nr. 2)
  instead of being answered at once; `GasStammdatenCommand` gains
  `SendAnfrageAntwort`, and `ANFRAGE_ANTWORT_PAIRS` answers 44165 and 44166
  with 44167.
- **Breaking:** `gpke.geschaeftsdatenanfrage.beantworten` builds the 55035 from
  marktd's Stammdaten and Lokationsbündel on the Stichtag and no longer takes
  `stammdaten`; 55095 and 55060 are refused naming the groups not yet
  assembled.
- **Breaking:** `geli.datenabruf.anfragen` requires `melo_id` and
  `zeitspanne_von`, and refuses a Zeitspanne not yet ended or ended more than
  12 months ago (GeLi Gas 3.0 Kap. 4.2); the ORDERS 17103 carries its full
  Prüfschablone, `SG29 DTM+163/164` included.
- **Breaking:** `mabis-billing` closes the KBKA clearing window on its own
  deadline; the BKA close leads to `KbkaOffen`, which still takes versions
  (BK6-24-174 Anlage 3 Kap. 9.7.1).
- **Breaking:** `mako_fristen::meldung::meldepflicht` is removed for
  `meldepflichten_for`; `Meldepflicht::due_at` takes the Zuordnungsbeginn.
- **Breaking:** `GpkeModule` registers no LF or NB PID for a MSB-only role set;
  `gpke-sperrung` no longer lists 17116.
- **Breaking:** `edi-energy` `Bgm::pruefidentifikator` is removed — `BGM` DE
  1004 is a Dokumentennummer on most messages; the Prüfidentifikator is read
  through `detect_pruefidentifikator` alone.
- The GNB side of ORDERS 17103 registers `brennwert_zustandszahl_due` from the
  Anfrage's `DTM+164`; 17104 registers the 1-WT Geschäftsdatenanfrage window
  and spawns without `LOC+172`.
- The MaBiS Erstaufschlag is judged on the Berlin receipt day.
- `check-frist-literals` refuses an integer Werktage count in code;
  `check-vorlauf-consulted` ignores comments; `validate-profiles` refuses a
  `RETIRED_PIDS` entry naming the wrong release.
- **Breaking:** every processd `[[lf.bilanzkreise]]` row names its `sparte`
  (`strom` / `gas`), and every Bilanzkreis lookup — the 55607, the E/G
  Zustimmung, the start-supply default — reads only its own Sparte's rows, so
  a supplier of both never names a Strom Bilanzkreis on a Gas message or the
  reverse; startup refuses two rows for one Sparte and Bilanzierungsgebiet, an
  `eeg`/`kwkg` list on a Gas row, and an `eog_versorgungsart` outside
  `ZC9`/`ZD0`/`ZE3`.
- processd: a queued E/G Bestätigung whose Bilanzkreis, Versorgungsart or
  Abrechnungsintervall did not resolve is released with the operator's —
  `bilanzkreis`, `versorgungsart`, `abrechnungsintervall_monate` on the
  decision (REST and MCP), checked against what the segment admits; the
  resolved ones stay frozen, and the view lists the rest with their admissible
  values (`fakten_freigeben` / `fakten_ablehnen`). The answer contracts of
  `gpke.eog.bestaetigen` and `geli.eog.bestaetigen` name these facts, so a
  release without them is refused before anything reaches makod.
- Desk: a Freigabe asks for the facts processd lists, in its view and in ⌘K,
  and sends nothing until they are given.
- **Breaking:** processd's automatic Bestätigung EoG Gas 44014 carries its
  `bilanzkreis` (the `[[lf.bilanzkreise]]` row of the Marktlokation's
  Bilanzierungsgebiet) and `abrechnungsintervall_monate` from the new `[lf]
  eog_abrechnungsintervall_monate` — 1, 3, 6 or 12 (UTILMD MIG Gas G1.2) —
  refused at startup when `eog_auto_respond` is on without it; makod reads the
  44014 as `mako_markt::commands::GeliEogBestaetigen`, refuses undeclared keys
  and takes its Stammdaten from marktd; a queued E/G answer freezes the facts
  that resolved.
- **Breaking:** the outbound UTILMD answers pass their AHB profile, held by
  a sweep test: the Bestätigung EoG 44014, 55052,
  55604/55605 and 55608/55609; every Gas answer restates the Anfrage's `STS+7`
  and `RFF+TN` and names its `STS+E01` Codeliste, which every one left
  empty. 55602/55603 are refused at
  the door naming the Muss data no command holds.
- **Breaking:** the ORDERS 17001/17009 Termin is read from `DTM+203` as the
  German day it begins; processd's `wire_date::parse` takes the Sparte and
  reads a `303` stamp the same way.
- **Breaking:** accountingd's `run-payout` and the Rückforderung list are the
  NB's (EEG payouts are the Netzbetreiber's, § 19 Abs. 1 EEG 2023), no longer
  LF's/MSB's; the MCP tool `list_overdue` takes `limit`, which is what its
  `days_overdue` parameter always did.
- **Breaking:** einsd announces every decided settlement — `kein_anspruch`,
  `foerderung_beendet`, `sanctioned`, `jahreskontingent_erschoepft`, a zero
  included — and numbers each period's receipts (`ketten_folge`, on the
  event); accountingd orders a chain by that number, not the event time, and
  refuses an event without it.
- **Breaking:** `gpke.kuendigung.anmelden` and `geli.kuendigung.anmelden`
  take `lfa_mp_id` and send to that Altlieferant — the 55016 with
  `STS+7++E03` and its Lokationsart; the Gas body is
  `mako_markt::commands::GeliKuendigungAnmelden` and refuses an undeclared key.
- **Breaking:** processd's `POST /api/v1/end-supply` and `/end-supply-gas`,
  makod's `gpke.lieferende.anmelden` and `geli.lieferende.anmelden`
  (`GeliLieferendeAnmelden`) take a required `transaktionsgrund` (Strom: an
  optional `transaktionsgrund_ergaenzung`); vertragd states it from the
  Kündigungsgrund (`UMZUG` → `E01`, every other → `ZT5`).
- **Breaking:** `gpke.eog.bestaetigen` requires `bilanzkreis` and
  `enfg_grundlage` (`enfg_grund` beside `ZF9`, `[463]`) and refuses a missing
  fact by name; `EogCommand::Anmelden` takes a `vorgangsnummer`,
  `ReceiveAnmeldung` one read from `IDE+24`, `SendAntwort` the
  Gruppenzuordnung, the EnFG facts and the `SG12` Stammdaten.

### Fixed

- processd cited the Zuordnungsermächtigung by a paragraph sign; MaBiS
  (BK6-24-174 Anlage 3) has Kapitel, not §§ — it is Kap. 10.2.1, and
  `check-known-wrong` refuses the paragraph form.
- The Kündigung went to the grid operator: the GPKE 55016 and the GeLi Gas
  44016 are „LFN an LFA" (GeLi Gas 3.0 Kap. 3.1), and the Gas door resolved
  the GNB from the MaLo cache for every Anfrage. A test over the command
  registry holds every door whose AHB column reads „LFN an LFA" to the
  Altlieferant.
- The Abmeldung carried no `SG4 STS+7`, which its column makes Muss — the
  55004 with a Lokationsart Ergänzung (UTILMD AHB Strom 2.2 Kap. 5.4), the
  44004 per UTILMD AHB Gas 1.2 Kap. 5.5, `[2061]` — so the pre-send gate
  dead-lettered every one. makod takes the Strom Ergänzung from the MaLo's
  `energyDirection` unless the caller names `ZW5`/`ZAP`; under
  `ZG9`/`ZH1`/`ZH2` both name the confirmed Beginn as `DTM+92` (Gas
  Bedingungen `[7]`/`[11]`); the GPKE Abmeldung and Kündigung and every GeLi
  Gas LF Anfrage are held against their profile before they are written.
- The profile importer read a citation inside a Bedingung as that condition's
  definition: „Bedingungen [266] ∧ [479] an der Segmentgruppe …" gave `[479]`
  the rest of `[2010]`'s sentence and cut `[2006]`–`[2010]` and `[2018]` short
  in the UTILMD Strom profiles, so a valid 55004 for an erzeugende
  Marktlokation (`ZW3`) failed its own profile. A `[n]` after „Bedingung(en)",
  an operator or another citation is text; both profiles are re-imported.
- The Strom Bestätigung EoG 55014 carries every group its column makes Muss
  (UTILMD AHB Strom 2.2 Kap. 8.6, S. 124–140) and passes the pre-send gate: the
  55013's Transaktionsgrund with `ZW4`, `SG6 RFF+TN`, the Bilanzkreis as `SG8
  SEQ+Z79` Produktpaket, `SEQ+Z01` with the Gruppenzuordnung and the
  Versorgungsart `CCI+Z36` (the new `UtilmdPayload::versorgungsart`), `SEQ+Z75`
  with the Grundlage nach EnFG, and the `SG12` Kunde des LF with his
  Korrespondenzanschrift — the Gruppenzuordnung and the Kunde from marktd. The
  55014 and 55015 name no `SG5` Lokation, which their column does not list, so
  the NB finds its process by the answer's `RFF+TN`
  (`mako_gpke::eog_nb_vorgang_key`) — the 55013's Vorgangsnummer, which
  `gpke.eog.anmelden` draws and registers. The 55013 adapter reads the
  Transaktionsgrund from `STS+7` `C556`, where it rides, not DE 4405.
- processd's E/G Strom Zustimmung states its Grundlage nach EnFG: the
  operator gives it on the Freigabe as `enfg` (`ZG0`, `ZG1` or
  `ZF9+<ZU5…ZV3>`, listed with the AHB's wording in `fakten_freigeben`, the
  Desk and the MCP queue actions), and processd sends it to makod as
  `enfg_grundlage`/`enfg_grund`. No setting states it — it is a fact about the
  Kunde — so every Strom E/G Zustimmung is queued. **Breaking:** the
  `gpke.eog.bestaetigen` answer contract requires `enfg`.
- Adapters read an Antwortcode where the MIG puts it: the GPKE Rückmeldung
  reads `STS+E01` from `C556` (DE 4405 is empty, so an `A02` read as
  `Uebernommen`), and the MaBiS Ablehnung 19204 from `SG2 AJT` (an ORDRSP has
  no `STS`, so every 19204 was refused). `cargo xtask check-sts-codes` refuses
  a `status_code` read and a raw `STS` read outside the IFTSTA readers.
- The Vorgangsnummer makod draws for a Beendigung der Zuordnung fits `IDE`
  DE 7402 (`an..35`); it was 36 characters. Every door draws it through one
  helper, held against the UTILMD MIGs' bound by a test.
- The NB reads the E/G's Bilanzkreis from a 55014's Produktpaket `SEQ+Z79
  CAV+ZV4` and records it on the Zuordnung.
- edmd's Kafka ingest skips a record whose content is refused (an unknown
  `sparte`, `source` or `quality`, or an unparseable interval) and commits past
  it, as the operator guide states. Treating the refusal as a storage failure
  redelivered the record without end and held back every record behind it on
  the partition; `kafka_ingest::` in edmd's integration suite pins it.
- `check-command-constructors` read a test module kept in its own file
  (`#[cfg(test)] mod name;`) as shipped code, so a variant only a test
  constructs passed as wired; such a file is now test code, as an inline
  `#[cfg(test)]` module is.
- The GeLi Gas Antworten auf Änderung (44111, 44115, 44119, 44121, 44124,
  44161, 44176) carried no Antwortcode — it rode a payload key no renderer
  read; they send `SG4 STS+E01` with their column's Codeliste (`G_0016`,
  `G_0019`, `G_0022`, `G_0023`, `G_0025`, `G_0026`, `G_0027`, `G_0030`), the
  column's `STS+7` and `RFF+TN`, and 44176 and the outbound Änderungen send
  `DTM+92` and `DTM+157`. Fifteen more producers in GeLi Gas, GPKE, WiM and
  MaBiS wrote keys no renderer read; among them the GPKE Rückmeldung now
  sends its `A01`/`A02` and the EoG 55014/55015 its `A09` or `E_0615`
  Ablehnungscode in `STS+E01`.
- makod: the REMADV (GPKE and WiM) and INSRPT adapters read the
  Prüfidentifikator from `BGM` DE 1004, so every conformant message carrying it
  in `RFF+Z13` was refused; the 31011 adapter likewise.
- makod: the GNB answers a Gas Sperr-/Entsperrauftrag (17115/17117) within
  1 WT, not 10 — no BK7-24-01-009 Sperrprozess exists; INVOIC 31011 / 31007 /
  31008 / 31010 are due at their `DTM+265` Zahlungsziel and refused without
  one; an outbound Beendigung 17006 waits its 8 WT, not 5.
- makod: ORDRSP 19007 / 19102 / 19114 find their process by `SG1 RFF+ON`, not
  by a Lokation the ORDRSP does not carry; 19007 resumes `gpke-datenabruf`.
- marktd: the MSB-Rahmenvertrag `PUT` stores the contract and its CloudEvent
  in one transaction.
- A WiM MSB-Wechsel answer reused the order's Vorgangsnummer as its own; an
  ORDERS 17001 Geräteübernahme was always read without its Termin.
- An EEG plant account owing money back could be dunned and handed to the
  Sperr sequence; an account an EEG receipt was booked to is never an Offener
  Posten, never dunned and never in a Sperr phase.
- The door's `Z29`/`Z39` Fehlermeldung never rendered: the validator's
  typographic quotes and dashes are outside UNOC. `FTX` text is mapped into
  UNOC and capped at 512 characters.
- An EEG period re-decided lower or to nothing was never claimed back, and a
  § 52 EEG 2021 reduced Vergütung or a final KWKG month was never paid at all.

## [0.29.0] — 2026-11-08

### Added

- **The assistant at work** (Desk, agentd): a question's reads stream in as a
  trail, one line per read with its source chip, and fold into „n Quellen
  gelesen ▸"; Send becomes Stop and Esc stops the run; each answer sentence
  carries its sources' numbers and focusing one outlines the row it cites; a
  question left mid-answer rides along as a pill. agentd serves the stream
  (`GET /api/v1/runs/{run}/schritte`, Server-Sent Events read from the run's
  journal, resumable by `Last-Event-ID`) and the stop (`POST …/stopp`); no
  service is read after a stop.
- **⌘K acts on what it finds** (Desk): an identifier or the focused entry opens
  its actions — ↵ primary, ⌘↵ secondary — with their parameters in place, the
  answer code limited to its tree's codes, prefilled from the assistant's
  waiting proposal and marked as the assistant's until changed.
- `just desk-budgets` (first streamed step ≤ 1 s, ⌘K actions and a keyboard
  decision's INP ≤ 100 ms at p95) and `just desk-axe` (WCAG 2.2 A/AA, light and
  dark, reduced motion) run in the Desk's CI job.
- **The EnFG Belastungsausgleich**: einsd books the EEG/KWKG payments
  accountingd made (`ACSC`-settled payouts and Aufrechnungen) per ÜNB, month
  and EnFG head, reconciles them to the cent and produces the § 50 Nr. 1 EnFG
  Mitteilung with the § 72 EEG 2023 items, naming every item it does not hold
  (`/api/v1/enfg/ledger/{year}/{month}`, `/api/v1/enfg/mitteilung/…`).
- marktd serves a Marktlokation's UTILMD Stammdaten for a Stichtag
  (`GET /api/v1/malos/{id}/utilmd-stammdaten`) and stores the NB's
  Netznutzungsdaten; the Anmeldung EoG 55013/44013 is filled from them and
  passes its AHB profile, a missing fact refused by name.
- A GNB records the LF's answer to its own GeLi Gas request (44008/09,
  44011/12, 44014/15) with its code and tree.
- The Verlauf words every remaining answer code: the Geschäftsdatenanfrage
  refusals (`E_0441`/`E_0443` catalogued), the Listenabgleich
  Gesamtablehnung, the Weiterverpflichtung and the GeLi Gas GNB answers.
- productd's quotation and the Gas/Fernwärme invoice state the § 4 Abs. 1
  CO2KostAufG price, the invoice also the § 3 Abs. 3 amount; a quotation for a
  year whose figure is unpublished omits it and says so.
- The project's Cyber Resilience Act position is published (compliance page
  „CRA and AI Act"): outside the scope of Regulation (EU) 2024/2847, as not
  supplied in a commercial activity (Art. 2(1), 3(22), recitals 15 and 18);
  `SECURITY.md` states it and how a vulnerability is reported.
- `mako_service::json_from_value` reads a value as `Json` reads a body.

### Changed

- **Breaking:** edi-energy refuses a bare `CCYYMMDD` in a `303` DTM
  (`Error::DtmNotAnInstant`) instead of padding it to UTC midnight;
  `ReceiptContext::transmission_date` is `transmission_datetime`.
  `mako_fristen::tagesbeginn_utc` / `tag_des_beginns` convert between a German
  process date and its UTC instant per Sparte.
- **Breaking:** every Desk decision — a market message included — is held for
  undo (countdown ring, ⌘Z) and asks no confirmation, in its view as in ⌘K.
- **Breaking:** agentd records who starts a run; a run a person started is read
  and stopped only by them (`403 not_the_starter`); a run nobody started stays
  readable under `api:run.read`.
- **Breaking:** `energy-billing` refuses a billing period across a USt Stichtag
  or a BEHG year boundary, naming the Stichtage; billingd's pinned `[rates]
  mwst_rate` waives none. VPP settlements take the statutory VAT rate.
- **Breaking:** a Gas or Fernwärme invoice whose year has no recorded § 4
  CO2KostAufG price is refused (`RATE_REFUSED`) — 2027 until the UBA's figure
  is recorded. productd reads the BEHG regime from billingd's `[policy]
  behg_regime` and refuses its own key.
- **Breaking:** accountingd pays an EEG correction as the difference to what
  its chain (plant, billing month) was paid; a lower one is listed by
  `GET /api/v1/eeg/rueckforderungen`. The receipt events carry `receipt_id` and
  `korrektur_von`; `POST /api/v1/eeg/payouts/run` requires the billing period.
  accountingd refuses `auto_payout` without a valid `debtor_iban`.
- **Breaking:** a marktd Zählzeit window may cross midnight and belongs to the
  day it opens on; a SOMMER/WINTER window carries its season's days
  (`saison_von`/`saison_bis`, `MM-DD`, from the Preisblatt); the tariff zone
  resolves against the instant's day, register and season, and windows of
  different zones over one instant are a `422`.
- **Breaking:** a vertragd contract component carries its `bilanzkreis`
  (an X-type EIC for Strom) and its supply bodies are processd's request types;
  a 4xx refusal dead-letters at once.
- **Breaking:** the EoG commands take only `malo_id`, `gv_mp_id`,
  `process_date` and `transaktionsgrund` — makod reads the Stammdaten from
  marktd — and each Sparte's NB side is keyed apart (`nb-anfrage:` /
  `gnb-anfrage:{MaLo}`), so a combined NB+LF deployment runs both sides.
- **Breaking:** the GeLi EoG answer is validated against `E_3008`, and the GeLi
  answer PIDs a GNB receives route only with the `Nb` role.
- **Breaking:** `check-tool-grants` refuses any grant to a tool whose server
  does not declare `read_only_hint = true`; `check-malo-ids` refuses an
  EIC-shaped token of any length but 16.

### Removed

- **Breaking:** `mwst_rate_override` on the VPP request and the
  Aggregatorvertrag; the portal identity's `rolle`.

### Fixed

- **Every UTILMD process date left as UTC midnight**: Beginn, Ende and
  Bilanzierungsbeginn are now the UTC instant their German day begins —
  `2300`/`2200` Strom, `0500`/`0400` Gas (Allgemeine Festlegungen V6.1d
  Kap. 3.1) — and inbound ones are read back to the German date; the ESA
  REQOTE/ORDERS/QUOTES/IFTSTA dates likewise. An Abmeldung 55004/44004 was
  read with an empty date. PRICAT/UTILTS wrote a malformed `+0000` zone.
- No vertragd contract activation reached the NB: every Lieferbeginn body
  carried keys processd refuses. The Gas Lieferende sent the wrong fields.
- accountingd paid an EEG correction in full on top of the original and paid a
  negative settlement out as a positive amount.
- billingd and outputd taxed a cross-border supply as domestic; they refuse it
  (`CROSS_BORDER_SUPPLY_UNSUPPORTED`, `EXPORT_SUPPLY_UNSUPPORTED`).
- billingd credited the 2026 nEHS auction price to § 4 CO2KostAufG.
- The Desk: ↵ on a focused answer code in ⌘K sent nothing; ⌘K's search lost
  letters over views with letter shortcuts; the hold's ring never emptied; an
  Überblick tile showed „NaN" for a figure its service did not return; content
  scrolled into view could stop under the sticky top bar; the sidebar kept the
  previous view marked after navigating.

## [0.28.0] — 2026-11-07

### Added

- **Every answer explains itself**: an event that is a market answer
  states its Antwortcode and Codeliste (`EventPayload::antwort`), stamped on
  the envelope beside the `Verlauf`; makod's `get_process_history` returns
  `antwortcode`, `codeliste` and the BDEW's `bedeutung`, resolved by
  `mako_pruefung::codes::lies` through the tree the list belongs to (an `S_`/
  `G_` Codeliste included) and never from another tree; the Desk's Verlauf
  shows code and wording on the message line; desk-assistant 1.4.0 explains a
  refusal from that wording. processd's `anmeldung_decisions` keeps the
  `pruefschritt` a refusal stopped at. `check-event-verlauf` refuses a message
  event in a file that keeps an answer code and states none.

- accountingd books through **booking drafts**: every ledger entry is staged in
  `booking_drafts` in the transaction of the business change that causes it —
  a dunning case and its Mahngebühr, a bank row with its `bank_import_log` entry
  and event, a Jahresabschluss and its refund, a SEPA reversal, an interest
  charge, an Abschlagsforderung and its Verrechnung — and recorded after the
  commit; a recovery worker books what a crash left open, exactly once. A
  booking the ledger refuses for good is **parked** with its code, listed by
  the MCP tool `list_parked_bookings` and the Lieferant's Heute in the Desk, and
  resolved by `POST /api/v1/bookings/{key}/rebook` or `/discard`. In the Desk
  a geparkte Buchung reads in plain German with its Beleg and refusal, is
  rebooked on the date the service suggests or discarded with a Grund, each
  confirmed, and counts on the Überblick.
  `cargo xtask check-ledger-drafts` refuses a ledger write outside a draft and a
  cent amount formatted through `f64`.
- `[database] migration_url`: the runner migrates as the owning role and grants
  `url`'s role data access without DDL. accountingd grants its runtime role
  exactly doubleentry's list, so the journal cannot be rewritten by the process
  that writes it. The dev and o2c configs run accountingd as `accountingd_app`;
  **recreate the dev database volume** so `dev/init-db.sh` creates the role.

- The assistant is in every decision: a parked booking gets a waiting proposal
  like a Freigabe and a Rechnungsdisput — `neu_buchen` on the first open day,
  or `verwerfen` when accountingd's ledger shows the same Beleg already booked
  (`list_ledger` lines carry their `beleg`; MCP `get_parked_booking`). Every
  Heute item with an Anker answers „Warum?" in place. agentd's catalog reports
  each skill's last 30 days from agentplane's track record (`bilanz`), shown on
  the Beipackzettel, beside every proposal and as an Überblick tile — a share
  only from five verdicts.

### Changed

- **Breaking:** `EventEnvelope`/`NewEvent` carry `antwort`; the LF Anmeldung
  workflows' `HandleAntwort` and `AntwortReceived` (`gpke-lf-anmeldung`,
  `geli-gas-lf-anmeldung`) carry the inbound `STS+E01` as `antwort`, and their
  `ProcessCompleted` payload adds `antwortcode` and `codeliste` (Gas also
  `reason`).
- **Breaking:** accountingd's ledger is doubleentry 0.9 in schema `ledger`
  (0.7 used `doubleentry`; no migration — 0.9 refuses an older ledger by
  name).
  Periods are calendar months from 2015-01; `POST /api/v1/periods/{id}/seal`
  takes no body and seals every open month through `id`; `GET /periods/seals`
  reports `verified` (a full audit) instead of `chain_valid`; the proof routes
  return doubleentry 0.9's proof shapes; a clearing is one matched pair, a
  Zahlungszuordnung's pairs are cleared in one transaction, and a clearing is
  reset by its position (`POST /api/v1/clearings/{position}/reset`). A ledger
  refusal answers `422` with code `ledger.<n>` (`409` for a reused key), an
  unavailable ledger `503`.
- **Breaking:** `Daemon::migrate` takes the daemon's config.
- **Breaking:** Rust **1.95** (meterstore 0.16's MSRV); `rust-toolchain.toml`,
  the workspace `rust-version` and the builder image move with it.
- sqlx **0.9**, one workspace dependency (rustls on aws-lc-rs, the provider
  meterstore and doubleentry use). SQL built at runtime goes through
  `mako_service::sql::dynamic`, the one `AssertSqlSafe`;
  `cargo xtask check-dynamic-sql` holds every file to its listed count and
  reason.
- edmd on meterstore **0.16** (DataFusion 54, iceberg 0.11): meterstore opens
  its own pool (`edmd-meterstore`, 10 connections — count it against
  `max_connections`). A GDPR erasure commits edmd's own rows first and then
  destroys the subject mapping in meterstore's transaction; a failure between
  the two leaves the request recorded and re-running completes it.
- agentd on agentplane 0.60: a skill's track record (runs by outcome, each
  person's latest verdict per metric) under
  `/api/v1/oversight/capabilities/{capability}/track-record`, granted to the
  roles that give verdicts. **Recreate an existing agentd PostgreSQL store**:
  agentplane adds two tables.
- accountingd: an Abschlag Verrechnung reads which advances were received
  before its own credit is booked, so an unpaid advance is no longer stamped
  as absorbed; every money amount in an event or MCP answer is formatted from
  integer cents.

- `check-known-wrong` also refuses a spec requirement or success-criterion id
  and a milestone named in parentheses or after „spec" in a tracked file.
- **Breaking:** `mako_bo4e_decimal_from_json_number_total` is
  `mako_bo4e_fractional_json_number_total`, counted by the BO4E gate
  (`mako_markt::bo4e::decode`) instead of `rubo4e`: it counts the fractional
  JSON numbers an inbound BO4E payload carries, on every daemon that decodes
  through the gate. makod no longer exports it; its BO4E reads do not cross
  the gate.
- `rubo4e` 0.15 (no `sqlx` feature: marktd binds identifiers as TEXT and
  parses them back) and `en16931` / `en16931-formats` 0.10: a missing required
  term in a received e-invoice is fatal, and sub-invoice lines, CII payment
  means and BT-89 are read and written in full.

### Fixed

- makod read a GeLi Gas answer to the LFN by the wrong PIDs: 44003 (Ablehnung
  Anmeldung) counted as accepted and 44002 (Bestätigung) as refused, so a
  refused gas Anmeldung activated supply; 44017 was refused as well. Acceptance
  is `LF_ANMELDUNG_BESTAETIGUNG_PIDS` (44002, 44005, 44017), held by a test
  that renders, parses and adapts both answers.

## [0.27.0] — 2026-11-07

### Added

- Desk: a Rechnungsdisput is decided in Heute — Beilegen held for undo,
  Ablehnung senden (a REMADV) after the confirm — and so is a Prüfposten: a
  held invoice released after the confirm, one under review marked „Geprüft"
  on a hold. The assistant's waiting proposal covers disputes, belegt only when
  the cited check result names the finding it rests on. A disputed invoice is
  titled by its Rechnungssteller's name and Rechnungsnummer, and every finding
  by its German name (`FindingKind::bezeichnung`), never the checker's
  identifier.
- marktd `partner_namen` names up to 200 Marktpartner by MP-ID in one typed
  read; marktd's MCP contract is pinned by `mcp.snapshot.json`, and the Desk's
  gateway routes marktd.
- Desk Überblick: Dead Letters for Netz (with a new Dead-Letters list),
  Rechnungsprüfung and Rechnungsdispute for Lieferant, überfällige
  Ableseaufträge for Messstelle — each counting what its Heute source lists.
- makod's door answers every inbound message the APERAK AHB 1.1 owes an
  answer, in the same write as what it records:
  - a processed Strom message whose workflow sends none: the
    Anerkennungsmeldung (§ 2.2, § 2.4) — about thirty Strom workflows answered
    nothing;
  - a failed AHB check: `Z29` / `Z39`, every AHB-Fehler in its own `SG4 ERC`
    group with its MIG segment name as Ortsangabe (§ 2.1.1), in both Sparten;
  - a Prüfidentifikator no Marktrolle here processes: `Z31` (Kap. 4.3);
  - a follow-up no process takes, where the PID-Übersicht marks the
    Zuordnungsprüfung `V`: `Z33` (§ 2.1.3) — or, under the new policy
    `[policy.ingest] unbekannter_vorgang = "zur_pruefung"`, a dead letter for
    a person, for a cutover from another MaKo system.

  mako-engine adds `RunOptions::acknowledgement`,
  `Workflow::APERAK_AFTER_RECEIPT` and `DeadLetterSink::reject_answered`;
  `pid-overview.json` carries the PID-Übersicht's Zuordnung columns.
- `mako_fristen::APERAK_STROM_ALLGEMEIN_LABEL`: the delivery window of a
  Strom message that is not a UTILMD or ORDERS, the next Werktag 12 Uhr
  (APERAK AHB 1.1 § 2.4.1). mako-engine's `RunOptions` carries `received_at`
  and `delivery_windows`; an outbox entry its `occurred_at`.
- agentd pins its skill catalog in `catalog.snapshot.json`, so a grant, model or
  trigger added to a manifest changes the snapshot in the same commit;
  `mako_service::mcp_snapshot::compare_json` pins any served JSON contract.

### Changed

- **Breaking:** makod derives every inbound message's APERAK window in one
  place and registers it on spawn and resume — Strom always, Gas only beside a
  Verarbeitbarkeitsfehlermeldung; the GPKE, GeLi Gas and WiM workflows no
  longer register it themselves. `SupplierChangeCommand::ReceiveUtilmd` and
  `NeuanlageCommand::ReceiveAnmeldung` lose `received_at`; the adapters and
  `dispatch_dvgw` / the Redispatch entry points take the receipt instant.
- **Breaking:** agentd's waiting proposal is keyed by kind:
  `GET /api/v1/vorschlaege?freigabe=…&disput=…` answers per kind, admission is
  `vorschlag:<kind>:<id>`; desk-assistant 1.2.0 reads invoicd `get_receipt` and
  `get_check_result`.
- **Breaking:** invoicd `list_disputes` adds `abgesendet`, `rechnungsnummer`
  and `befunde` (each with `bezeichnung`, as in `get_check_result`);
  `resolve-dispute` records the caller as `dispute_resolved_by`, required beside
  `dispute_resolved_at`.
- **Breaking:** edi-energy's `Abweichungsgrund` gains `erlaeuterung`
  (`mit_erlaeuterung`), the Kopfebene's `SG7 FTX+ABO`.
- **Breaking:** billingd's `POST /api/v1/billing/{id}/reviewed` (Cedar
  `review-billing`) records the review of a REVIEW record.
- **Breaking:** makod `list_dead_letters` answers typed `{dead_letters, gesamt}`;
  `gesamt` is the total held, not the page.
- processd's `get_stp_rate`, `get_process_stp_rate` and `get_kpi_report`
  declare output schemas; the 95 % STP target is processd's operating target,
  not a regulatory one.
- **Breaking:** `missing_docs` is set once in `[workspace.lints.rust]` (a
  deny under the gate's `-D warnings`); `check-crate-lints` refuses a
  crate-level level, and only `publish = false` crates may opt out. The public
  items of `mako-markt`, `energy-billing`, `mako-pruefung`, `invoic-checker`
  and `mako-service` are documented.
- **Breaking:** invoic-checker's unused `CheckError` is removed.
- The `#[allow]` ratchet is a list of named sites with reasons instead of a
  ceiling; 24 suppressions that suppressed nothing are removed and 21 are
  `#[expect]`.
- `testcontainers` 0.27 and `testcontainers-modules` 0.15; every PostgreSQL
  suite names its image tag. RUSTSEC-2026-0440 (`astral-tokio-tar`, dev-only)
  is accepted; RUSTSEC-2025-0111 and -0134 no longer apply.
- rmcp 3.9: a tool output field that is always serialized is listed as
  `required` (nullable where it can be empty); the MCP snapshots and the
  Desk's generated types follow.

### Fixed

- The CloudEvent `time` of a notification an inbound message caused is its
  receipt instant, not the enqueue instant, so processd counts the
  Antwortfrist from the Übertragungstag (GPKE Teil 1 Kap. 7, S. 27).
- Every makod ingest arm but the GPKE supplier-change pair decides
  resume-or-spawn on its workflow's published occupancy verdict, so a second
  message for a settled process opens a new one instead of being dead-lettered
  or silently dropped (`PRESENCE_ARMS` 27 → 2).
- PARTIN, UTILTS and PRICAT messages were acknowledged on the wire and recorded
  by no process; they are keyed — UTILTS on `LOC+172`, PARTIN and PRICAT on the
  sender's `NAD+MS` — and recorded.
- A dead letter's `rejected_at` is stored as RFC 3339.
- A refusal's REMADV states why: makod writes the Ablehnungsgrund as the
  Kopf-`AJT`'s `SG7 FTX+ABO` (REMADV AHB `[548]`) — it never reached the wire —
  and every invoic-checker finding is German, written for the Rechnungssteller,
  within one DE 4440 (`an..512`), ending on a whole finding. invoicd records
  each answer before sending it, and `dispatch-answer` sends exactly that answer
  again; it sent a placeholder sentence and no Antwortcode.
- A product's tax treatment (`StromsteuerTarif`, `EnergiesteuerTarif`)
  refuses an unknown key; a mistyped one was ignored, so `{"art": "REGEL",
  "grnd": …}` read as the operator's statement. **Breaking:** `Regel` is an
  empty struct variant (`Regel {}`), the form serde's `deny_unknown_fields`
  holds for in an internally tagged enum.
- A gas invoice states its Preisgarantie and warns before it ends
  (`PREISGARANTIE_ENDET`), as an electricity invoice does; the gas engine read
  neither.
- `check-known-wrong` catches the § 12 Abs. 3 UStG PV claim with the kWp
  figure on either side; the false comments in `energy-billing` are corrected.
- billingd's review queue lists only undecided records; a released or
  reviewed one never left it.
- The Desk's gateway routes invoicd, billingd, edmd and netzbilanzd, which
  Heute reads; behind the gateway those sources answered 404.

## [0.26.0] — 2026-11-06

### Added

- The assistant's proposal waits on every Freigabe: agentd reads processd's
  open Freigaben every `[vorschlaege] intervall_secs` and admits one
  desk-assistant run per entry, keyed on its id. The Desk shows the proposal
  under the row in Heute and in the decision; `U` takes it into the form,
  unsent. `GET /api/v1/vorschlaege` reads it and starts no run;
  `automatisch = false` leaves it to a question.
- grid-billing tables the 2027 network levies as the ÜNB published them on
  26.10.2026: § 19 StromNEV-Aufschlag A′ 2,027 / B′ 0,050 / C′ 0,025 ct/kWh,
  Offshore-Netzumlage 1,143 ct/kWh, KWKG-Umlage 0,451 ct/kWh. The ÜNB published
  the § 19 Aufschlag under the § 24d EnWG reservation, which the row carries;
  a 2027 settlement priced from it warns `UMLAGE_UNTER_VORBEHALT`.
- The Desk's Heute is every Rolle's home: one list of what waits on a person,
  in Frist bands, with the assistant's Hinweis under the item it concerns,
  `⌘J` asking about the item in focus, a Freigabe decided in place, and each
  source's count or refusal beneath.

### Changed

- **Breaking:** marktd's NbEnergiemix history renders `updated_at` as
  RFC 3339.
- **Breaking:** `mako_invoic::InvoicCommand::SendInvoic` carries `nachricht`,
  the built INVOIC, and enqueues it as the `INVOIC` outbox entry; makod's
  INVOIC renderer only wraps it. edi-energy adds `Profile::seed_segment` and
  `Profile::completion` (with `Unstated`); `SkeletonParties` is re-exported at
  the crate root.
- **Breaking:** makod's INVOIC commands take `zugehoeriges_dokument`
  (`RFF+ACE` — Lieferschein, ORDERS or QUOTES), `preise_mp_id`, `rechnungstyp`
  (`IMD` codes BO4E lacks), `ausfuehrungsdatum` (`DTM+203`) and a Storno's
  `original_rechnungsdatum`; `invoice_ref` must equal the Rechnungsnummer.
- **Breaking:** netzbilanzd refuses at drafting an NN-Rechnung without
  `cadence`, and a Strom one without an Artikel-ID for every charge
  (`artikel_ids`) or without `lieferschein_ref`. Its dispatch names both
  parties and the Marktlokation from marktd (`422` naming a record marktd
  lacks); every invoice it issues — 31001, 31002, 31005, 31009, 31011 — goes
  out as a valid INVOIC.
- **Breaking:** grid-billing adds `QuantityUnit::Stueck` (the Abschlag and each
  AWH position, `QTY+47` `H87`) and `bdew_artikelnummer_code` from the Codeliste
  der Artikelnummern 5.6 Kap. 2; every position with an Artikelnummer carries its
  13-digit code, the Abschlag `9990001000376`.
- **Breaking:** grid-billing states every position net in cents, rounded once
  kaufmännisch from the stated quantity and price, and forms the totals from
  those nets (INVOIC `MOA+203` `[930]`); a Mehr-/Mindermenge is whole kWh
  (`[937]`). A monthly, yearly or daily charge is `1` `H87` with its time at
  `QTY+136`. `SettlementPosition` gains `artikel_id`, `QuantityUnit` `Tag`,
  `MsbInput` `tagespreise`.
- **Breaking:** netzbilanzd's `gas_awh` settlement requires `auftrag_ref` and
  `ausfuehrungsdatum`; its `msb` settlement takes `bezugsdokument`,
  `artikel_ids` and `tagespreise` where the 31009 column requires them.
- **Breaking:** grid-billing credits § 14a Modul 1 for the period's days — one
  `NneModul1Pauschale` position per calendar year at the pauschale over that
  year's days (`QTY+136` `DAY`, Artikel-ID `1-02-0-015` €/Tag) — and drops the
  `Jahresanteil` input; the 31002 Strom column admits no `MON`/`ANN`.
- **Breaking:** grid-billing settles one Mehr-/Mindermenge leg per document:
  the Mindermenge as 31005, the Mehrmenge as the NB's selbst ausgestellte 31006,
  stated positive as the LF's Guthaben (INVOIC AHB 1.0b Kap. 3; BDEW-AWH
  Mehr-/Mindermengen V2.1 Kap. 6.5.2). `MmmInput::selbstausgestellt` is gone, a
  period before 01.07.2018 is refused, and `invoic.mmm.stellen` sends the
  Mehrmenge as 31006.
- invoic-checker multiplies a position by its `zeitbezogene_menge` and accepts
  a net within half a cent of the product.
- **Breaking:** the event a GPKE / GeLi Gas Lieferantenwechsel emits when its
  business Antwortfrist lapses is `de.mako.antwortfrist.abgelaufen`
  (`ErpEventType::AntwortfristAbgelaufen`, processd state
  `antwortfrist_abgelaufen`), replacing `de.mako.aperak.timeout`. It was never an
  APERAK clock.
- **Breaking:** `makod_aperak_missed_total` is
  `makod_delivery_window_missed_total` and counts a missed CONTRL window too.
- **Breaking:** processd names the operator's affiliated Lieferanten in a
  required `[identity] verbundene_lieferanten` (`[]` included), replacing
  `own_mp_ids`. The NB hold on an affiliate's Anmeldung and the § 7a Abs. 5
  evidence both read it; the NB's own MP-ID never named an affiliate, since
  each Marktrolle has its own.
- **Breaking:** the § 27 Abs. 38 UStG rule moved from `energy_billing::e_rechnung`
  to `mako_fristen::e_rechnung` and takes the Gesamtumsatz in cents. Another
  electronic format needs the recipient's recorded Zustimmung; EDI goes out as
  an E-Rechnung when its format extracts into EN 16931 (§ 14 Abs. 1 Satz 6
  Nr. 2), otherwise under Nr. 1 or Nr. 3 (`edi_zulaessig`).
- **Breaking:** makod refuses an outbound INVOIC the recipient's EDI agreement
  does not carry (`422 edi_unzulaessig`); marktd's partner record holds
  `edi_zustimmung` and `edi_extrahierbar`.
- **Breaking:** billingd's `[[e_rechnung.gesamtumsatz]]` entries name the
  issuer's `ust_id` or `steuernummer`; the Nr. 2 grace reads the figure of the
  identity a record was issued under, stored on the record.
- **Breaking:** billingd classifies the recipient from vertragd's
  `rechnungsempfaenger` block, which carries `unternehmer` (from that party's
  own `kundentyp`) and the per-customer `zustimmung_sonstige_erechnung`,
  `edi_zustimmung` and `edi_extrahierbar`.
- **Breaking:** invoicd reads `check.auto_dispute_threshold_eur` as an EUR
  decimal string (`"250.00"`) and compares it exactly.
- **Breaking:** netzbilanzd `list_korrekturbedarf`, edmd
  `list_overdue_reading_orders` and invoicd `list_disputes` answer typed results
  pinned in `mcp.snapshot.json`; billingd serves `list_review_queue`.
- productd's quotation reads the Strom- and Energiesteuer of its Stichtag year
  from the dated series and refuses an unread year (`STEUERSATZ_FEHLT`).
- `check-rounding` also refuses the `billing` crate's non-kaufmännisch
  `Rounding` modes.

### Removed

- **Breaking:** invoicd's `POST /api/v1/selbstausstellen`, its
  `dispatch-selbstausstellen` action and `[edmd]` config, makod's
  `gpke.abrechnung.selbstausstellen` and mako-events' `RECEIPT_DISPATCHED`. The
  selbst ausgestellte MMM-Rechnung runs NB → LF (PID-Übersicht 4.0), so the
  Lieferant never issues it; netzbilanzd does. invoicd's receipts lose the
  `direction` column and the ERP payload its `direction` key; `invoice_ref` is
  `NOT NULL`.
- **Breaking:** edi-energy's `builders::InvoicBuilder`, which wrote the INVOIC
  header only.
- **Breaking:** a BKV can no longer answer `gabi.rechnung.*` or
  `invoic.stornorechnung.*`: the
  Kapazitätsrechnung 31010 runs NB → KN (INVOIC AHB 1.0b Kap. 3.1.4), and
  31007/31008 reach the MGV.
- **Breaking:** `mako-markt`'s 29 repository traits and its `testing` feature;
  the storage methods are inherent methods of marktd's PostgreSQL types.

### Fixed

- edmd completes a reading order and files its Zählerstand in one commit; a
  reading write that fails, or a completion refused for its unit or a missing
  register, leaves the order open instead of completed without its reading.
- accountingd answers a ledger refusal `422`, an unknown subject `404`, and only
  a store or integrity failure `500` with an `error_id`, on every ledger-backed
  route and the CloudEvent ingest. A booking into a sealed period was a `500`,
  a CloudEvent the ledger refuses was redelivered indefinitely, and a seal's
  store failure was a `422` carrying the database's text.
- marktd serves an NbEnergiemix's `eeg_einspeisung_kwh` and
  `gesamtentnahme_kwh`; every read returned them as `null`.
- outputd's `500` carries `error.error_id`, the id its log line records.
- An invoice and its answers correlate on the Rechnungsnummer: an inbound
  INVOIC is registered under `BGM` DE1004, and a REMADV or COMDIS is matched by
  `DOC` DE1004. The REMADV's `RFF+Z13` is its own Prüfidentifikator and the
  INVOIC's UNH reference numbers only the message, so no answer found its
  invoice.
- No outbound INVOIC could be issued: the six issuing commands answered
  `process_not_found` and the message lacked positions and totals. Each now
  builds, validates against its AHB and spawns from its `rechnung` — 31001,
  31002, 31005, 31006, 31009, 31011 and the Storno — refusing an invalid one at
  the command with the MIG places it misses, and a character outside UNOC;
  makod's inbound INVOIC reader takes MIG 2.8e's qualifiers.
- invoicd's monthly billing summary counts an invoice in its Berlin month; it
  bucketed by the UTC month, so a receipt after 23:00 on a month's last day fell
  into the next. `check-business-dates` now also refuses a calendar component
  read off a stored `TIMESTAMPTZ` column outside Berlin.
- marktd's MCP `get_partner` answers from the repository REST reads through; it
  decoded `makoadresse` as a string and returned every partner without an AS4
  endpoint, and its `updated_at` was not RFC 3339.
- billingd names two disagreeing Gesamtumsatz figures of one issuer when it
  refuses the paper grace, instead of calling the figure unrecorded.
- A Tarifwechsel invoice (`Invoice::merge`) derives its VAT once per rate from the
  merged lines; it summed each leg's separately rounded tax, a cent too high where
  each leg rounded up.
- A position's amount is rounded once, kaufmännisch, to the cent; it was put on five
  decimals first, so 0,004995 EUR became 0,01 EUR instead of 0,00 EUR.

## [0.25.0] — 2026-11-06

### Added

- The Desk decides Freigaben from the keyboard: <kbd>J</kbd>/<kbd>K</kbd> step
  through the list, <kbd>A</kbd>/<kbd>R</kbd> choose Freigeben or Ablehnen.
- A question typed into the Desk's ⌘K palette goes to the assistant on the
  page.
- `cargo xtask check-quotations` (in `just ci`): a „…" quotation attributed to
  a mirrored Festlegung must occur in that document. It skips without the
  `regulatories/` mirror or `pdftotext`. Seven misquotations it found in doc
  comments are corrected.
- The Desk holds a routine decision — „Hilfreich?", „Verwerfen" on a
  proposal — for five seconds behind a „Rückgängig" toast and <kbd>⌘Z</kbd>,
  sends it when the hold ends, and sends every hold at once with `keepalive`
  when the tab closes.
- When a service refuses an action with `403`, the Desk puts the service's
  reason where the action was and offers that action of that service no more
  for the tab's session.

### Changed

- processd answers a decision on an entry decided first by somebody else with
  `409` `already_decided`, naming `status`, `decided_by` and `decided_at`
  (was `404`); the Desk shows who decided and that the second decision was not
  sent.
- **Breaking:** marktd's `PUT /api/v1/zaehler/{zaehler_id}/register` and
  `PUT /api/v1/zaehler-register/{register_id}/saisons` take request bodies
  without `id`, `zaehler_id`, `tenant`, `register_id` or `updated_at`, and
  answer `200` with the stored row. A register is identified by `bezeichnung`
  and `valid_from`, a window by `saison` and `zeit_von`. `MarktdClient`'s two
  methods take `ZaehlzeitRegisterUpsert` / `ZaehlzeitSaisonUpsert` and return
  the stored record.
- **Breaking:** every `energy_billing::Product` category refuses a key it does
  not define, and `WAERMEPUMPE`, `WALLBOX` and `SHARING` carry their
  electricity supply under `strom`. A misspelt price in a posted tariff is a
  `422` instead of a product billed without it.
- Every failure a service answers carries a body: a 500 its `error_id`, a 404
  what is missing. `check-error-tuples` refuses a bare non-2xx
  `StatusCode::….into_response()` as it refuses a tuple.
  `mako_service::webhook::verify_request_only` returns the `WebhookError`, which
  converts into a `401` `ApiError` naming the reason.
- **Breaking:** a `SOLAR` product states its `stromsteuer_tarif`; there is
  no default exemption. § 9 Abs. 1 Nr. 3 StromStG is claimed as
  `{"art": "KLEINANLAGE", …}` with the plant's Energieträger, Nennleistung,
  Entnahme, distance and Erlaubnis, and refused when they do not carry it:
  above 2 MW, beyond 4,5 km (§ 12b Abs. 3 StromStV), or above the 1 MW of the
  allgemeine Erlaubnis (§ 10 Abs. 2 StromStV) without an Einzelerlaubnis.
  `StromsteuerBefreiung::Kleinanlage` is gone and `StromsteuerTarif` is no
  longer `Copy`.
- **Breaking:** productd's product body takes `abrechnung`, the billing
  settings that are not prices, typed and checked on `PUT`; billingd reads them
  from the product's `abrechnung` and refuses a tax treatment it cannot parse
  instead of billing the Regelsatz.
- **Breaking:** makod's API-Webdienste port refuses an unsigned request with
  `401` (Regelungen zum Übertragungsweg für API-Webdienste 1.2, Kap. 3.3:
  „Jede API-Interaktion … wird signiert").

### Fixed

- marktd refuses a season window for a register of another tenant (`404`); it
  used to write the window onto that register.
- A productd product can carry its tax treatment and the other settings
  billingd reads (`abrechnung`); billingd read them from keys productd never
  served, so a catalog product was billed without any of them. A priced
  catalog position whose category has no field for it is logged as dropped.
- The Desk shows a service's refusal in the service's own sentence (`detail`,
  with the `error_id` where there is one) instead of the status's reason
  phrase, and tells agentd's refusal of a question or a verdict apart from
  agentd being unreachable.

## [0.24.4] — 2026-11-05

### Fixed

- The release builds its images from the binaries the builder jobs compiled:
  each pushes its stage as `mako-<stage>:<sha>-<arch>`, and the Dockerfile's
  `BUILDER_IMAGE` / `DEMO_BUILDER_IMAGE` (default: the local stages) select
  them, so the bake compiles nothing. Its cache never matched across jobs,
  and both platforms recompiled into the 60-minute limit. `mako-desk` and the
  GitHub Release ship with this release.
- `check-action-pins` judges a `FROM ${ARG}` by the arg's default: a stage of
  the same Dockerfile passes, an external image still needs its digest.

## [0.24.3] — 2026-11-05

### Fixed

- The release generates a CycloneDX SBOM of the Desk's npm tree
  (`desk_bin.cdx.json`), which `mako-desk`'s image attestation and the
  evidence pack read: without it the Desk's manifest job failed and no GitHub
  Release was created. `mako-desk` and the GitHub Release ship with this
  release; the service images ship as of v0.24.2.

## [0.24.2] — 2026-11-05

### Fixed

- The release's image builds run from the checkout (`source: .`), as the
  builder jobs do: the default git-URL context gave `COPY . .` other cache
  keys, so the registry cache never matched and every stage recompiled.
- The bake metadata leaves provenance out (`BUILDX_METADATA_PROVENANCE`), so
  the digest export starts: with fifteen images it outgrew the 128 KiB an
  environment string may hold. The provenance attestations are still pushed.
  v0.24.0's and v0.24.1's images, `mako-desk` included, ship with this
  release.

## [0.24.1] — 2026-11-04

### Fixed

- The release's Docker images build again: the `builder` and `demo-builder`
  stages reach the bake jobs as registry cache manifests
  (`mako-<stage>:cache-<arch>`) instead of the GHA cache, which CI's
  rust-cache evicted, so the bake recompiled every service until it timed
  out. The bake job's limit is 60 minutes. v0.24.0's images, `mako-desk`
  included, ship with this release.
- `cargo xtask bump-version` sets the Desk's version, and `check-desk`
  refuses a Desk version other than the workspace's.

### Changed

- Dependencies refreshed; `thrift` 0.23 fixes RUSTSEC-2026-0435, so its
  exception and VEX statement are gone.

## [0.24.0] — 2026-11-04

### Added

- The `mako-desk` image: the Desk's static bundle on :8080 (nginx), released
  with the service images, for oauth2-proxy as the OIDC gateway
  (`desk/deploy/gateway.yaml` forwards `/svc/<service>/` with the person's
  access token). CSP `script-src 'self'`, styles by a per-request nonce; the
  account menu names the person from the gateway and signs out through it.
- Desk **Freigaben**: the decisions processd holds for a person, per Rolle
  and Frist, with the codes each action needs; every decision is confirmed
  and sent under the person's name. The assistant may propose one
  (`vorschlag` in the answer); the Desk prefills the form, never sends it,
  and records its fate via `POST /api/v1/runs/{run}/bewertung {vorschlag}`.
- Desk Fragen shows its work: the model that answers, the services being read
  — each ticked off as it answers, from agentd's new `schritte` on the answer —
  every read the finished answer made, and „Nochmal fragen" after a failed
  run. `⌘J` asks from anywhere on the page; without agentd the panel is not
  offered.
- agentd `POST /api/v1/runs/{run}/bewertung` and the Desk's „Hilfreich?"
  under every answer and Hinweis: a person's verdict, with an optional reason,
  kept by the runtime beside the run under their name (`api:run.assess`); the
  answer carries the reader's standing verdict as `hilfreich`.
- makod commands `gpke.geschaeftsdatenanfrage.anfragen` / `.beantworten` /
  `.ablehnen`: the ORDERS 17132, the UTILMD 55035/55095/55060 answer
  (`RFF+AAV`, Stammdaten passed segment by segment and checked against the AHB)
  and the ORDRSP 19101 refusal. `mako_engine::payload::UtilmdPayload` gains
  `anfrage_referenz` and `stammdaten`; edi-energy's UTILMD builder gains
  `Sg8Builder::segment` and `UtilmdTransactionBuilder::sg12_segment`.
- **mako Desk** (`desk/`): the operator web UI — open a process by its
  business key, every Frist in Berlin time with a countdown, ⌘K command
  palette, one market role at a time (Netz, Lieferant, Messstelle,
  Energieservice). `just desk` runs it against makod; see the
  [guide](https://hupe1980.github.io/mako/docs/guide/desk/).
- vertragd MCP tool `search_kunden`: find a customer by the start of a name or
  Kundennummer, or by a MaLo-ID of one of their Lieferstellen (at most 20).
- Desk: **Heute** for the Lieferant — every Anmeldung still waiting, the one
  whose makod Frist runs out first on top.
- Desk: **Kunden** and the customer view for the Lieferant — every Lieferstelle
  with the state of its supply and the next Frist of any process on it, each
  opening its MaLo's processes; ⌘K finds customers as you type. Each role opens
  on its own home page.
- MCP tools can declare an `outputSchema`; makod `get_process` and vertragd
  `search_kunden` do, and each service's tool contract is pinned in
  `services/<name>/mcp.snapshot.json` (`BLESS_MCP_SNAPSHOT=1` rewrites it).
- `cargo xtask check-desk`: the Desk's npm licences are held to `deny.toml`,
  and no Desk source computes a date or amount outside `src/format/`.
- Desk: the account menu at the foot of the sidebar — your market roles and
  the appearance (System, Hell, Dunkel) — and `⌘/`, which lists
  every key the Desk answers to.
- Desk: the **Überblick** — a tile per figure, each its service's own number
  opening the list it counts — and **Fristen überschritten**, every open
  process past its Antwortfrist with its Fundstelle (processd).
- processd `list_open_processes`: open processes by PID and/or MaLo, the
  earliest Frist first, a keyset page at a time (`nach` / `weiter`).
- vertragd `kunden_zu_malos`: the customers of up to 200 MaLos in one call.
- processd `list_overdue_processes` declares an `outputSchema`; processd's
  tool contract is pinned in `services/processd/mcp.snapshot.json`.
- `just bump <version>` opens the version's section in this file.
- Desk: the **Assistent** page — each skill's title, purpose, trigger, model and
  the services it may read, from its manifest; and process cards titled for an
  operator („Lieferantenwechsel · Strom"), process states in German.
- Desk: **Hinweise** — what a skill noticed and left for a person, on Heute
  and the Überblick and under the customer or MaLo it concerns; a skill can be
  muted in one click. agentd `GET /api/v1/hinweise` serves them, each with its
  skill and the Anker its run's case is about.
- Every agentd manifest carries `mako.de/titel` and `mako.de/zweck`, the
  German name and purpose the Desk shows.
- `cargo xtask check-known-wrong` refuses attributing the annual equal-treatment
  report to the Netzzugang paragraph: it is the Gleichbehandlungsbericht of
  § 7a Abs. 5 Satz 3 EnWG.
- Desk: each process card carries its **Verlauf** — messages in on the left,
  out on the right, with PID, Berlin time and document number, the pending
  Fristen at the end.
- Desk: **ask the assistant** under a customer or a MaLo's processes. The
  answer comes sentence by sentence, each with the read it rests on; a
  sentence whose figures that read does not carry is marked „nicht belegt".
- Desk: services are named as an operator knows them — Marktkommunikation,
  Prozessüberwachung, Kundenverwaltung — never by their crate name.
- `mako_engine::EventPayload::verlauf`: an event that is a market message
  states its direction, PID and document number, stamped on the envelope at
  append. Every message event type in the workflow crates states its own;
  `cargo xtask check-event-verlauf` refuses one whose `event_type` names a
  message and that states none. mako-redispatch's ack-forward event types
  pass it through to the event they wrap.
- makod `get_process_history`: a process's events, oldest first, its market
  messages marked by direction and PID. Each pending deadline in
  `get_process` carries its `art` — `aperak`, `contrl` or `prozess` — and the
  Desk names it („Eingangsbestätigung (APERAK)", „Frist des Prozesses").
- processd `count_open_processes`: the open processes a PID/MaLo filter keeps,
  and how many of their Fristen end before the Berlin day does, with the
  earliest — one aggregate however many are open.
- Desk: the **Lage** on Heute — Fristen ending today with the earliest,
  overdue Fristen, Anmeldungen waiting and not yet sent — every figure a
  service's count, no model in it; each line opens the list it counts.
- agentd `desk-assistant` specialist and `GET /api/v1/runs/{run}/antwort`: a
  run's answer, each sentence checked against the tool call it cites
  (Belegprüfung).
- `mako_fristen::in_berlin`: an instant on the German wall clock.
- `mako_markt::bo4e::Bo4e::ensure_no_undefined_fields`: refuse a BO4E
  document carrying a key BO4E does not define, which the gate keeps under
  `_additional` for documents a counterparty sends.
- `cargo xtask check-request-bodies` refuses a request body extracted as
  `serde_json::Value`: with no fields, a misspelt key is read as absent.
- makod commands for outbound legs that had none: `gpke.stornierung.bestaetigen`
  / `.ablehnen` (NB, UTILMD 55023/55024) and `geli.stornierung.bestaetigen` /
  `.ablehnen` (GNB, 44023/44024) answer a Stornierungsanfrage;
  `wim.ersteinbau.vorabinformation-senden` (gMSB, IFTSTA 21029, refused inside
  the 3-Monate-und-3-WT Vorlauf) and `wim.ersteinbau.beantworten` (wMSB,
  21030/21031 by the `E_0233` code); `wim.preisanfrage.anfragen` sends the
  REQOTE. `wim.preisanfrage.angebot-senden` now queues the QUOTES it recorded
  and finds the process by `melo_id` or `malo_id` — **breaking** for
  `mako_wim::PreisanfrageCommand::SendAngebot`, which takes the `location`.

### Changed

- **Breaking — processd Freigaben**: `list_pending_approvals` and
  `get_queue_entry` return a typed `Freigabe` (`{ freigaben, count, saturated }`
  for the list, the earliest `expires_at` first, with an optional `marktrolle`
  filter) instead of the raw queue row; each entry records the
  Entscheidungsbaum its module decided with (`approval_queue.ablehnung_ebd`),
  and approve / reject refuse with `422` an `antwort_code` outside that tree's
  cluster for the answer sent. `GET /api/v1/queue` lists by `expires_at` too.
- **Breaking — Geschäftsdatenanfrage**: new `gpke-geschaeftsdatenanfrage`
  for ORDERS 17132, answered by UTILMD 55035/55095/55060 or ORDRSP 19101
  (ORDERS AHB 1.1b Kap. 4.1.1); `wim-stammdaten` is removed, and the other
  ORDERS 17102–17133 go to their own owner or are dead-lettered. marktd's
  `ZaehlzeitRegister` feed from those ORDERS is gone.
- **Breaking — GPKE / GeLi Gas Stornierung**: the NB answers 55022 / 44022
  with UTILMD 55023 / 55024 (Gas 44023 / 44024), not an APERAK.
  `DispatchAperak` / `AperakDispatched` are now `SendAntwort { ablehnung }` /
  `AntwortGesendet`; `ReceiveUtilmd` carries `document_code`.
- **Breaking — workflow events** carry the PID they were sent or received
  with (new fields on the GPKE, GeLi Gas, mako-invoic and MaBiS variants that
  lacked one), and events beside an APERAK 312/313 state it as outbound. GeLi
  Gas Datenabruf's own ORDERS is the new `GeliGasDatenabrufAnfrageGesendet`.
  Rebuild any literal of these variants.
- **Breaking — WiM Ersteinbau**: the gMSB records an inbound 21030/21031 with
  the new `ReceiveAntwort` and sends nothing; `DispatchAntwort` and
  `MeldeScheitern` are the wMSB's. makod reads the `E_0233` code from `STS`
  DE 9013 and refuses an answer without one. The Scheitermeldung 21027 follows
  `A02` (new state `Eigenausbau`), per WiM Teil 1 Kap. 3.5.2 Nr. 6.
- **Breaking — WiM Preisanfrage** (`wim-preisanfrage`): the requester sends its
  REQOTE with the new `SendReqote` command (`PreisanfrageAnfrageGesendet`,
  outbound, REQOTE in the outbox) and records the QUOTES answering it from the
  new `Angefragt` state; `ReceiveAngebot` is refused on the responding side
  and for a QUOTES that does not answer the REQOTE's PID.
- **Breaking — accountingd** `PUT …/abschlag`, `PUT …/business-partner`, `POST
  /dunning/{account_id}/escalate`, `PUT …/vorauszahlung` and `PUT
  …/zahlungsinformation` read typed bodies through `mako_service::Json` (the
  last two as `Bo4e<T>`, refusing a key BO4E does not define): an unknown key
  or a missing mandatory field is a `422`; `escalate` requires `stufe` (1–3)
  and `due_days` (≥ 1) instead of defaulting them to 1 and 14, and a
  Vorauszahlung `betrag.wert` out of ct range is refused instead of stored as
  0.
- **Breaking — processd** `start-supply[-gas]`, `end-supply[-gas]` and `PUT
  /neuanlage/{id}/identifikation` read typed bodies through
  `mako_service::Json`: an unknown key is `422 unknown_field`, a missing
  mandatory one a `422`; `start-supply-gas` refuses a non-YYYYMMDD
  `process_date` (`INVALID_DATE`) and forwards only its declared fields;
  `end-supply-gas` takes `zaehlpunkt` + `process_date` instead of
  `lieferende_datum` and dispatches as `LFG`, which `geli.lieferende.anmelden`
  requires.
- **Breaking — edmd** `PUT /api/v1/smgw/{malo_id}` reads a typed `SmgwSession`
  and `POST /api/v1/virtual` a typed request through `mako_service::Json`: an
  unknown key is a `422`; a malformed `rule_json` or a `sparte` outside
  `STROM`/`GAS`/`WAERME`/`WASSER` is a `422` instead of a `400` or a failed
  insert.
- **Breaking — marktd** `PUT
  /api/v1/steuerbare-ressourcen/{sr_id}/konfigurationsprodukte` takes
  `{"konfigurationsprodukte": [...]}` instead of a bare array: the list is
  required, each element crosses the BO4E gate, and an unknown key at any
  depth is a `422`.
- **Breaking — vertragd** `PUT /kunden/{id}/person`,
  `/kunden/{id}/zahlungsinformation`
  and `/vertraege/{id}/preisgarantie` read their body as `Bo4e<T>` and refuse a key
  BO4E does not define (`422`, `bo4e.unknown_field`) instead of storing it under
  `_additional`.
- **Breaking — makod `get_process`** returns every process filed under the
  business key — `{business_key, processes: [{stream_id, workflow_name,
  process_id, deadlines}]}` — instead of one process. It now finds processes
  started by an inbound message; before, it found none of them. The `active`
  field is gone.
- **Breaking — vertragd `get_kunde`** returns the operator's view of a
  customer — Kundennummer, Kundentyp, Haushaltskunde, name and every
  Lieferstelle with its status — and no longer the raw row with payment data
  and portal identities. A failed read is an error, never an empty list.
- **Breaking — vertragd `find_stuck_workflows` is replaced by
  `list_anmeldungen`**: every Lieferstelle still angemeldet, with its customer;
  no threshold and no age. Whether one is late is makod's deadline for the MaLo
  (`get_process`). The old tool flagged an Anmeldung after a flat 5 (Strom) or
  10 (Gas) days since its row last changed, which is no Frist.
- `cargo xtask check-known-wrong` refuses a bare Antwortcode glossed with a
  meaning (`A02 = …`): a code means something only within its tree.
- `cargo xtask check-frist-literals` also reads the agent manifests: a
  procedure states no Frist beyond the explanations it admits by name.
- **Breaking — makod `list_active_processes`** reports `process_count`: the
  processes started for the tenant, finished ones included.
- **Breaking — agentd `POST /api/v1/run` is replaced by `POST /api/v1/runs`**,
  which admits and answers `202` with the run ids instead of holding the
  request until every run ends; the run is read at
  `/api/v1/oversight/runs/{run}`. An unknown body field is a `422` — a
  misspelt `agent` started every subscribing specialist. `session_timeout_secs`
  is gone.
- makod `list_overdue_deadlines` describes what it lists: deadlines past due
  that the deadline worker has not fired yet, answered processes included —
  a worker backlog, not missed Fristen. Missed Fristen are processd
  `list_overdue_processes`.
- makod `get_process` answers a deadline-store failure with an error instead
  of an empty deadline list.
- energy-api signs API-Webdienste JWS with `p256` 0.14 (`crypto-bigint`
  0.7.10, past RUSTSEC-2026-0387).
- The agentd `sperrd-agent` skill no longer holds `list_active_processes`.
- The deadline and GaBi Gas triage rows read in German.
- agentd runs on agentplane 0.58 (from 0.47); `check-tool-grants` reads the
  manifests with the parser agentplane uses, `serde-saphyr`. A run's answer is
  read with `Runtime::output` and its tool outputs with `journal::calls`, and
  the oversight route `GET /runs/{run}/output` (`api:run.output`) is granted
  to whoever may read the run.
- **Breaking — agentd `GET /api/v1/agents/catalog`** returns `{faehigkeiten:
  [...]}`: title, purpose, active, triggers, model, every read with its reason,
  `nur_lesend`.
- The `compliance-agent` and `regulatory-reporting-agent` skills name the
  annual report the Gleichbehandlungsbericht (§ 7a Abs. 5 Satz 3 EnWG, filed by
  the Gleichbehandlungsbeauftragte); they had attributed it to the Netzzugang
  paragraph under another name. processd no longer says § 20 EnWG forbids
  auto-accepting an affiliate: holding it for a person is mako's control for
  the § 20 Abs. 1 parity comparison.
- **Breaking — vertragd `list_anmeldungen`** returns `gesamt`, every
  Lieferstelle in ANGEMELDET, beside the page it lists, and takes
  `ohne_prozess` for those no makod process carries yet.
- **Breaking — vertragd `get_kunde`** lists at most 200 Lieferstellen, newest
  first, and reports `lieferstellen_gesamt`.
- vertragd `search_kunden` matches the start of any word of a name or of the
  Kundennummer, answered from a trigram index on `kunden.suchtext` instead of
  reading every customer per keystroke.
- Desk: **Heute** takes its order from processd, a page of 50 at a time, and
  names each page with one vertragd call; the customer view reads its
  Lieferstellen's Fristen in one processd call. No view makes a request per
  row.
- **Breaking — processd `get_stp_breakdown_by_erc`** counts refusals per
  Entscheidungsbaum and Antwortcode (`{ebd, antwortcode, bedeutung, count}`);
  the same code in two trees is two rows. The `remediation` field is gone: it
  gave each code one meaning regardless of its tree, and three of the four
  were wrong for the Anmeldung tree `E_0622`.
- processd `get_decision` adds `bedeutung`, the BDEW's wording for the
  decision's Antwortcode within its tree. The tool descriptions and prompts
  state no code meaning of their own.
- The agentd `vertragd-agent` skill reads a refused Anmeldung's state from
  processd `get_process` and names no refusal code; it no longer holds
  processd `get_decision` or marktd `get_malo` (150 grants).

### Fixed

- In a Strom+Gas makod, every Sperrung PID — ORDERS 17115–17117, ORDRSP
  19116–19119 and 19128/19129, ORDCHG 39000/39001 — reached whichever of GPKE
  and GeLi Gas registered last. Both now register them per Sparte, and ingest
  routes by the recipient's Sparte.

### Security

- Dependency updates for RUSTSEC-2026-0381, -0382, -0385, -0386, -0391,
  -0398 and -0403; RUSTSEC-2026-0387 and -0435 are accepted with
  `release/vex.json` statements for the paths that remain.
