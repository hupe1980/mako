#![cfg(feature = "utilmd-input")]

use mako_markt::paket_assignment::{PaketOperation, decode_paket_changes};
use rubo4e::identifiers::PaketId;

fn set(wire: &str, prefix: &str, value: &str) -> String {
    let (head, rest) = wire.split_once(prefix).unwrap();
    let (_, tail) = rest.split_once('\'').unwrap();
    format!("{head}{prefix}{value}'{tail}")
}

fn assignment() -> String {
    let profile = edi_energy::ReleaseRegistry::global()
        .profiles_for(edi_energy::MessageType::Utilmd)
        .filter(|p| p.anwendungsfall(55_691).is_some())
        .max_by_key(|p| p.valid_from())
        .unwrap();
    let wire = profile
        .skeleton_interchange(
            profile.anwendungsfall(55_691).unwrap(),
            &edi_energy::profile::SkeletonParties {
                sender: "9900357000004".into(),
                receiver: "9900555000005".into(),
            },
        )
        .unwrap();
    let wire = String::from_utf8(wire).unwrap();
    let wire = set(
        &wire,
        "CCI+Z67++",
        PaketId::from_base("P900000001").unwrap().as_ref(),
    );
    set(&wire, "DTM+Z25:", "202612312300?+00:303")
}

fn decode(
    wire: &str,
) -> Result<Vec<mako_markt::repository::DatedPaketOperation>, mako_markt::error::MdmError> {
    let edi_energy::AnyMessage::Utilmd(message) = edi_energy::parse(wire.as_bytes()).unwrap()
    else {
        panic!("UTILMD")
    };
    decode_paket_changes(&message)
}

#[test]
fn an_assignment_uses_its_sg6_instant_and_validated_identifier() {
    let wire = assignment();
    let changes = decode(&wire).unwrap();
    assert_eq!(changes.len(), 1);
    assert_eq!(
        changes[0].effective_at,
        time::macros::datetime!(2026-12-31 23:00 UTC)
    );
    assert_eq!(
        changes[0].operation,
        PaketOperation::Assigned {
            paket_id: PaketId::from_base("P900000001").unwrap()
        }
    );
    let misleading = wire.replace(
        "RFF+Z13:55691'",
        "DTM+157:202601010000?+00:303'RFF+Z13:55691'",
    );
    assert_eq!(decode(&misleading).unwrap(), changes);
}

#[test]
fn withdrawal_is_explicit_and_never_inferred_from_an_absent_identifier() {
    let wire = assignment();
    let (head, rest) = wire.split_once("SEQ+Z01").unwrap();
    let (_, party) = rest.split_once("NAD+").unwrap();
    let changed = format!("{}NAD+{party}", head.replace("RFF+Z49", "RFF+Z53"));
    let edi_energy::AnyMessage::Utilmd(parsed) = edi_energy::parse(changed.as_bytes()).unwrap()
    else {
        unreachable!()
    };
    use edi_energy::EdiEnergyMessage as _;
    let withdrawal = set(
        &changed,
        "UNT+",
        &format!(
            "{}+{}",
            parsed
                .segments()
                .iter()
                .skip_while(|s| s.tag != "UNH")
                .take_while(|s| s.tag != "UNT")
                .count()
                + 1,
            parsed.message_ref()
        ),
    );
    assert_eq!(
        decode(&withdrawal).unwrap()[0].operation,
        PaketOperation::Withdrawn
    );
    assert!(decode(&withdrawal.replace("RFF+Z53", "RFF+Z49")).is_err());
    assert!(decode(&wire.replace("RFF+Z49", "RFF+Z53")).is_err());
}

#[test]
fn missing_dates_and_unrelated_groups_cannot_supply_an_operation() {
    let wire = assignment();
    for bad in [
        wire.replace("DTM+Z25:", "DTM+157:"),
        wire.replace("RFF+Z49", "RFF+Z48"),
        wire.replace("RFF+Z49'", "RFF+Z49'RFF+TN:unrelated'"),
        wire.replace("CCI+Z67++", "CCI+Z20++"),
        set(&wire, "CCI+Z67++", "invalid"),
        wire.replace("DTM+Z25:", "DTM+Z25:200001010000?+00:303'DTM+Z25:"),
    ] {
        assert!(decode(&bad).is_err(), "{bad}");
    }
}
