//! Keep the ordered conversions for each stored event type append-only.

use std::collections::BTreeMap;

use syn::{Expr, ImplItem, ItemImpl, Lit, Type, visit::Visit};

// The independent inventory makes a removed conversion visible even if its
// writer version drops with it. Append the new reader beside its replay test.
pub const HISTORY: &[(&str, &str, &str)] = &[(
    "SupplierChangeEvent",
    "SupplierChangeRejected",
    "rejection_v1_to_v2",
)];

#[derive(Default)]
pub struct Readers {
    chains: BTreeMap<(String, String), Vec<String>>,
    errors: Vec<String>,
}

impl Readers {
    pub fn scan(&mut self, path: &str, source: &str) {
        if !["UPCASTS", "schema_version", "decode_event"]
            .iter()
            .any(|key| source.contains(key))
        {
            return;
        }
        match syn::parse_file(source) {
            Ok(file) => self.visit_file(&file),
            Err(error) => self
                .errors
                .push(format!("{path}: cannot inspect event readers: {error}")),
        }
    }

    pub fn findings(mut self, history: &[(&str, &str, &str)]) -> Vec<String> {
        let mut expected = BTreeMap::<_, Vec<_>>::new();
        for &(owner, event, reader) in history {
            expected
                .entry((owner.to_owned(), event.to_owned()))
                .or_default()
                .push(reader);
        }
        for (key, required) in expected {
            let actual = self.chains.remove(&key).unwrap_or_default();
            if actual != required {
                self.errors.push(format!(
                    "{} / {}: historical readers must be preserved in order: expected {required:?}, found {actual:?}",
                    key.0, key.1
                ));
            }
        }
        for ((owner, event), readers) in self.chains {
            self.errors.push(format!("{owner} / {event}: add {readers:?} to check_event_readers::HISTORY with a replay test"));
        }
        self.errors
    }
}

impl<'ast> Visit<'ast> for Readers {
    fn visit_item_impl(&mut self, item: &'ast ItemImpl) {
        let Some((_, path, _)) = &item.trait_ else {
            return;
        };
        let Some(segment) = path.segments.last() else {
            return;
        };
        let Type::Path(ty) = &*item.self_ty else {
            return;
        };
        let owner = &ty.path.segments.last().unwrap().ident;
        for member in &item.items {
            match member {
                ImplItem::Fn(f)
                    if (segment.ident == "EventPayload" && f.sig.ident == "schema_version")
                        || (segment.ident == "Workflow" && f.sig.ident == "decode_event") =>
                {
                    self.errors.push(format!(
                        "{owner}: {} bypasses the common event schema; register UPCASTS instead",
                        f.sig.ident
                    ));
                }
                ImplItem::Const(c) if c.ident == "UPCASTS" && segment.ident == "EventPayload" => {
                    let malformed = || {
                        format!(
                            "{owner}: UPCASTS requires a literal slice of (event type, named conversion) pairs"
                        )
                    };
                    let Expr::Reference(reference) = &c.expr else {
                        self.errors.push(malformed());
                        continue;
                    };
                    let Expr::Array(entries) = &*reference.expr else {
                        self.errors.push(malformed());
                        continue;
                    };
                    for entry in &entries.elems {
                        if let Expr::Tuple(pair) = entry
                            && pair.elems.len() == 2
                            && let Expr::Lit(name) = &pair.elems[0]
                            && let Lit::Str(event) = &name.lit
                            && let Expr::Path(reader) = &pair.elems[1]
                            && let Some(reader) = reader.path.get_ident()
                        {
                            self.chains
                                .entry((owner.to_string(), event.value()))
                                .or_default()
                                .push(reader.to_string());
                        } else {
                            self.errors.push(malformed());
                        }
                    }
                }
                _ => {}
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn version_bumps_require_a_conversion_and_history_keeps_its_order() {
        let history = [("E", "Created", "first"), ("E", "Created", "second")];
        let check = |members: &str| {
            let mut readers = Readers::default();
            readers.scan(
                "fixture",
                &format!("impl engine::EventPayload for E {{ {members} }}"),
            );
            readers.findings(&history)
        };
        let chain = r#"const UPCASTS: &[Step] = &[("Created", first), ("Created", second)];"#;
        assert!(check(chain).is_empty());
        for mutation in [
            String::new(),
            chain.replace(r#"("Created", first), "#, ""),
            chain.replace(r#", ("Created", second)"#, ""),
            chain.replace("first", "other"),
            chain.replace("Created", "Deleted"),
            chain
                .replace("first", "temp")
                .replace("second", "first")
                .replace("temp", "second"),
            format!("{chain} fn schema_version(&self) -> u32 {{ 4 }}"),
        ] {
            assert!(!check(&mutation).is_empty(), "{mutation}");
        }
    }
}
