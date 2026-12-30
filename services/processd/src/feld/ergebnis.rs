//! What a visit has to report, per kind.
//!
//! The types here are the contract: their JSON Schema is what
//! `GET /api/v1/feldauftraege/arten` publishes and what a result is checked
//! against, so a tool that satisfies the one passes the other.

use std::sync::LazyLock;

use jsonschema::Validator;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use time::Date;

use crate::feld::model::Art;

/// A register reading at the visit.
#[derive(JsonSchema)]
#[schemars(deny_unknown_fields)]
pub struct Zaehlerstand {
    /// The register, `1-0:1.8.0`.
    #[schemars(regex(
        pattern = r"^[0-9]-[0-9]{1,2}:[0-9]{1,3}\.[0-9]{1,3}\.[0-9]{1,3}(\*[0-9]{1,3})?$"
    ))]
    pub obis: String,
    /// The reading as a decimal string, in kWh or m³.
    #[schemars(regex(pattern = r"^[0-9]{1,13}(\.[0-9]{1,5})?$"))]
    pub stand: String,
}

/// A meter and where its registers stood.
#[derive(JsonSchema)]
#[schemars(deny_unknown_fields)]
pub struct Zaehler {
    #[schemars(length(min = 1, max = 35))]
    pub geraetenummer: String,
    #[schemars(length(min = 1, max = 20))]
    pub zaehlerstaende: Vec<Zaehlerstand>,
}

/// The new meter and its first reading.
#[derive(JsonSchema)]
#[schemars(deny_unknown_fields)]
pub struct Zaehlereinbau {
    pub eingebaut: Zaehler,
}

/// The last reading of the old meter and the first of the new one.
#[derive(JsonSchema)]
#[schemars(deny_unknown_fields)]
pub struct Zaehlerwechsel {
    pub ausgebaut: Zaehler,
    pub eingebaut: Zaehler,
}

/// The new measuring system and whether it can be reached.
#[derive(JsonSchema)]
#[schemars(deny_unknown_fields)]
pub struct ImsysEinbau {
    /// The basic meter and its first reading.
    pub eingebaut: Zaehler,
    /// The Smart-Meter-Gateway's identification.
    #[schemars(length(min = 1, max = 35))]
    pub smgw_id: String,
    /// The gateway answered over the network while the technician was there.
    pub gateway_erreichbar: bool,
    /// The meter that was removed, where there was one.
    pub ausgebaut: Option<Zaehler>,
}

/// The day the connection or the plant went into operation.
#[derive(JsonSchema)]
#[schemars(deny_unknown_fields)]
pub struct Inbetriebsetzung {
    #[schemars(extend("format" = "date"))]
    pub in_betrieb_seit: String,
}

/// What was changed.
#[derive(JsonSchema)]
#[schemars(deny_unknown_fields)]
pub struct Technikaenderung {
    #[schemars(length(min = 1, max = 2000))]
    pub ausgefuehrt: String,
    /// Installed equipment, where the change installed any.
    #[schemars(length(max = 20))]
    pub geraetenummern: Option<Vec<String>>,
}

/// Why a visit did not bring the work about — the grounds of `E_0286`
/// (Entscheidungsbaum-Diagramme und Codelisten 4.3 Kap. 9.1.3, S. 645), which a failed
/// Änderung der Technik is reported to the market with.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum Grund {
    /// The technician could not get to the installation.
    KeinZugang,
    /// No usable communication link.
    KeineKommunikationsverbindung,
    /// The ordered assignment of resources cannot be realised on site.
    MappingNichtUmsetzbar,
    /// Anything else; `bemerkung` says what.
    Sonstiges,
}

impl Grund {
    /// The ground as `wim.technik-aenderung.ausfuehrung-melden` names it.
    #[must_use]
    pub const fn makod(self) -> &'static str {
        match self {
            Self::KeinZugang => "KEIN_ZUGANG",
            Self::KeineKommunikationsverbindung => "KEINE_KOMMUNIKATIONSVERBINDUNG",
            Self::MappingNichtUmsetzbar => "MAPPING_NICHT_UMSETZBAR",
            Self::Sonstiges => "SONSTIGES",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
enum NurErledigt {
    Erledigt,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
enum NurGescheitert {
    Gescheitert,
}

/// The work is done.
#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct Erledigt<A> {
    #[expect(dead_code, reason = "the discriminator the schema checks")]
    ausgang: NurErledigt,
    /// The German calendar day of the visit.
    #[schemars(with = "String", extend("format" = "date"))]
    besuch_am: Date,
    /// The tool's reference of the documented visit.
    #[schemars(length(max = 200), regex(pattern = r"^\S(.*\S)?$"))]
    bericht: String,
    #[schemars(length(max = 2000))]
    bemerkung: Option<String>,
    /// What this kind of work has to report.
    #[expect(dead_code, reason = "stored as posted, once the schema passed")]
    angaben: A,
}

/// The work is not done and no further visit is planned. A visit that will be
/// repeated is no result: move the appointment instead.
#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
#[schemars(extend(
    "if" = {"properties": {"grund": {"const": "sonstiges"}}},
    "then" = {
        "required": ["bemerkung"],
        "properties": {"bemerkung": {"type": "string", "pattern": "\\S"}}
    }
))]
struct Gescheitert {
    #[expect(dead_code, reason = "the discriminator the schema checks")]
    ausgang: NurGescheitert,
    /// The German calendar day of the visit.
    #[schemars(with = "String", extend("format" = "date"))]
    besuch_am: Date,
    /// The tool's reference of the documented visit.
    #[schemars(length(max = 200), regex(pattern = r"^\S(.*\S)?$"))]
    bericht: String,
    grund: Grund,
    /// Required beside `sonstiges`.
    #[schemars(length(max = 2000))]
    bemerkung: Option<String>,
}

/// One kind of work, and the results it accepts.
#[derive(Debug, Clone, Serialize, utoipa::ToSchema)]
pub struct Beschreibung {
    pub art: Art,
    /// A German label for a screen.
    pub bezeichnung: &'static str,
    /// The JSON Schema (2020-12) of a result with `ausgang: erledigt`.
    pub erledigt: Value,
    /// The JSON Schema (2020-12) of a result with `ausgang: gescheitert`.
    pub gescheitert: Value,
}

struct Kontrakt {
    beschreibung: Beschreibung,
    erledigt: Validator,
}

fn validator(schema: &Value) -> Validator {
    jsonschema::options()
        .should_validate_formats(true)
        .build(schema)
        .expect("a schema derived from a Rust type is valid")
}

static GESCHEITERT: LazyLock<Validator> =
    LazyLock::new(|| validator(schemars::schema_for!(Gescheitert).as_value()));

static KONTRAKTE: LazyLock<Vec<Kontrakt>> = LazyLock::new(|| {
    fn kontrakt<A: JsonSchema>(art: Art, bezeichnung: &'static str) -> Kontrakt {
        let erledigt = schemars::schema_for!(Erledigt<A>).to_value();
        Kontrakt {
            erledigt: validator(&erledigt),
            beschreibung: Beschreibung {
                art,
                bezeichnung,
                erledigt,
                gescheitert: schemars::schema_for!(Gescheitert).to_value(),
            },
        }
    }
    vec![
        kontrakt::<Zaehlereinbau>(Art::Zaehlereinbau, "Zählereinbau"),
        kontrakt::<Zaehlerwechsel>(Art::Zaehlerwechsel, "Zählerwechsel"),
        kontrakt::<ImsysEinbau>(Art::ImsysEinbau, "Einbau iMSys"),
        kontrakt::<Inbetriebsetzung>(Art::Inbetriebsetzung, "Inbetriebsetzung"),
        kontrakt::<Technikaenderung>(Art::Technikaenderung, "Änderung der Technik"),
    ]
});

/// Every kind with the schemas of its results.
#[must_use]
pub fn arten() -> Vec<Beschreibung> {
    KONTRAKTE.iter().map(|k| k.beschreibung.clone()).collect()
}

/// One place in a result that breaks the schema.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Fehler {
    /// JSON Pointer into the posted body; empty for the body itself.
    pub pfad: String,
    pub meldung: String,
}

/// A result that passed the schema of its kind.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Ergebnis {
    /// `None`: the work is done.
    pub grund: Option<Grund>,
    pub besuch_am: Date,
    pub bericht: String,
    pub bemerkung: Option<String>,
    /// The body as it was posted.
    pub body: Value,
}

/// Check `body` as a result of `art`.
///
/// # Errors
///
/// Every place that breaks the schema.
pub fn pruefen(art: Art, body: Value) -> Result<Ergebnis, Vec<Fehler>> {
    let gescheitert = match body["ausgang"].as_str() {
        Some("erledigt") => false,
        Some("gescheitert") => true,
        _ => {
            return Err(vec![Fehler {
                pfad: "/ausgang".to_owned(),
                meldung: "must be \"erledigt\" or \"gescheitert\"".to_owned(),
            }]);
        }
    };
    let schema = if gescheitert {
        &*GESCHEITERT
    } else {
        &KONTRAKTE
            .iter()
            .find(|k| k.beschreibung.art == art)
            .expect("every kind has a contract, held by a test")
            .erledigt
    };
    let fehler: Vec<Fehler> = schema
        .iter_errors(&body)
        .map(|e| Fehler {
            pfad: e.instance_path().to_string(),
            meldung: e.to_string(),
        })
        .collect();
    if !fehler.is_empty() {
        return Err(fehler);
    }
    // The market reads it in the 21025 / 21027, where a `€` takes three
    // characters.
    if gescheitert
        && body["bemerkung"]
            .as_str()
            .is_some_and(|b| !mako_engine::payload::fits_ftx(b))
    {
        return Err(vec![Fehler {
            pfad: "/bemerkung".to_owned(),
            meldung: format!(
                "is longer than the {} characters an IFTSTA carries",
                mako_engine::payload::FTX_MAX
            ),
        }]);
    }
    let lesen = |e: serde_json::Error| {
        vec![Fehler {
            pfad: String::new(),
            meldung: e.to_string(),
        }]
    };
    Ok(if gescheitert {
        let g = Gescheitert::deserialize(&body).map_err(lesen)?;
        Ergebnis {
            grund: Some(g.grund),
            besuch_am: g.besuch_am,
            bericht: g.bericht,
            bemerkung: g.bemerkung,
            body,
        }
    } else {
        let e = Erledigt::<Value>::deserialize(&body).map_err(lesen)?;
        Ergebnis {
            grund: None,
            besuch_am: e.besuch_am,
            bericht: e.bericht,
            bemerkung: e.bemerkung,
            body,
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn zaehler(nummer: &str) -> Value {
        json!({ "geraetenummer": nummer, "zaehlerstaende": [{ "obis": "1-0:1.8.0", "stand": "12.5" }] })
    }

    fn angaben(art: Art) -> Value {
        match art {
            Art::Zaehlereinbau => json!({ "eingebaut": zaehler("1EMH00") }),
            Art::Zaehlerwechsel => {
                json!({ "ausgebaut": zaehler("1EMH00"), "eingebaut": zaehler("1EMH01") })
            }
            Art::ImsysEinbau => json!({
                "eingebaut": zaehler("1EMH01"), "smgw_id": "EPPC0212345678",
                "gateway_erreichbar": true
            }),
            Art::Inbetriebsetzung => json!({ "in_betrieb_seit": "2027-01-05" }),
            Art::Technikaenderung => json!({ "ausgefuehrt": "Wandler eingebaut" }),
        }
    }

    fn erledigt(art: Art) -> Value {
        json!({
            "ausgang": "erledigt", "besuch_am": "2027-01-05", "bericht": "MT-4711",
            "angaben": angaben(art),
        })
    }

    #[test]
    fn every_kind_publishes_a_schema_its_own_result_passes() {
        const ARTEN: [Art; 5] = [
            Art::Zaehlereinbau,
            Art::Zaehlerwechsel,
            Art::ImsysEinbau,
            Art::Inbetriebsetzung,
            Art::Technikaenderung,
        ];
        assert_eq!(arten().iter().map(|b| b.art).collect::<Vec<_>>(), ARTEN);
        for art in ARTEN {
            let ergebnis = pruefen(art, erledigt(art)).expect("passes");
            assert_eq!(
                (ergebnis.grund, ergebnis.bericht.as_str()),
                (None, "MT-4711")
            );
        }
        assert!(
            pruefen(Art::Zaehlerwechsel, erledigt(Art::Zaehlereinbau)).is_err(),
            "an exchange without the old meter's last reading is no result"
        );
    }

    #[test]
    fn a_wrong_result_names_every_place() {
        let mut body = erledigt(Art::Zaehlereinbau);
        body["besuch_am"] = "05.01.2027".into();
        body["angaben"]["eingebaut"]["zaehlerstaende"][0]["stand"] = "12,5".into();
        body["angaben"]["eingebaut"]["farbe"] = "grau".into();
        let pfade: Vec<String> = pruefen(Art::Zaehlereinbau, body)
            .unwrap_err()
            .into_iter()
            .map(|f| f.pfad)
            .collect();
        for pfad in [
            "/besuch_am",
            "/angaben/eingebaut/zaehlerstaende/0/stand",
            "/angaben/eingebaut",
        ] {
            assert!(pfade.iter().any(|p| p == pfad), "{pfad} in {pfade:?}");
        }
        assert_eq!(
            pruefen(Art::Zaehlereinbau, json!({ "ausgang": "teilweise" })).unwrap_err()[0].pfad,
            "/ausgang"
        );
    }

    #[test]
    fn a_failure_names_its_ground_and_explains_any_other() {
        let gescheitert = |grund: &str, bemerkung: Value| {
            pruefen(
                Art::Technikaenderung,
                json!({
                    "ausgang": "gescheitert", "besuch_am": "2027-01-05",
                    "bericht": "MT-4711", "grund": grund, "bemerkung": bemerkung,
                }),
            )
        };
        assert_eq!(
            gescheitert("kein_zugang", Value::Null).unwrap().grund,
            Some(Grund::KeinZugang)
        );
        assert!(gescheitert("sonstiges", Value::Null).is_err());
        assert!(gescheitert("sonstiges", json!("  ")).is_err());
        assert!(gescheitert("sonstiges", json!("Leitung falsch beschriftet")).is_ok());
        assert!(gescheitert("wetter", Value::Null).is_err());
        // The schema's 2000 characters, each three on the wire.
        assert_eq!(
            gescheitert("sonstiges", json!("€".repeat(2000))).unwrap_err()[0].pfad,
            "/bemerkung"
        );
    }

    /// The report to makod names the ground in makod's own words.
    #[test]
    fn every_ground_is_one_makod_reads() {
        use mako_pruefung::msb::technik::TechnikDurchfuehrung;
        for grund in [
            Grund::KeinZugang,
            Grund::KeineKommunikationsverbindung,
            Grund::MappingNichtUmsetzbar,
            Grund::Sonstiges,
        ] {
            assert!(
                serde_json::from_value::<TechnikDurchfuehrung>(grund.makod().into())
                    .is_ok_and(|d| d != TechnikDurchfuehrung::Erfolgreich),
                "{grund:?}"
            );
        }
    }

    /// The Desk writes its result types by hand; its view test sends exactly
    /// these bodies, and every one of them passes here.
    #[test]
    fn the_results_the_desk_sends_pass_the_schema() {
        let sent: serde_json::Map<String, Value> = serde_json::from_str(include_str!(
            "../../../../desk/fixtures/feld-ergebnisse.json"
        ))
        .expect("json");
        for art in KONTRAKTE.iter().map(|k| k.beschreibung.art) {
            let name = serde_json::to_value(art).expect("json");
            let body = sent[name.as_str().expect("a word")].clone();
            pruefen(art, body).unwrap_or_else(|e| panic!("{art:?}: {e:?}"));
        }
        let failed = pruefen(Art::Technikaenderung, sent["gescheitert"].clone()).expect("valid");
        assert_eq!(failed.grund, Some(Grund::Sonstiges));
    }
}
