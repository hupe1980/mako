# mako-events

[![Crates.io](https://img.shields.io/crates/v/mako-events?label=mako-events&color=f59e0b&logo=rust)](https://crates.io/crates/mako-events)

The compile-time catalogue of every CloudEvents `type` the mako services emit
and consume: one `pub const` per type, grouped by bounded context, so a
producer and a consumer that disagree on a name fail to compile. It is a leaf
with no default dependencies. The optional `envelope` feature exposes the cloudevents-kit envelope, codecs and subscription filters. It declares the handling classification and GDPR category
for each type and provides the type selector `matches()`. The
envelope, signing and delivery live in `mako-service` (`CloudEvent`,
`source`, `post_ce_with_retry`, `webhook::{sign, verify_request}`).

The [event catalogue](https://hupe1980.github.io/mako/docs/reference/events/) links the versioned payload schema for every emitted type.

## Example

```rust
use mako_events::{markt, vertrag};

assert_eq!(markt::VERSORGUNG_GAP_DETECTED, "de.mako.markt.versorgung.gap-detected");
assert_eq!(vertrag::WIDERRUF_EINGEGANGEN, "de.mako.vertrag.widerruf.eingegangen");

// The one glob matcher every subscription uses.
assert!(mako_events::matches("de.mako.vertrag.bestellung.*", vertrag::BESTELLUNG_ANGENOMMEN));
assert!(mako_events::all().contains(&markt::VERSORGUNG_GAP_DETECTED));
```

## What it covers

| Item | Contents |
|---|---|
| context modules | `mako`, `markt`, `billing`, `invoic`, `eeg`, `accounting`, `netzbilanz`, `messwert`, `tarif`, `vertrag`, `vpp`, `agent`, `gabi`, `obs`, `sperr`, `mabis` |
| `vertrag::BESTELLUNG_*` | an online order `EINGEGANGEN`, `ANGENOMMEN` or `ABGELEHNT`; `subject` is the `bestellreferenz` |
| `vertrag::WIDERRUF_EINGEGANGEN` | a consumer's Widerruf (§ 355 BGB) recorded, timely or not |
| `all()` | every constant, held complete by a test |
| `matches(pattern, type)` | exact type or a prefix ending in `*` |

## Conventions

- Lowercase reverse-DNS, `de.<context>.<noun>.<participle>`; a multi-word
  segment joins with `-`, never `_`. German domain nouns keep their spelling.
- A constant no service in this workspace emits carries a `⚠ phantom:` doc
  note saying why, and a test demands the note. It is about emission only.
- Adding an event: the `pub const` with a doc comment naming emitter and
  consumers, an entry in `all()`, then the emission in the owning service.

Event delivery: [ERP Integration](https://hupe1980.github.io/mako/docs/architecture/erp-integration/) ·
API: <https://docs.rs/mako-events>

License: MIT OR Apache-2.0
