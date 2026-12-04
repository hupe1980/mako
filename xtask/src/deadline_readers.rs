//! Rust expressions that select deadline catalogue entries.

use std::collections::{BTreeMap, BTreeSet};

use syn::visit::{self, Visit};
use syn::{Expr, ExprCall, ExprLit, ExprPath, ItemConst, ItemFn, ItemMod, Lit};

#[derive(Default)]
pub(super) struct Readers {
    pub calls: BTreeSet<String>,
    pub keys: BTreeSet<String>,
    pub values: BTreeSet<String>,
    pub notices: BTreeSet<(String, String)>,
}

fn named(expr: &Expr) -> Option<String> {
    let Expr::Path(path) = expr else { return None };
    Some(path.path.segments.last()?.ident.to_string())
}

fn literal(expr: &Expr) -> Option<&Lit> {
    let Expr::Lit(ExprLit { lit, .. }) = expr else {
        return None;
    };
    Some(lit)
}

fn requires_test(meta: &syn::Meta) -> bool {
    if meta.path().is_ident("test") {
        return true;
    }
    let syn::Meta::List(list) = meta else {
        return false;
    };
    let Ok(items) = list.parse_args_with(
        syn::punctuated::Punctuated::<syn::Meta, syn::Token![,]>::parse_terminated,
    ) else {
        return false;
    };
    (list.path.is_ident("all") && items.iter().any(requires_test))
        || (list.path.is_ident("any") && items.iter().all(requires_test))
}

fn test_only(attrs: &[syn::Attribute]) -> bool {
    attrs.iter().any(|a| {
        a.path().segments.last().is_some_and(|s| s.ident == "test")
            || (a.path().is_ident("cfg")
                && a.parse_args::<syn::Meta>()
                    .is_ok_and(|meta| requires_test(&meta)))
    })
}

struct FileReaders<'a> {
    result: &'a mut Readers,
    aliases: BTreeMap<String, String>,
    used: BTreeSet<String>,
}

impl<'ast> Visit<'ast> for FileReaders<'_> {
    fn visit_item_mod(&mut self, node: &'ast ItemMod) {
        if !test_only(&node.attrs) {
            visit::visit_item_mod(self, node);
        }
    }

    fn visit_item_fn(&mut self, node: &'ast ItemFn) {
        if !test_only(&node.attrs) {
            self.visit_block(&node.block);
        }
    }

    fn visit_item_impl(&mut self, node: &'ast syn::ItemImpl) {
        if !test_only(&node.attrs) {
            visit::visit_item_impl(self, node);
        }
    }

    fn visit_impl_item_fn(&mut self, node: &'ast syn::ImplItemFn) {
        if !test_only(&node.attrs) {
            self.visit_block(&node.block);
        }
    }

    fn visit_item_const(&mut self, node: &'ast ItemConst) {
        if !test_only(&node.attrs)
            && let Some(Lit::Str(key)) = literal(&node.expr)
        {
            self.aliases.insert(node.ident.to_string(), key.value());
        }
    }

    fn visit_expr_path(&mut self, path: &'ast ExprPath) {
        if let Some(segment) = path.path.segments.last() {
            self.result.values.insert(segment.ident.to_string());
        }
    }

    fn visit_expr_call(&mut self, call: &'ast ExprCall) {
        if let Some(name) = named(&call.func) {
            match (name.as_str(), call.args.len()) {
                ("vorlauf", 1) => {
                    let arg = &call.args[0];
                    if let Some(Lit::Str(key)) = literal(arg) {
                        self.result.keys.insert(key.value());
                    } else if let Some(key) = named(arg) {
                        self.used.insert(key);
                    }
                }
                ("meldepflicht", 2) => {
                    if let (Some(Lit::Int(trigger)), Some(Lit::Int(notice))) =
                        (literal(&call.args[0]), literal(&call.args[1]))
                    {
                        self.result.notices.insert((
                            trigger.base10_digits().into(),
                            notice.base10_digits().into(),
                        ));
                    }
                }
                _ => {}
            }
            self.result.calls.insert(name);
        }
        visit::visit_expr_call(self, call);
    }
}

impl Readers {
    pub fn scan(&mut self, source: &str) -> Result<(), syn::Error> {
        let file = syn::parse_file(source)?;
        if test_only(&file.attrs) {
            return Ok(());
        }
        let mut reader = FileReaders {
            result: self,
            aliases: BTreeMap::new(),
            used: BTreeSet::new(),
        };
        reader.visit_file(&file);
        for name in reader.used {
            if let Some(key) = reader.aliases.get(&name) {
                reader.result.keys.insert(key.clone());
            }
        }
        Ok(())
    }
}

pub fn is_test_source(path: &std::path::Path) -> bool {
    path.file_stem()
        .and_then(|s| s.to_str())
        .is_some_and(|s| s.ends_with("_tests") || s == "tests")
        || path
            .components()
            .any(|part| matches!(part.as_os_str().to_str(), Some("tests" | "benches")))
}
