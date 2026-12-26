//! Every operation of the library is in the cancellation sweeps, by a scenario
//! that runs it.
//!
//! The operations are the public functions that take a `&Host`, which the
//! `public_surface` rule finds whatever module they are in. The `sweeps!` call
//! in `crates/lib/tests/cancel.rs` has to name exactly those, by their public
//! paths. So a new operation fails the audit until it has a scenario.
//!
//! A name in a list does not show what a scenario runs, so the rule reads the
//! scenario functions, and wants them plain:
//!
//! - the operation is called by its full path, `pbfhogg::<module>::<name>(`,
//!   and gets the scenario's own host, since a sweep cancels that one;
//! - a helper on the way there is a function of the same file, called by its
//!   bare name with the scenario's host;
//! - the result of either is returned, or passed on with `?`, with or without a
//!   `.map(...)`. A result that is dropped would leave a check of the tripped
//!   token as the only evidence;
//! - no other operation is called on the way;
//! - no local name hides a function of the file or the host.
//!
//! Closures, async blocks and nested items are not read, since nothing says
//! that they run. The rule compares source shapes. It does not prove what runs:
//! a call can stand in a branch that is never taken. Nor does it count the
//! modes of an operation, which `sweeps!` describes in words, or methods that
//! take a host.

use std::collections::{BTreeMap, BTreeSet, HashSet};

use syn::parse::{Parse, ParseStream};
use syn::visit::{self, Visit};
use syn::{Expr, ExprCall, Item, ItemFn, LitStr, Pat, Stmt, Token};

use super::public_surface::{is_host, operations};
use crate::Corpus;
use crate::lex::Source;

const SWEEPS: &str = "crates/lib/tests/cancel.rs";

pub fn errors(corpus: &Corpus) -> Vec<String> {
    let operations = match operations(corpus) {
        Ok(operations) => operations,
        // The walk's own errors are the `public_surface` rule's to report;
        // those about hosts are not.
        Err(errors) => return errors,
    };
    match corpus.files.get(SWEEPS) {
        None => vec![format!("{SWEEPS} is missing")],
        Some(source) => audit(source, &operations)
            .into_iter()
            .map(|error| format!("{SWEEPS}: {error}"))
            .collect(),
    }
}

/// `sweeps! { name = path { operation: "left out" => [light "mode" => run]; } }`
struct Sweeps(Vec<Group>);

struct Group {
    path: String,
    operations: Vec<Swept>,
}

struct Swept {
    name: String,
    scenarios: Vec<String>,
}

impl Parse for Sweeps {
    fn parse(input: ParseStream<'_>) -> syn::Result<Self> {
        let mut groups = Vec::new();
        while !input.is_empty() {
            input.parse::<syn::Ident>()?;
            input.parse::<Token![=]>()?;
            let path = spelled(&input.parse()?)
                .ok_or_else(|| input.error("a module path with arguments"))?;
            let body;
            syn::braced!(body in input);
            let mut operations = Vec::new();
            while !body.is_empty() {
                operations.push(body.parse()?);
            }
            groups.push(Group { path, operations });
        }
        Ok(Self(groups))
    }
}

impl Parse for Swept {
    fn parse(input: ParseStream<'_>) -> syn::Result<Self> {
        let name = input.parse::<syn::Ident>()?.to_string();
        input.parse::<Token![:]>()?;
        input.parse::<LitStr>()?;
        input.parse::<Token![=>]>()?;
        let list;
        syn::bracketed!(list in input);
        let mut scenarios = Vec::new();
        while !list.is_empty() {
            let weight: syn::Ident = list.parse()?;
            if weight != "light" && weight != "heavy" {
                return Err(syn::Error::new(
                    weight.span(),
                    "neither `light` nor `heavy`",
                ));
            }
            list.parse::<LitStr>()?;
            list.parse::<Token![=>]>()?;
            scenarios.push(list.parse::<syn::Ident>()?.to_string());
            if !list.is_empty() {
                list.parse::<Token![,]>()?;
            }
        }
        input.parse::<Token![;]>()?;
        Ok(Self { name, scenarios })
    }
}

/// `a::b::c`, or none for a path with generic arguments.
fn spelled(path: &syn::Path) -> Option<String> {
    path.segments
        .iter()
        .map(|segment| {
            segment
                .arguments
                .is_none()
                .then(|| segment.ident.to_string())
        })
        .collect::<Option<Vec<_>>>()
        .map(|segments| segments.join("::"))
}

fn audit(source: &Source, operations: &BTreeSet<String>) -> Vec<String> {
    let file = match syn::parse_file(&source.text) {
        Ok(file) => file,
        Err(error) => return vec![format!("does not parse: {error}")],
    };
    let calls: Vec<_> = file
        .items
        .iter()
        .filter_map(|item| match item {
            Item::Macro(call) if call.mac.path.is_ident("sweeps") => Some(call),
            _ => None,
        })
        .collect();
    let [call] = calls[..] else {
        return vec![format!(
            "{} calls of `sweeps!` at file level, expected one",
            calls.len()
        )];
    };
    if call.attrs.iter().any(|attr| !attr.path().is_ident("doc")) {
        return vec!["the `sweeps!` call has an attribute".to_owned()];
    }
    let sweeps: Sweeps = match call.mac.parse_body() {
        Ok(sweeps) => sweeps,
        Err(error) => return vec![format!("the `sweeps!` call is not read: {error}")],
    };
    let operations: BTreeSet<String> = operations
        .iter()
        .map(|op| format!("pbfhogg::{op}"))
        .collect();
    let mut functions = BTreeMap::new();
    for item in &file.items {
        if let Item::Fn(function) = item {
            functions.insert(function.sig.ident.to_string(), function);
        }
    }

    let mut found = Vec::new();
    let mut swept = BTreeSet::new();
    for group in &sweeps.0 {
        for op in &group.operations {
            let path = format!("{}::{}", group.path, op.name);
            if !operations.contains(&path) {
                found.push(format!(
                    "`{path}` is swept and no public function that takes a `&Host`"
                ));
            }
            if op.scenarios.is_empty() {
                found.push(format!("`{path}` has no scenario"));
            }
            for scenario in &op.scenarios {
                let mut reading = Reading {
                    functions: &functions,
                    operations: &operations,
                    seen: BTreeSet::new(),
                    called: BTreeSet::new(),
                    errors: Vec::new(),
                };
                reading.function(scenario);
                let Reading { called, errors, .. } = reading;
                // What could not be read says why already.
                let readable = errors.is_empty();
                found.extend(
                    errors
                        .into_iter()
                        .map(|error| format!("`{path}`, scenario `{scenario}`: {error}")),
                );
                if readable && !called.contains(&path) {
                    found.push(format!(
                        "`{path}`, scenario `{scenario}`: does not call it with its own host"
                    ));
                }
                for other in called.iter().filter(|other| **other != path) {
                    found.push(format!(
                        "`{path}`, scenario `{scenario}`: calls `{other}` too"
                    ));
                }
            }
            if !swept.insert(path.clone()) {
                found.push(format!("`{path}` is swept twice"));
            }
        }
    }
    for path in operations.difference(&swept) {
        found.push(format!(
            "`{path}` takes a `&Host` and has no scenario; add it to `sweeps!`"
        ));
    }
    found
}

/// One scenario, read from its function through its helpers.
struct Reading<'a> {
    functions: &'a BTreeMap<String, &'a ItemFn>,
    operations: &'a BTreeSet<String>,
    seen: BTreeSet<String>,
    called: BTreeSet<String>,
    errors: Vec<String>,
}

impl Reading<'_> {
    fn function(&mut self, name: &str) {
        if !self.seen.insert(name.to_owned()) {
            return;
        }
        let Some(function) = self.functions.get(name) else {
            self.errors
                .push(format!("`{name}` is no function of the file"));
            return;
        };
        let hosts: Vec<_> = function
            .sig
            .inputs
            .iter()
            .filter(|arg| is_host(arg))
            .filter_map(|arg| match arg {
                syn::FnArg::Typed(arg) => match &*arg.pat {
                    Pat::Ident(pat) => Some(pat.ident.to_string()),
                    _ => None,
                },
                syn::FnArg::Receiver(_) => None,
            })
            .collect();
        let [host] = &hosts[..] else {
            self.errors
                .push(format!("`{name}` does not have one named `&Host`"));
            return;
        };
        let mut body = Body {
            host,
            functions: self.functions,
            operations: self.operations,
            passed_on: HashSet::new(),
            called: Vec::new(),
            helpers: Vec::new(),
            errors: Vec::new(),
        };
        if let Some(Stmt::Expr(value, None)) = function.block.stmts.last() {
            body.pass_on(value);
        }
        body.visit_block(&function.block);
        let Body {
            called,
            helpers,
            errors,
            ..
        } = body;
        self.called.extend(called);
        self.errors
            .extend(errors.into_iter().map(|error| format!("`{name}` {error}")));
        for helper in helpers {
            self.function(&helper);
        }
    }
}

/// The body of one function on the way.
struct Body<'a> {
    host: &'a str,
    functions: &'a BTreeMap<String, &'a ItemFn>,
    operations: &'a BTreeSet<String>,
    /// The calls whose result the function returns or passes on with `?`, by
    /// address: the tree is borrowed for the whole reading.
    passed_on: HashSet<*const ExprCall>,
    called: Vec<String>,
    helpers: Vec<String>,
    errors: Vec<String>,
}

impl Body<'_> {
    /// Note the call that `value` is, or is after `.map(...)`.
    fn pass_on(&mut self, value: &Expr) {
        match value {
            Expr::Call(call) => {
                self.passed_on.insert(std::ptr::from_ref(call));
            }
            Expr::MethodCall(method) if method.method == "map" => self.pass_on(&method.receiver),
            _ => {}
        }
    }
}

impl<'ast> Visit<'ast> for Body<'_> {
    fn visit_expr_closure(&mut self, _: &'ast syn::ExprClosure) {}
    fn visit_expr_async(&mut self, _: &'ast syn::ExprAsync) {}
    fn visit_item(&mut self, _: &'ast Item) {}

    fn visit_expr_try(&mut self, tried: &'ast syn::ExprTry) {
        self.pass_on(&tried.expr);
        visit::visit_expr_try(self, tried);
    }

    fn visit_pat_ident(&mut self, pat: &'ast syn::PatIdent) {
        let name = pat.ident.to_string();
        if name == self.host || self.functions.contains_key(&name) {
            self.errors.push(format!("hides `{name}`"));
        }
        visit::visit_pat_ident(self, pat);
    }

    fn visit_expr_call(&mut self, call: &'ast ExprCall) {
        if let Expr::Path(function) = &*call.func
            && let Some(path) = spelled(&function.path)
        {
            let own_host = call
                .args
                .iter()
                .any(|arg| matches!(arg, Expr::Path(arg) if arg.path.is_ident(self.host)));
            let operation = self.operations.contains(&path);
            let helper = own_host && self.functions.contains_key(&path);
            if operation && !own_host {
                self.errors
                    .push(format!("calls `{path}` with another host than its own"));
            } else if operation || helper {
                if !self.passed_on.contains(&std::ptr::from_ref(call)) {
                    self.errors
                        .push(format!("does not pass on the result of `{path}`"));
                }
                if operation {
                    self.called.push(path);
                } else {
                    self.helpers.push(path);
                }
            }
        }
        visit::visit_expr_call(self, call);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const SORT: &str = "sort: \"rest\" => [light \"a\" => sort];";
    const PLAIN: &str = "fn sort(i: &Inputs, host: &pbfhogg::host::Host) -> R { \
                         let x = i.path(\"a\")?; pbfhogg::transform::sort(&x, host).map(drop) }";

    fn found(sweeps: &str, functions: &str) -> Vec<String> {
        let text =
            format!("sweeps! {{ transform = pbfhogg::transform {{ {sweeps} }} }}\n{functions}");
        let operations = ["transform::sort", "transform::merge"].map(str::to_owned);
        audit(&Source::new(text), &BTreeSet::from(operations))
            .into_iter()
            .filter(|error| !error.starts_with("`pbfhogg::transform::merge` takes"))
            .collect()
    }

    #[test]
    fn a_scenario_that_runs_its_operation_passes() {
        for functions in [
            PLAIN,
            "fn sort(host: &Host) -> R { by_path(1, host) }\n\
             fn by_path(n: u8, host: &Host) -> R { let s = pbfhogg::transform::sort(n, host)?; s.check() }",
        ] {
            assert_eq!(found(SORT, functions), Vec::<String>::new(), "{functions}");
        }
    }

    #[test]
    fn a_scenario_that_does_not_show_its_operation_is_refused() {
        for (functions, needle) in [
            ("fn other(host: &Host) {}", "no function of the file"),
            (
                "fn sort() -> R { pbfhogg::transform::sort() }",
                "one named `&Host`",
            ),
            (
                "fn sort(host: &Host) -> R { transform::sort(host) }",
                "does not call it",
            ),
            (
                "fn sort(host: &Host) -> R { let f = || pbfhogg::transform::sort(host); done() }",
                "does not call it",
            ),
            (
                "fn sort(host: &Host) -> R { by(host) }\nfn by(host: &Host) -> R { done() }\n\
                 fn unused(host: &Host) -> R { pbfhogg::transform::sort(host) }",
                "does not call it",
            ),
            (
                "fn sort(host: &Host) -> R { pbfhogg::transform::merge(host)?; \
                 pbfhogg::transform::sort(host) }",
                "calls `pbfhogg::transform::merge` too",
            ),
            (
                "fn sort(host: &Host) -> R { let _ = pbfhogg::transform::sort(host); check() }",
                "does not pass on the result",
            ),
            (
                "fn sort(host: &Host) -> R { by(host); check() }\n\
                 fn by(host: &Host) -> R { pbfhogg::transform::sort(host) }",
                "does not pass on the result of `by`",
            ),
            (
                "fn sort(host: &Host) -> R { let host = other(); pbfhogg::transform::sort(host) }",
                "hides `host`",
            ),
            (
                "fn sort(host: &Host) -> R { let by = f; by(host) }\n\
                 fn by(host: &Host) -> R { pbfhogg::transform::sort(host) }",
                "hides `by`",
            ),
        ] {
            let found = found(SORT, functions);
            assert_eq!(found.len(), 1, "{functions}: {found:?}");
            assert!(found[0].contains(needle), "{functions}: {found:?}");
        }
        // The operation under a host of its own, and then another way to fail.
        let own = found(
            SORT,
            "fn sort(host: &Host) -> R { pbfhogg::transform::sort(&test_host())?; done(host) }",
        );
        assert!(own[0].contains("another host than its own"), "{own:?}");
    }

    #[test]
    fn the_sweeps_are_the_operations() {
        let operations = BTreeSet::from(["transform::sort".to_owned()]);
        let audit = |text: &str| audit(&Source::new(text.to_owned()), &operations);
        let one = format!("sweeps! {{ transform = pbfhogg::transform {{ {SORT} }} }}\n{PLAIN}");
        assert_eq!(audit(&one), Vec::<String>::new());
        for (text, needle) in [
            (PLAIN.to_owned(), "0 calls"),
            (format!("{one}\nsweeps! {{}}"), "2 calls"),
            (format!("#[cfg(any())]\n{one}"), "an attribute"),
            (format!("sweeps! {{}}\n{PLAIN}"), "has no scenario; add it"),
            (one.replace("light", "small"), "neither `light` nor"),
            (
                one.replace("[light \"a\" => sort]", "[]"),
                "has no scenario",
            ),
            (one.replace("];", "]"), "not read"),
            (
                one.replace("];", "]; parse: \"\" => [light \"b\" => sort];"),
                "no public function that takes",
            ),
            (
                one.replace(SORT, &format!("{SORT} {SORT}")),
                "is swept twice",
            ),
        ] {
            let found = audit(&text);
            assert!(!found.is_empty(), "{text}");
            assert!(
                found.iter().any(|f| f.contains(needle)),
                "{needle}: {found:?}"
            );
        }
    }
}
