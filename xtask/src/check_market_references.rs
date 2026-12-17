//! Registry order cannot decide which market transaction receives an answer.

use std::path::Path;
use syn::{Expr, visit::Visit};

#[derive(Default)]
struct Check {
    lookups: usize,
    errors: Vec<String>,
    bindings: Vec<(syn::Ident, bool)>,
}

impl Check {
    fn registry_result(&self, expr: &Expr) -> bool {
        match expr {
            Expr::Path(p) => p.path.get_ident().is_some_and(|id| {
                self.bindings
                    .iter()
                    .rev()
                    .find(|(name, _)| name == id)
                    .is_some_and(|(_, lookup)| *lookup)
            }),
            Expr::MethodCall(call) => {
                call.method == "lookup_correlated" || self.registry_result(&call.receiver)
            }
            Expr::Await(a) => self.registry_result(&a.base),
            Expr::Try(t) => self.registry_result(&t.expr),
            Expr::Paren(p) => self.registry_result(&p.expr),
            Expr::Reference(r) => self.registry_result(&r.expr),
            _ => false,
        }
    }
}

impl<'ast> Visit<'ast> for Check {
    fn visit_block(&mut self, block: &'ast syn::Block) {
        let start = self.bindings.len();
        syn::visit::visit_block(self, block);
        self.bindings.truncate(start);
    }

    fn visit_local(&mut self, local: &'ast syn::Local) {
        syn::visit::visit_local(self, local);
        let pat = match &local.pat {
            syn::Pat::Type(typed) => &*typed.pat,
            pat => pat,
        };
        if let syn::Pat::Ident(binding) = pat {
            let lookup = local
                .init
                .as_ref()
                .is_some_and(|init| self.registry_result(&init.expr));
            self.bindings.push((binding.ident.clone(), lookup));
        }
    }

    fn visit_expr_method_call(&mut self, call: &'ast syn::ExprMethodCall) {
        if call.method == "lookup_correlated" {
            self.lookups += 1;
        }
        if matches!(
            call.method.to_string().as_str(),
            "first"
                | "first_mut"
                | "last_mut"
                | "split_first"
                | "split_last"
                | "nth_back"
                | "take"
                | "skip"
                | "truncate"
                | "get_mut"
                | "last"
                | "next"
                | "next_back"
                | "nth"
                | "pop"
                | "find"
                | "find_map"
                | "swap_remove"
                | "remove"
                | "get"
        ) && self.registry_result(&call.receiver)
        {
            self.errors.push(call.method.to_string());
        }
        syn::visit::visit_expr_method_call(self, call);
    }

    fn visit_expr_index(&mut self, index: &'ast syn::ExprIndex) {
        if self.registry_result(&index.expr) {
            self.errors.push("index".into());
        }
        syn::visit::visit_expr_index(self, index);
    }
}

// Serde treats null as None for Option<T>. A selector must distinguish it
// from omission before the command can fall back to a location lookup.
#[derive(Default)]
struct Selectors {
    checked: usize,
    nullable: Vec<String>,
}

impl<'ast> Visit<'ast> for Selectors {
    fn visit_field(&mut self, field: &'ast syn::Field) {
        let (Some(name), syn::Type::Path(ty)) = (&field.ident, &field.ty) else {
            return;
        };
        if ty.path.segments.last().is_none_or(|s| s.ident != "Option")
            || !matches!(
                name.to_string().as_str(),
                "market_reference"
                    | "registration"
                    | "orders_pid"
                    | "msb_mp_id"
                    | "lf_mp_id"
                    | "sender_mp_id"
                    | "location_id"
                    | "melo_id"
                    | "malo_id"
                    | "anfragender"
                    | "process_id"
                    | "commissioning_process_id"
                    | "upstream_process_id"
                    | "order_id"
            )
        {
            return;
        }
        self.checked += 1;
        let mut strict = false;
        for attr in field.attrs.iter().filter(|a| a.path().is_ident("serde")) {
            let _ = attr.parse_nested_meta(|meta| {
                if meta.path.is_ident("deserialize_with") {
                    let path: syn::LitStr = meta.value()?.parse()?;
                    strict = path.value() == "super::present_selector";
                }
                Ok(())
            });
        }
        if !strict {
            self.nullable.push(name.to_string());
        }
    }
}

pub fn run(root: &Path) -> bool {
    let dir = root.join("services/makod/src");
    let mut files = Vec::new();
    crate::collect_rs_files(std::fs::read_dir(dir).expect("makod sources"), &mut files);
    let mut total = 0;
    let mut checked = 0;
    let mut ok = true;
    for file in files {
        let source = std::fs::read_to_string(&file).expect("read makod source");
        let mut check = Check::default();
        let syntax = syn::parse_file(&source).expect("parse makod source");
        check.visit_file(&syntax);
        if file.starts_with(root.join("services/makod/src/orchestrator/commands_api")) {
            let mut selectors = Selectors::default();
            selectors.visit_file(&syntax);
            checked += selectors.checked;
            for name in selectors.nullable {
                eprintln!(
                    "{}: {name} must reject null with present_selector",
                    file.display()
                );
                ok = false;
            }
        }
        total += check.lookups;
        for method in check.errors {
            eprintln!(
                "{}: {method} selects by registry order. Match the addressed original and refuse ambiguity.",
                file.display()
            );
            ok = false;
        }
    }
    println!(
        "check-market-references: {total} registry lookups and {checked} command selectors checked"
    );
    ok && total > 0 && checked > 0
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn optional_selectors_reject_null_even_in_local_request_types() {
        let mut selectors = Selectors::default();
        selectors.visit_file(&syn::parse_quote! {
            fn answer() {
                struct Request {
                    process_id: Option<ProcessId>,
                    lf_mp_id: Option<MarktpartnerId>,
                    melo_id: Option<MeloId>,
                    #[serde(default)]
                    orders_pid: Option<u32>,
                    #[serde(default, deserialize_with = "super::present_selector")]
                    market_reference: Option<MarketReference>,
                    reason: Option<String>,
                    order_id: SupplierOrderId,
                }
            }
        });
        assert_eq!(selectors.checked, 5);
        assert_eq!(
            selectors.nullable,
            ["process_id", "lf_mp_id", "melo_id", "orders_pid"]
        );
    }

    #[test]
    fn follows_local_aliases_without_leaking_across_blocks() {
        let block: syn::Block = syn::parse_quote!({
            let rows: Vec<_> = registry.lookup_correlated(tenant, key).await?;
            let alias = &rows;
            let filtered = alias.iter().filter(is_open);
            {
                let rows = other();
                rows.first();
            }
            filtered.next();
            rows[0];
            let rows = other();
            rows.first();
        });
        let mut check = Check::default();
        check.visit_block(&block);
        assert_eq!(check.errors, ["next", "index"]);
    }

    #[test]
    fn refuses_selection_before_proving_uniqueness() {
        for suffix in [
            ".into_iter().find(|p| p.open)",
            ".first()",
            ".split_first()",
            ".iter().nth_back(1)",
            ".into_iter().take(1).collect()",
            ".truncate(1)",
            "[0]",
            ".iter().filter(test).next()",
        ] {
            let code = format!("registry.lookup_correlated(tenant, key).await?{suffix}");
            let mut check = Check::default();
            check.visit_expr(&syn::parse_str(&code).unwrap());
            assert_eq!(check.errors.len(), 1);
        }
        let mut check = Check::default();
        check.visit_expr(&syn::parse_quote!(
            registry.lookup_correlated(tenant, key).await?.as_slice()
        ));
        assert_eq!(check.lookups, 1);
        assert!(check.errors.is_empty());
    }
}
