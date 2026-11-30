//! Reference of the IFTSTA transaction opened by a 21029.

use mako_service::market_reference::{Direction, MarketParty, MarketReference};

pub(crate) fn announcement(
    direction: Direction,
    gmsb: &str,
    recipient: &str,
    role: &str,
    reference: &mako_wim::geraetewechsel::IftstaReferenz,
) -> MarketReference {
    MarketReference {
        document: reference.dokumentennummer.clone(),
        transaction: reference.vorgangsnummer.clone(),
        sender: MarketParty {
            id: gmsb.into(),
            role: "MSB".into(),
        },
        receiver: MarketParty {
            id: recipient.into(),
            role: role.into(),
        },
        direction,
        pruefidentifikator: Some("21029".into()),
    }
}
