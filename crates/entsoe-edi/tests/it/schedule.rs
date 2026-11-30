use entsoe_edi::{
    BilanzierungsgebietId, BilanzkreisId, EicCode, ScheduleMessage, ScheduleQuantity, TradeSeries,
};
use roxmltree::{Document, Node};
use time::{
    Date,
    macros::{date, offset, time},
};

const DAYS: [(Date, usize, &str); 3] = [
    (
        date!(2026 - 03 - 29),
        92,
        "2026-03-28T23:00Z/2026-03-29T22:00Z",
    ),
    (
        date!(2026 - 07 - 01),
        96,
        "2026-06-30T22:00Z/2026-07-01T22:00Z",
    ),
    (
        date!(2026 - 10 - 25),
        100,
        "2026-10-24T22:00Z/2026-10-25T23:00Z",
    ),
];
const SELLER: &str = "11XBK-LF-------9";
const BUYER: &str = "11XBK-STD------Y";
const AREA: &str = "10YDE-EON------1";
const TSO: &str = "10XDE-EON-NETZ-C";

fn emit(day: Date, slots: usize) -> String {
    let seller = BilanzkreisId::new(SELLER).unwrap();
    let buyer = BilanzkreisId::new(BUYER).unwrap();
    let quantities = (1..=slots)
        .map(|position| ScheduleQuantity::from_kw(position as u64).unwrap())
        .collect();
    ScheduleMessage {
        id: format!("TradeDay{}", day.to_julian_day()),
        revision: 7,
        sender: seller.clone(),
        receiver: EicCode::new(TSO).unwrap(),
        area: BilanzierungsgebietId::new(AREA).unwrap(),
        day,
        created_at: day
            .previous_day()
            .unwrap()
            .with_time(time!(3:04:05))
            .assume_offset(offset!(+1)),
        series: vec![TradeSeries {
            id: "Trade01".to_owned(),
            revision: 7,
            delivering: seller,
            receiving: buyer,
            quantities,
        }],
    }
    .to_xml()
    .unwrap()
}

fn child<'a>(node: Node<'a, 'a>, name: &str) -> Node<'a, 'a> {
    node.children()
        .find(|child| child.has_tag_name(name))
        .unwrap()
}

#[test]
fn internal_trade_keeps_direction_and_every_quarter_hour() {
    for (day, slots, interval) in DAYS {
        let xml = emit(day, slots);
        let document = Document::parse(&xml).unwrap();
        let root = document.root_element();
        assert_eq!(root.tag_name().name(), "ScheduleMessage");
        assert_eq!(root.tag_name().namespace(), None);
        assert_eq!(root.attribute("DtdVersion"), Some("2"));
        assert_eq!(root.attribute("DtdRelease"), Some("3"));
        let series = child(root, "ScheduleTimeSeries");
        let period = child(series, "Period");
        let message_id = format!("TradeDay{}", day.to_julian_day());
        let creation_time = format!("{}T02:04:05Z", day.previous_day().unwrap());
        for (node, name, expected) in [
            (root, "MessageIdentification", message_id.as_str()),
            (root, "MessageVersion", "7"),
            (root, "MessageType", "A01"),
            (root, "ProcessType", "A17"),
            (root, "ScheduleClassificationType", "A01"),
            (root, "SenderRole", "A08"),
            (root, "ReceiverRole", "A04"),
            (root, "MessageDateTime", creation_time.as_str()),
            (root, "ScheduleTimeInterval", interval),
            (series, "SendersTimeSeriesIdentification", "Trade01"),
            (series, "SendersTimeSeriesVersion", "7"),
            (series, "BusinessType", "A02"),
            (series, "Product", "8716867000016"),
            (series, "ObjectAggregation", "A01"),
            (series, "MeasurementUnit", "MAW"),
            (period, "TimeInterval", interval),
            (period, "Resolution", "PT15M"),
        ] {
            assert_eq!(child(node, name).attribute("v"), Some(expected), "{name}");
        }
        for (node, name, eic) in [
            (root, "SenderIdentification", SELLER),
            (root, "ReceiverIdentification", TSO),
            (series, "InParty", BUYER),
            (series, "OutParty", SELLER),
            (series, "InArea", AREA),
            (series, "OutArea", AREA),
        ] {
            let element = child(node, name);
            assert_eq!(element.attribute("v"), Some(eic), "{name}");
            assert_eq!(element.attribute("codingScheme"), Some("A01"), "{name}");
        }

        let intervals: Vec<_> = period
            .children()
            .filter(|n| n.has_tag_name("Interval"))
            .collect();
        assert_eq!(intervals.len(), slots);
        for (i, element) in intervals.into_iter().enumerate() {
            let index = i + 1;
            assert_eq!(
                child(element, "Pos").attribute("v").unwrap(),
                index.to_string()
            );
            let qty = child(element, "Qty").attribute("v").unwrap();
            assert!(qty.len() <= 5, "at most three fractional digits");
            assert_eq!(
                qty.trim_end_matches('0'),
                format!("0.{index:03}").trim_end_matches('0')
            );
        }
        if let Some(dir) = std::env::var_os("ESS_SCHEMA_CASES") {
            std::fs::write(std::path::Path::new(&dir).join(format!("{day}.xml")), xml).unwrap();
        }
    }
}
