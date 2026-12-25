//! A `Stammdaten` record read off a valid UTILMD: the test's stand-in for the
//! record a sender holds.

use mako_engine::payload::{Stammdaten, StammdatenBlock, StammdatenLokation, StammdatenSegment};

/// Every `SG5`, `SG6`, `SG8` and `SG12` segment of `wire`'s Vorgang but the
/// references its own workflow writes (`RFF+Z13`, `RFF+TN`).
pub(crate) fn stammdaten_aus(wire: &str) -> Stammdaten {
    use edi_energy::EdiEnergyMessage as _;
    let message = edi_energy::parse(wire.as_bytes()).expect("a valid UTILMD");
    let mut record = Stammdaten::default();
    for seg in message
        .segments()
        .iter()
        .skip_while(|s| s.tag != "IDE")
        .skip(1)
        .skip_while(|s| matches!(s.tag.as_ref(), "DTM" | "STS" | "IMD" | "AGR" | "FTX"))
        .take_while(|s| s.tag != "UNT")
    {
        match seg.tag.as_ref() {
            "LOC" => record.lokationen.push(StammdatenLokation {
                qualifier: seg.element_str(0).expect("DE 3227").to_owned(),
                id: seg.element_str(1).expect("DE 3225").to_owned(),
                zeitraum_id: None,
            }),
            "SEQ" => record.bloecke.push(StammdatenBlock {
                seq: seg.element_str(0).expect("DE 1229").to_owned(),
                zeitraum_id: None,
                segmente: vec![],
            }),
            "RFF" if matches!(seg.component_str(0, 0), Some("Z13" | "TN")) => {}
            _ => {
                let part = StammdatenSegment {
                    tag: seg.tag.to_string(),
                    elemente: seg
                        .elements
                        .iter()
                        .map(|el| {
                            (0..)
                                .map_while(|i| el.get_component(i).map(str::to_owned))
                                .collect()
                        })
                        .collect(),
                };
                if seg.tag == "NAD" || !record.sg12.is_empty() {
                    record.sg12.push(part);
                } else if let Some(block) = record.bloecke.last_mut() {
                    block.segmente.push(part);
                } else {
                    record.sg6.push(part);
                }
            }
        }
    }
    record
}

/// [`stammdaten_aus`] with every Messlokation of `wire` read as `melo_id`: the
/// corpus names its own, the record is about the one a test drives.
pub(crate) fn stammdaten_fuer(wire: &str, melo_id: &str) -> Stammdaten {
    let is_melo = |t: &str| t.len() == 33 && t.starts_with("DE");
    let mut own = wire.to_owned();
    for other in wire
        .split(['+', ':', '\''])
        .filter(|t| is_melo(t) && *t != melo_id)
    {
        own = own.replace(other, melo_id);
    }
    stammdaten_aus(&own)
}
