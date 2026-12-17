# energy-api

[![Crates.io](https://img.shields.io/crates/v/energy-api?label=energy-api&color=f59e0b&logo=rust)](https://crates.io/crates/energy-api)

The BDEW API-Webdienste Strom — the REST/JSON channel beside EDIFACT/AS4 — as
typed clients and matching Axum routers: MaLo-Ident, § 14a Steuern
(`controlMeasures`), the iMS Universalbestellprozess and the Verzeichnisdienst.
It implements the specifications at version **1.0.0** and the Regelungen zum
Übertragungsweg für API-Webdienste 1.2; `makod` mounts the routers on its
`:8090` port. Process state and the decision what to answer stay with the
caller.

All three Axum routers extract `RequestMeta`. Use `reference_id()` to correlate
retries and `transaction_id` for the individual attempt. A callback has its own
transaction ID and carries the original request UUID in `referenceId`.

## Example

With the `client` feature, pass the configured directory client and the provider’s trusted EMT.API keys.

```rust,no_run
use energy_api::{directory::DirectoryServiceClient, transport::jws::RecordVerifyingKey};
use url::Url;

async fn control_endpoint(
    directory: &DirectoryServiceClient,
    provider_keys: &[RecordVerifyingKey],
) -> Result<Url, energy_api::Error> {
    let record = directory
        .get_record("1234567890723", "controlMeasuresV1", 1, provider_keys)
        .await?;
    Ok(record.url)
}
```

## What it covers

| API | Parties | Purpose |
|---|---|---|
| `controlMeasures` | NB/LF ↔ MSB | Steuerbefehle (§ 14a EnWG) |
| `maloIdent` | LF ↔ NB | Marktlokations-Identifikation |
| `wimOrder` | NB ↔ MSB | iMS Universalbestellprozess, PIDs 11021–11023 |
| `directory` | all | Verzeichnisdienst — endpoint discovery by the provider's MP-ID |

- Content signing (TR-03116-3, RFC 8785 canonical JSON; RzÜ API-Webdienste 1.2
  Kap. 3.3) and JWS verification are always compiled: a request is signed
  exactly when the client has a signing key.
- Identifiers are the validated `rubo4e::identifiers` types (`MaloId`, `MeloId`,
  `NeloId`, `SrId`, `TrId`, `MarktpartnerId` as `MarketPartnerId`), so
  `Deserialize` refuses a wrong check digit at the API boundary.

BNetzA Mitteilung Nr. 58 keeps the channel at MaLo-Ident and Steuern — „Die
UTILTS bleibt damit erhalten". The `2.0.0` tag of `EDI-Energy/api-electricity`
(`locationBundle`, `calculationFormula`) is binding nowhere and not implemented.

## Features

| Feature | Enables |
|---|---|
| `client` | Control Measures, MaLo-Ident and directory HTTP clients (reqwest + rustls) |
| `server` | Axum router factories |
| `websocket` | Verzeichnisdienst subscriptions (tokio-tungstenite); a pushed record that does not verify arrives as an `Err` |

Use `client::control_measures::ControlMeasuresClient` to send a signed limit or restore the regular state. Keep the first attempt’s UUID. Pass it to `RequestMeta::new(Some(first_id))` on each retry. A 202 acknowledges receipt. The answer’s `referenceId` query parameter identifies the original order. [BDEW API-Guideline 1.0b §3.4.1, pp. 11–12](https://www.bdew-mako.de/api/downloadFile/12338#page=12)

A transport error leaves delivery unconfirmed. Its diagnostic omits the signed URL and order. Leave `TlsConfig::root_ca_pems` empty for platform trust. Otherwise, only the configured certificates are trusted. Each entry must contain at least one PEM certificate.

Mount `server::control_measures::verified_router` with the public HTTPS origin, trust anchors and intermediate certificates in DER. It authenticates the signed URI and attempt headers before dispatch and rejects nonempty bodies with 413.

The router imposes no callback age limit. Deduplicate by authenticated sender and the callback’s `meta.reference_id()` in the same transaction as the effect. Separate callbacks can refer to the same order.

Configure mutual TLS, partner authorisation and revocation checking at the deployment boundary. Content signatures use brainpoolP256r1 and SHA-256. [BSI TR-03116-3 §9.1, table 24](https://www.bsi.bund.de/SharedDocs/Downloads/DE/BSI/Publikationen/TechnischeRichtlinien/TR03116/BSI-TR-03116-3.pdf?__blob=publicationFile&v=10#page=27)

For Control Measures v1 models alone, use `cargo add energy-api`. Enable `client`, `server` or `websocket` for the transports you use.

## Sources

- EDI-Energy `api-electricity` and `api-directory-service`, version 1.0.0
- Regelungen zum Übertragungsweg für API-Webdienste 1.2
- BNetzA Mitteilung Nr. 58 (01.10.2026)

Architecture: [API-Webdienste](https://hupe1980.github.io/mako/docs/architecture/api-webdienste/) ·
API: <https://docs.rs/energy-api>

License: MIT OR Apache-2.0
