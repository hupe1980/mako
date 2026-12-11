# hydrogen-market-messages · draft 0.9

Read German hydrogen market JSON with `MarketMessage::parse`. The wire family, subtype and version select ContinuousBalancing, DifferenceQuantities or the BALANCINGGROUPLIST Default v0.9 profile. An unsupported profile returns all three identifiers. Quantities retain their JSON number text.

For a balancing group list, the reader checks the WMGV sender and WNB recipient roles, each group assignment and the responsible partner’s separately reported validity period. [BALANCINGGROUPLIST v0.9, section 3](https://github.com/H2-Market-Specifications/h2-market-message-specifications/tree/5d26d1d139a0de54950c53400e05c53a14e7c390/schemas/messages/balancinggrouplist/v0.9)

For DifferenceQuantities the reader matches the closed, post-monthly and difference series by UTC hour and checks the reported subtraction exactly. It accepts preliminary and final updates. Decimal tokens in this check may contain up to 128 characters with exponents from −128 to 128. [THE guide, section 9.2.1.6, pp. 54–55](https://tradinghub.eu/Portals/0/Leitfaden_Wasserstoff_v0.9.pdf)

```rust
use hydrogen_market_messages::{Balance, Error};

fn recipient(json: &str) -> Result<String, Error> {
    Ok(Balance::parse(json)?.parties.recipient.partner_code)
}
```

Use `Balance::parse` when the caller accepts only ContinuousBalancing. Plain Serde deserialization reads the reported fields of an archived document. A cumulative zero requires `Helper`, including signed zero and exponent notation.

The optional `review` feature serializes quantities as strings for display and exposes the review schema through OpenAPI. Callers verify the declared parties against their own configuration.

[Message specification and worked examples](https://github.com/H2-Market-Specifications/h2-market-message-specifications/tree/5d26d1d139a0de54950c53400e05c53a14e7c390)
