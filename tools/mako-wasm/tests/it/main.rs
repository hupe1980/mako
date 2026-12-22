//! The parity check's native half: every committed request answered by
//! [`mako_wasm::call`] exactly as committed. `scripts/parity.mjs` holds the
//! WebAssembly build to the same answers.
//!
//! `BLESS_WASM_PARITY=1` rewrites the answers after a deliberate change.

use std::path::PathBuf;

fn dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/parity")
}

#[test]
fn the_module_answers_every_committed_request_as_committed() {
    let requests = std::fs::read_to_string(dir().join("requests.jsonl")).expect("requests");
    let answers: Vec<String> = requests
        .lines()
        .filter(|l| !l.is_empty())
        .map(mako_wasm::call)
        .collect();
    let path = dir().join("answers.jsonl");
    let got = answers.join("\n") + "\n";
    if std::env::var_os("BLESS_WASM_PARITY").is_some() {
        std::fs::write(&path, got).expect("write answers");
        return;
    }
    let want = std::fs::read_to_string(&path).expect("answers; bless with BLESS_WASM_PARITY=1");
    for (i, (g, w)) in got.lines().zip(want.lines()).enumerate() {
        assert_eq!(g, w, "request {} answers differently", i + 1);
    }
    assert_eq!(got.lines().count(), want.lines().count(), "answer count");
}

/// SR-099: input over the limit is refused before anything is parsed.
#[test]
fn an_oversized_message_is_refused_unparsed() {
    let text = "UNA:+.? '".to_owned() + &"X".repeat(mako_wasm::MAX_INPUT_BYTES + 1);
    let answer = mako_wasm::call(&serde_json::json!({ "op": "check", "text": text }).to_string());
    assert!(answer.contains("\"eingabe_zu_gross\""), "{answer}");
}

#[test]
fn escaped_text_is_measured_after_json_decoding() {
    let limit = mako_wasm::MAX_INPUT_BYTES;
    for bytes in [limit - 1, limit, limit + 1] {
        let text = "\n".repeat(bytes);
        let request = serde_json::json!({"op": "check", "text": text}).to_string();
        let answer: serde_json::Value = serde_json::from_str(&mako_wasm::call(&request)).unwrap();
        let code = if bytes > limit {
            "eingabe_zu_gross"
        } else {
            "eingabe_leer"
        };
        assert_eq!(answer["refused"]["code"], code);
    }
}

#[test]
fn inspector_spans_index_the_original_browser_text() {
    let answer = mako_wasm::call(r#"{"op":"sample","name":"utilmd-55001"}"#);
    let sample: serde_json::Value = serde_json::from_str(&answer).unwrap();
    let sample = sample["ok"]["text"].as_str().unwrap();
    for (syntax, date, value) in [
        ("UNOC:3", "261001", "Prüfung"),
        ("UNOC:4::7", "20261001", "Prüfung"),
        ("UNOY:4", "20261001", "𝄞 Prüfung"),
    ] {
        let text = format!(
            "\u{feff}{}",
            sample
                .replace("UNB+UNOC:3", &format!("UNB+{syntax}"))
                .replacen("+261001:", &format!("+{date}:"), 1)
                .replace("UNT+24+", &format!("FTX+AAI+++{value}'UNT+25+"))
        );
        let request = serde_json::json!({"op": "check", "text": text});
        let result: serde_json::Value =
            serde_json::from_str(&mako_wasm::call(&request.to_string())).unwrap();
        let segments = result["ok"]["nachrichten"][0]["segmente"]
            .as_array()
            .unwrap();
        assert!(segments.iter().any(|segment| segment["tag"] == "FTX"));
        let units: Vec<u16> = text.encode_utf16().collect();
        for segment in segments {
            let start = segment["start"].as_u64().unwrap() as usize;
            let end = segment["end"].as_u64().unwrap() as usize;
            let raw = String::from_utf16(&units[start..end]).unwrap();
            if segment["tag"] == "FTX" {
                assert!(raw.contains(value), "{raw}");
            }
            assert!(raw.starts_with(segment["tag"].as_str().unwrap()), "{raw}");
            assert!(raw.ends_with('\''), "{raw}");
        }
    }
    let text = sample.replace("UNT+", "FTX+AAI+++𝄞'UNT+");
    let request = serde_json::json!({"op":"check", "text":text});
    let result: serde_json::Value =
        serde_json::from_str(&mako_wasm::call(&request.to_string())).unwrap();
    assert_eq!(result["refused"]["code"], "zeichenrepertoire_ungueltig");
}
