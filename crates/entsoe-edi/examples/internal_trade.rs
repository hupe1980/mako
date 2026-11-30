//! Write one complete domestic schedule to stdout.
#![forbid(unsafe_code)]

use entsoe_edi::{BilanzkreisId, ScheduleMessage, ScheduleQuantity, TradeSeries};
use time::macros::{date, datetime};

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let sender = BilanzkreisId::new("11XSUEDWESTSTRO8")?;
    let message = ScheduleMessage {
        id: "Schedule20260329".into(),
        revision: 1,
        receiver: "10XDE-EON-NETZ-C".parse()?,
        area: "10YDE-EON------1".parse()?,
        sender: sender.clone(),
        day: date!(2026 - 03 - 29),
        created_at: datetime!(2026-03-28 12:00 UTC),
        series: vec![TradeSeries {
            id: "Trade1".into(),
            revision: 1,
            delivering: sender,
            receiving: "11XENERGIE2----H".parse()?,
            quantities: vec![ScheduleQuantity::from_kw(3_500_043)?; 92],
        }],
    };
    let xml = message.to_xml()?;
    assert!(xml.contains(r#"<Interval><Pos v="92"/><Qty v="3500.043"/></Interval>"#));
    print!("{xml}");
    Ok(())
}
