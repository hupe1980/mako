+++
title = "Electricity schedules"
description = "Build an ESS 2.3 Fahrplan with entsoe in Rust, check quarter-hour imbalances and match the schedule to its German AS4 route."
weight = 18
+++

### How do I encode a sale or purchase?

Build a `ScheduleMessage` with `entsoe` 0.2 and the `schedule` feature. Each
`Series` describes a flow from the sender’s perspective. For a trade between
two Bilanzkreise in one control area (A02), use `Flow::Sale { to }` when the
sender delivers and `Flow::Purchase { from }` when it receives. Both parties
can use X or Y codes registered as Bilanzkreise (BDEW EIC-Vergabe V1.0, ch. 3.5.1 and 3.6.1, pp. 12–14).

Set the receiver to the ÜNB’s **10X party EIC** and the area to its **10Y area EIC**. The delivering party goes in `OutParty`, the receiving party in `InParty`. [German TSOs, Fahrplananmeldung v4.6, Annex A.2.1, pp. 48–51 and Table F-1, pp. 98–100](https://www.netztransparenz.de/de-de/Systemdienstleistungen/Betriebsfuehrung/Fahrplanmanagement)

`delivery_window(day)` converts the Berlin delivery date to its UTC interval. Supply 92, 96 or 100 consecutive quarter-hour values per series in elapsed-time order. Quantities are whole kilowatts, so `3_500_043` is written as `3500.043` MW. Enter zero for a quarter with no nominated power.

### How do I find unbalanced quarters?

Call `message.imbalances()?` on the complete group schedule. Each result gives
a one-based position and net kW. Positive values mean inflow exceeds outflow.
Include production, consumption and redispatch where applicable. A single
trade alone need not balance.

Generate a complete XML example in the [entsoe checkout](https://github.com/hupe1980/entsoe/tree/v0.2.0).

```sh
cargo run --quiet --no-default-features --features schedule --example schedule -- 2026-10-25 > schedule.xml
```

### How do I preview a Flexpool nomination?

Save the authenticated Flexpool responses for the same delivery day.
Use `GET /api/v1/book/day-ahead/nomination` for `nomination.json` and
`GET /api/v1/book/day-ahead/replay` for `replay.json`. Set `APPROVED_REVISION`
to the independently approved `sha256:…` nomination revision.

```sh
makod fahrplan nomination.json --replay replay.json --pool nord --revision "$APPROVED_REVISION" \
  --message-id DailyTrade --created-at 2026-10-24T10:00:00Z > preview.xml
```

The release time, day and order digest must match the replay. `differences`
must be empty. Report released auctions once in `ida1`, `ida2`, `ida3` order
with increasing journal sequence numbers, a recorded digest and no problem.
Skip auctions without releases. The command checks the
frozen routes against `routes_recorded`, even if the current portfolio differs.
It checks the Berlin delivery window and recomputes the nomination digest
over every pool in release order. The selected pool needs a route with
`sender` equal to `balance_group`. The optional AS4 `submitter` is separate.
`sell_kw` and `buy_kw` produce one series each. Use the XML only after a
successful exit. The command renders version 1 locally and sends nothing.

### Delivery and revisions

The application binds the sender’s Bilanzkreis, recipient ÜNB EIC and area to the authorized BKV and ÜNB AS4 market-partner IDs. The submitting application sends the XML with its onboarded partner certificates under `mako_as4::Service::Fahrplan`. A verified transport receipt records delivery. The ÜNB’s application-level acknowledgement determines whether the nomination was accepted. [German TSOs, secure exchange v2.3, §§4.1, 5.3–5.6, pp. 9–17](https://www.netztransparenz.de/de-de/Systemdienstleistungen/Betriebsfuehrung/Fahrplanmanagement)

A retransmission reuses the persisted document, AS4 message ID and original timestamp. For a revised nomination, assign a fresh AS4 message ID and retain the ESS `MessageIdentification` and the accepted series. Increment the message version and assign it to every new or changed series. Keep a cancelled series in the schedule with explicit zeros. The writer validates the submitted snapshot. The submitting application tracks the accepted history. [German TSOs, Fahrplananmeldung v4.6, Annex A.5.1–A.5.4, pp. 81–82](https://www.netztransparenz.de/de-de/Systemdienstleistungen/Betriebsfuehrung/Fahrplanmanagement)
