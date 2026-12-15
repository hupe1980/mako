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

pub fn run(root: &Path) -> bool {
    let dir = root.join("services/makod/src/orchestrator");
    let mut files = Vec::new();
    crate::collect_rs_files(
        std::fs::read_dir(dir).expect("orchestrator sources"),
        &mut files,
    );
    let mut total = 0;
    let mut ok = true;
    for file in files {
        let source = std::fs::read_to_string(&file).expect("read orchestrator");
        let mut check = Check::default();
        check.visit_file(&syn::parse_file(&source).expect("parse orchestrator"));
        total += check.lookups;
        for method in check.errors {
            eprintln!(
                "{}: {method} selects by registry order. Match the addressed original and refuse ambiguity.",
                file.display()
            );
            ok = false;
        }
    }
    println!("check-market-references: {total} registry lookups checked for positional selection");
    ok && total > 0
}

#[cfg(test)]
mod tests {
    use super::*;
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
