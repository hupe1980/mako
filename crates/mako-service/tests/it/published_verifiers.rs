//! Published webhook receivers delegate signature and freshness checks to Standard Webhooks.
//! The sender and both receiver SDKs use the shared interoperability vector.

use std::path::{Path, PathBuf};

/// The repository root, from this test's own location.
fn repo_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../..")
        .canonicalize()
        .expect("the workspace root is two levels above crates/mako-service")
}

/// Every Markdown page an integrator reads: the site and every README.
fn published_pages() -> Vec<PathBuf> {
    fn walk(dir: &Path, out: &mut Vec<PathBuf>) {
        let Ok(entries) = std::fs::read_dir(dir) else {
            return;
        };
        for e in entries.flatten() {
            let p = e.path();
            if p.is_dir() {
                walk(&p, out);
            } else if p.extension().is_some_and(|x| x == "md") {
                out.push(p);
            }
        }
    }
    let root = repo_root();
    let mut pages = Vec::new();
    walk(&root.join("site/content"), &mut pages);
    pages.push(root.join("README.md"));
    for group in ["crates", "services"] {
        for e in std::fs::read_dir(root.join(group))
            .into_iter()
            .flatten()
            .flatten()
        {
            let readme = e.path().join("README.md");
            if readme.is_file() {
                pages.push(readme);
            }
        }
    }
    pages.sort();
    pages
}

/// The fenced blocks of `md` whose info string is `lang`, with their line.
fn fenced_blocks(md: &str, lang: &str) -> Vec<(usize, String)> {
    let mut blocks = Vec::new();
    let mut open: Option<(usize, String)> = None;
    for (n, line) in md.lines().enumerate() {
        let t = line.trim_start();
        match open.as_mut() {
            None if t.starts_with("```") && t.trim_start_matches('`').trim() == lang => {
                open = Some((n + 1, String::new()));
            }
            Some(_) if t.starts_with("```") => blocks.extend(open.take()),
            Some((_, body)) => {
                body.push_str(line);
                body.push('\n');
            }
            None => {}
        }
    }
    blocks
}

/// The pages naming `webhook-signature` that describe the `sha256=` shape.
fn pages_describing_a_hex_body_signature(pages: &[(String, String)]) -> Vec<String> {
    pages
        .iter()
        .filter(|(_, md)| md.contains("webhook-signature"))
        .flat_map(|(name, md)| {
            md.lines()
                .enumerate()
                .filter(|(_, l)| l.contains("sha256="))
                .map(move |(n, l)| format!("{name}:{}: {}", n + 1, l.trim()))
        })
        .collect()
}

fn read_pages() -> Vec<(String, String)> {
    let root = repo_root();
    published_pages()
        .into_iter()
        .map(|p| {
            let md = std::fs::read_to_string(&p)
                .unwrap_or_else(|e| panic!("{} is not readable: {e}", p.display()));
            let name = p.strip_prefix(&root).unwrap_or(&p).display().to_string();
            (name, md)
        })
        .collect()
}

#[test]
fn no_page_describes_a_hex_signature_over_the_body() {
    let found = pages_describing_a_hex_body_signature(&read_pages());
    assert!(
        found.is_empty(),
        "these pages describe `webhook-signature` as `sha256=<hex>` over the body; \
         mako signs Standard Webhooks — `v1,<base64>` over `{{id}}.{{timestamp}}.{{body}}` \
         (`mako_service::webhook::sign`):\n{}",
        found.join("\n")
    );
}

/// The check has to see the shape it exists to refuse.
#[test]
fn a_planted_hex_signature_paragraph_is_found() {
    let planted = vec![(
        "fixture.md".to_owned(),
        "`webhook-signature` carries `sha256=<hex>` over the body.".to_owned(),
    )];
    assert_eq!(pages_describing_a_hex_body_signature(&planted).len(), 1);
}

fn custom_verifiers(pages: &[(String, String)]) -> Vec<String> {
    let mut found = Vec::new();
    for (page, md) in pages
        .iter()
        .filter(|(_, md)| md.contains("webhook-signature"))
    {
        for lang in ["python", "javascript", "typescript"] {
            for (line, code) in fenced_blocks(md, lang) {
                if code.contains("hmac.new(") || code.contains("createHmac(") {
                    found.push(format!("{page}:{line}"));
                }
            }
        }
    }
    found
}

#[test]
fn published_receivers_use_the_standard_webhooks_sdk() {
    let violations = custom_verifiers(&read_pages());
    assert!(
        violations.is_empty(),
        "custom webhook verifiers: {violations:?}"
    );
}

#[test]
fn both_forms_of_a_handwritten_webhook_signature_are_detected() {
    let markdown = "webhook-signature
```python
hmac.new(key, body)
```
```typescript
createHmac(key)
```";
    assert_eq!(
        custom_verifiers(&[("fixture".into(), markdown.into())]),
        ["fixture:2", "fixture:5"]
    );
}

#[test]
fn the_receivers_vector_is_a_delivery_from_the_mako_signer() {
    let vector: serde_json::Value =
        serde_json::from_str(include_str!("../fixtures/webhook.json")).unwrap();
    let headers = mako_service::webhook::configured_headers(
        vector["credential"].as_str().unwrap(),
        vector["id"].as_str().unwrap(),
        vector["timestamp"].as_i64().unwrap(),
        vector["body"].as_str().unwrap().as_bytes(),
    )
    .unwrap();
    assert_eq!(headers[2].1, vector["signature"]);
}
