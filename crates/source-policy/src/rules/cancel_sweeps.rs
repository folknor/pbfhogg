//! Every operation of the library is in the cancellation sweeps, by a scenario
//! that runs it, and every public method that takes a host has a test.
//!
//! The operations are the public functions that take a `&Host`, which the
//! `public_surface` rule finds whatever module they are in. The `sweeps!` call
//! in `crates/lib/tests/cancel.rs` has to name all of them, by their public
//! paths, and nothing else but methods (below). So a new operation fails the audit
//! until it has a scenario.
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
//! - the call is a statement of the function's own body, `call?;` or
//!   `let x = call?;`, or its last expression, and carries no attribute. It
//!   stands in no branch, loop or closure, and neither before it nor in its
//!   statement is a `return`, or a macro that is not known to go on;
//! - no other operation is called on the way;
//! - no local name hides a function of the file or the host, and no function has
//!   two definitions.
//!
//! Closures, async blocks and nested items are not read, since nothing says
//! that they run. The rule compares source shapes. It does not prove what runs:
//! a function called earlier can fail or never return, and a run that nothing
//! stops has to succeed in the sweep's own tests. Nor does it count the modes of an
//! operation, which `sweeps!` describes in words; the markers and counters a
//! scenario names after `shows` are for the sweeps to look for.
//!
//! A public method that takes a `&Host`, which `public_surface` finds too, hands
//! out a value, and what a tripped token does to that depends on the value. So a
//! method is swept like an operation, in a group named by its type, or it is
//! called by its full path in a test of `crates/lib/tests/host_methods.rs`, in a
//! statement of the test's own body. What the test then asserts is not looked at.
//! A scenario may call a method that is not swept, to make what its operation
//! takes.

use std::collections::{BTreeMap, BTreeSet, HashSet};

use syn::parse::{Parse, ParseStream};
use syn::visit::{self, Visit};
use syn::{Expr, ExprCall, Item, ItemFn, LitStr, Pat, Stmt, Token};

use super::public_surface::{is_host, methods, operations};
use crate::Corpus;
use crate::lex::Source;

const SWEEPS: &str = "crates/lib/tests/cancel.rs";
const METHODS: &str = "crates/lib/tests/host_methods.rs";

pub fn errors(corpus: &Corpus) -> Vec<String> {
    let (operations, methods) = match (operations(corpus), methods(corpus)) {
        (Ok(operations), Ok(methods)) => (operations, methods),
        // The walk's own errors are the `public_surface` rule's to report;
        // those about hosts are not.
        (Err(errors), _) | (_, Err(errors)) => return errors,
    };
    let Some(sweeps) = corpus.files.get(SWEEPS) else {
        return vec![format!("{SWEEPS} is missing")];
    };
    let Some(tests) = corpus.files.get(METHODS) else {
        return vec![format!("{METHODS} is missing")];
    };
    let full = |paths: BTreeSet<String>| -> BTreeSet<String> {
        paths
            .iter()
            .map(|path| format!("pbfhogg::{path}"))
            .collect()
    };
    let methods = full(methods);
    let (errors, swept) = audit(sweeps, &full(operations), &methods);
    let mut found: Vec<_> = errors
        .into_iter()
        .map(|error| format!("{SWEEPS}: {error}"))
        .collect();
    let left: BTreeSet<String> = methods.difference(&swept).cloned().collect();
    match tested(tests, &left) {
        Ok(tested) => found.extend(left.difference(&tested).map(|path| {
            format!(
                "`{path}` takes a `&Host`; sweep it in {SWEEPS}, or call it by that path in a \
                 test of {METHODS}, in a statement of the test's own body"
            )
        })),
        Err(error) => found.push(format!("{METHODS}: {error}")),
    }
    found
}

/// Those of `methods` that a test of `source` calls where it must get to.
fn tested(source: &Source, methods: &BTreeSet<String>) -> Result<BTreeSet<String>, String> {
    let file = syn::parse_file(&source.text).map_err(|error| format!("does not parse: {error}"))?;
    let mut calls = Straight::default();
    for item in &file.items {
        if let Item::Fn(function) = item
            && runs_as_a_test(&function.attrs)
        {
            for stmt in reached(&function.block) {
                calls.visit_stmt(stmt);
            }
        }
    }
    Ok(methods.intersection(&calls.0).cloned().collect())
}

/// Whether a function is a test that every run of the suite with its features
/// runs, and that has to return.
fn runs_as_a_test(attrs: &[syn::Attribute]) -> bool {
    attrs.iter().any(|attr| attr.path().is_ident("test"))
        && attrs.iter().all(|attr| {
            let path = attr.path();
            ["test", "doc", "allow", "expect"]
                .iter()
                .any(|known| path.is_ident(known))
                || (path.is_ident("cfg")
                    && matches!(attr.parse_args::<syn::Meta>(),
                        Ok(syn::Meta::NameValue(only)) if only.path.is_ident("feature")))
        })
}

/// The statements of `block` that a run gets to, unless a call before them does
/// not return: those without an attribute, before the first that has a `return`
/// or a macro that may not go on. A `?` is passed over, since what it returns is
/// an error.
fn reached(block: &syn::Block) -> impl Iterator<Item = &Stmt> {
    let mut over = false;
    block.stmts.iter().filter(move |stmt| {
        let mut leaves = Leaves(false);
        leaves.visit_stmt(stmt);
        over |= leaves.0;
        let attrs = match stmt {
            Stmt::Local(local) => &local.attrs[..],
            Stmt::Expr(expr, _) => expr_attrs(expr),
            Stmt::Macro(call) => &call.attrs,
            Stmt::Item(_) => &[],
        };
        !over && attrs.is_empty()
    })
}

/// Whether something can leave the function.
struct Leaves(bool);

impl<'ast> Visit<'ast> for Leaves {
    fn visit_expr_closure(&mut self, _: &'ast syn::ExprClosure) {}
    fn visit_expr_async(&mut self, _: &'ast syn::ExprAsync) {}
    fn visit_item(&mut self, _: &'ast Item) {}

    fn visit_expr_return(&mut self, _: &'ast syn::ExprReturn) {
        self.0 = true;
    }

    fn visit_macro(&mut self, call: &'ast syn::Macro) {
        self.0 |= ![
            "assert",
            "assert_eq",
            "assert_ne",
            "format",
            "matches",
            "vec",
        ]
        .iter()
        .any(|known| call.path.is_ident(known));
    }
}

/// The paths of the calls in a statement that run whenever it does.
#[derive(Default)]
struct Straight(BTreeSet<String>);

impl<'ast> Visit<'ast> for Straight {
    fn visit_expr_closure(&mut self, _: &'ast syn::ExprClosure) {}
    fn visit_expr_async(&mut self, _: &'ast syn::ExprAsync) {}
    fn visit_item(&mut self, _: &'ast Item) {}
    fn visit_expr_if(&mut self, _: &'ast syn::ExprIf) {}
    fn visit_expr_match(&mut self, _: &'ast syn::ExprMatch) {}
    fn visit_expr_while(&mut self, _: &'ast syn::ExprWhile) {}
    fn visit_expr_for_loop(&mut self, _: &'ast syn::ExprForLoop) {}
    fn visit_expr_loop(&mut self, _: &'ast syn::ExprLoop) {}
    fn visit_block(&mut self, _: &'ast syn::Block) {}

    fn visit_expr_binary(&mut self, binary: &'ast syn::ExprBinary) {
        self.visit_expr(&binary.left);
        if !matches!(binary.op, syn::BinOp::And(_) | syn::BinOp::Or(_)) {
            self.visit_expr(&binary.right);
        }
    }

    fn visit_expr_call(&mut self, call: &'ast ExprCall) {
        if let Expr::Path(function) = &*call.func
            && let Some(path) = spelled(&function.path)
        {
            self.0.insert(path);
        }
        visit::visit_expr_call(self, call);
    }
}

fn expr_attrs(expr: &Expr) -> &[syn::Attribute] {
    match expr {
        Expr::Call(expr) => &expr.attrs,
        Expr::MethodCall(expr) => &expr.attrs,
        Expr::Try(expr) => &expr.attrs,
        _ => &[],
    }
}

/// `sweeps! { name = path { operation: "left out" => [light "mode" => run]; } }`,
/// where `run` can be followed by `shows ["marker", "counter=1"]`.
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
            if list.peek(syn::Ident) {
                let shows: syn::Ident = list.parse()?;
                if shows != "shows" {
                    return Err(syn::Error::new(shows.span(), "not `shows`"));
                }
                let shown;
                syn::bracketed!(shown in list);
                let shown =
                    syn::punctuated::Punctuated::<LitStr, Token![,]>::parse_terminated(&shown)?;
                if shown.is_empty() {
                    return Err(syn::Error::new(shows.span(), "`shows` nothing"));
                }
            }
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

/// What is wrong with the sweeps in `source`, and what they sweep. `methods` may
/// be swept, `operations` have to be.
fn audit(
    source: &Source,
    operations: &BTreeSet<String>,
    methods: &BTreeSet<String>,
) -> (Vec<String>, BTreeSet<String>) {
    let (functions, sweeps) = match registry(source) {
        Ok(read) => read,
        Err(error) => return (vec![error], BTreeSet::new()),
    };
    let named: BTreeSet<String> = sweeps
        .0
        .iter()
        .flat_map(|group| {
            let path = |op: &Swept| format!("{}::{}", group.path, op.name);
            group.operations.iter().map(path)
        })
        .collect();
    let functions: BTreeMap<_, _> = functions
        .iter()
        .map(|function| (function.sig.ident.to_string(), function))
        .collect();
    // A method that is not swept is setup.
    let known: BTreeSet<String> = operations
        .iter()
        .chain(methods.intersection(&named))
        .cloned()
        .collect();

    let mut found = Vec::new();
    let mut swept = BTreeSet::new();
    for group in &sweeps.0 {
        for op in &group.operations {
            let path = format!("{}::{}", group.path, op.name);
            if !known.contains(&path) {
                found.push(format!(
                    "`{path}` is swept and nothing public that takes a `&Host`"
                ));
            }
            if op.scenarios.is_empty() {
                found.push(format!("`{path}` has no scenario"));
            }
            for scenario in &op.scenarios {
                found.extend(
                    scenario_errors(&path, scenario, &functions, &known)
                        .into_iter()
                        .map(|error| format!("`{path}`, scenario `{scenario}`: {error}")),
                );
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
    (found, swept)
}

fn scenario_errors(
    path: &str,
    scenario: &str,
    functions: &BTreeMap<String, &ItemFn>,
    operations: &BTreeSet<String>,
) -> Vec<String> {
    let mut reading = Reading {
        functions,
        operations,
        seen: BTreeSet::new(),
        called: BTreeSet::new(),
        errors: Vec::new(),
    };
    reading.function(scenario);
    let Reading {
        called, mut errors, ..
    } = reading;
    // What could not be read says why already.
    if errors.is_empty() && !called.contains(path) {
        errors.push("does not call it with its own host".to_owned());
    }
    for other in called.iter().filter(|other| *other != path) {
        errors.push(format!("calls `{other}` too"));
    }
    errors
}

/// The functions of the file, and its one `sweeps!` call.
fn registry(source: &Source) -> Result<(Vec<ItemFn>, Sweeps), String> {
    let file = syn::parse_file(&source.text).map_err(|error| format!("does not parse: {error}"))?;
    let calls: Vec<_> = file
        .items
        .iter()
        .filter_map(|item| match item {
            Item::Macro(call) if call.mac.path.is_ident("sweeps") => Some(call),
            _ => None,
        })
        .collect();
    let [call] = calls[..] else {
        return Err(format!(
            "{} calls of `sweeps!` at file level, expected one",
            calls.len()
        ));
    };
    if call.attrs.iter().any(|attr| !attr.path().is_ident("doc")) {
        return Err("the `sweeps!` call has an attribute".to_owned());
    }
    let sweeps = call
        .mac
        .parse_body()
        .map_err(|error| format!("the `sweeps!` call is not read: {error}"))?;
    let functions: Vec<_> = file
        .items
        .into_iter()
        .filter_map(|item| match item {
            Item::Fn(function) => Some(function),
            _ => None,
        })
        .collect();
    let mut names = BTreeSet::new();
    for function in &functions {
        let name = function.sig.ident.to_string();
        if names.contains(&name) {
            return Err(format!("`{name}` has two definitions"));
        }
        names.insert(name);
    }
    Ok((functions, sweeps))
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
            straight: reached(&function.block).filter_map(result_of).collect(),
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
    /// Those of them that are a statement the function gets to.
    straight: HashSet<*const ExprCall>,
    called: Vec<String>,
    helpers: Vec<String>,
    errors: Vec<String>,
}

impl Body<'_> {
    fn pass_on(&mut self, value: &Expr) {
        self.passed_on.extend(call_in(value));
    }
}

/// The call that `value` is, or is after `.map(...)`.
fn call_in(value: &Expr) -> Option<*const ExprCall> {
    match value {
        Expr::Call(call) => Some(std::ptr::from_ref(call)),
        Expr::MethodCall(method) if method.method == "map" => call_in(&method.receiver),
        _ => None,
    }
}

/// The call whose result a statement passes on: `call?;`, `let x = call?;` or
/// `call` at the end.
fn result_of(stmt: &Stmt) -> Option<*const ExprCall> {
    let value = match stmt {
        Stmt::Expr(value, None) => value,
        Stmt::Expr(value @ Expr::Try(_), Some(_)) => value,
        Stmt::Local(local) => match local.init.as_ref()? {
            init if init.diverge.is_none() && matches!(&*init.expr, Expr::Try(_)) => &init.expr,
            _ => return None,
        },
        _ => return None,
    };
    match value {
        Expr::Try(tried) => call_in(&tried.expr),
        value => call_in(value),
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
                } else if !self.straight.contains(&std::ptr::from_ref(call)) {
                    self.errors.push(format!(
                        "may not get to `{path}`: call it in a statement of the function's own \
                         body, with no attribute and nothing before it that can leave"
                    ));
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
        let operations = ["sort", "merge"].map(|name| format!("pbfhogg::transform::{name}"));
        let methods = BTreeSet::from(["pbfhogg::Scratch::create".to_owned()]);
        audit(&Source::new(text), &BTreeSet::from(operations), &methods)
            .0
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
            "fn sort(host: &Host) -> R { let s = pbfhogg::Scratch::create(host)?; assert!(s.ok()); \
             #[cfg(hooks)] host.arm(); if s.odd() { s.fix(); } pbfhogg::transform::sort(s, host)?; Ok(()) }",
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
        for body in [
            "if odd() { pbfhogg::transform::sort(host)?; } Ok(())",
            "for x in none() { pbfhogg::transform::sort(host)?; } Ok(())",
            "odd() && pbfhogg::transform::sort(host)?; Ok(())",
            "let Some(x) = pbfhogg::transform::sort(host)? else { panic!() }; Ok(())",
            "{ pbfhogg::transform::sort(host)?; } Ok(())",
            "if odd() { return Ok(()); } pbfhogg::transform::sort(host)",
            "skip!(); pbfhogg::transform::sort(host)",
            "pbfhogg::transform::sort(if odd() { return Ok(()) } else { 1 }, host)",
            "#[cfg(any())] pbfhogg::transform::sort(host)?; Ok(())",
            "#[cfg(any())] let x = pbfhogg::transform::sort(host)?; Ok(())",
        ] {
            let text = format!("fn sort(host: &Host) -> R {{ {body} }}");
            let found = found(SORT, &text);
            assert_eq!(found.len(), 1, "{body}: {found:?}");
            assert!(found[0].contains("may not get to"), "{body}: {found:?}");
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
        let operations = BTreeSet::from(["pbfhogg::transform::sort".to_owned()]);
        let none = BTreeSet::new();
        let audit = |text: &str| audit(&Source::new(text.to_owned()), &operations, &none).0;
        let one = format!("sweeps! {{ transform = pbfhogg::transform {{ {SORT} }} }}\n{PLAIN}");
        assert_eq!(audit(&one), Vec::<String>::new());
        let shown = one.replace(
            "=> sort]",
            "=> sort shows [\"A\", \"n=1\"], light \"b\" => sort]",
        );
        assert_eq!(audit(&shown), Vec::<String>::new());
        for (text, needle) in [
            (PLAIN.to_owned(), "0 calls"),
            (format!("{one}\nsweeps! {{}}"), "2 calls"),
            (format!("#[cfg(any())]\n{one}"), "an attribute"),
            (format!("{one}\n#[cfg(any())] {PLAIN}"), "two definitions"),
            (format!("sweeps! {{}}\n{PLAIN}"), "has no scenario; add it"),
            (one.replace("light", "small"), "neither `light` nor"),
            (
                one.replace("[light \"a\" => sort]", "[]"),
                "has no scenario",
            ),
            (one.replace("];", "]"), "not read"),
            (
                one.replace("=> sort]", "=> sort shows []]"),
                "`shows` nothing",
            ),
            (
                one.replace("=> sort]", "=> sort needs [\"A\"]]"),
                "not `shows`",
            ),
            (
                one.replace("];", "]; parse: \"\" => [light \"b\" => sort];"),
                "nothing public that takes",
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

    #[test]
    fn a_method_is_swept_or_called_in_a_test_that_runs() {
        let method = "pbfhogg::Scratch::create";
        let methods = BTreeSet::from([method.to_owned()]);
        let text = "sweeps! { scratch = pbfhogg::Scratch { create: \"\" => [light \"a\" => run]; } }\n\
                    fn run(host: &Host) -> R { pbfhogg::Scratch::create(host).map(drop) }";
        let (errors, swept) = audit(&Source::new(text.to_owned()), &BTreeSet::new(), &methods);
        assert_eq!((errors, &swept), (Vec::new(), &methods));

        let called = |text: String| {
            let tested = tested(&Source::new(text), &methods).expect("parses");
            tested == methods
        };
        for body in [
            "let x = pbfhogg::Scratch::create(&host).expect(\"x\");",
            "assert_sealed(pbfhogg::Scratch::create(&sealed()));",
            "assert!(true); #[cfg(any())] other(); pbfhogg::Scratch::create(&host);",
        ] {
            assert!(called(format!("#[test] fn t() {{ {body} }}")), "{body}");
        }
        for text in [
            "fn t() { pbfhogg::Scratch::create(&host); }",
            "#[test] #[ignore] fn t() { pbfhogg::Scratch::create(&host); }",
            "#[test] #[should_panic] fn t() { pbfhogg::Scratch::create(&host); }",
            "#[test] #[cfg(any())] fn t() { pbfhogg::Scratch::create(&host); }",
            "#[test] fn t() { Scratch::create(&host); }",
            "#[test] fn t() { let f = || pbfhogg::Scratch::create(&host); }",
            "#[test] fn t() { if odd() { pbfhogg::Scratch::create(&host); } }",
            "#[test] fn t() { odd() && pbfhogg::Scratch::create(&host); }",
            "#[test] fn t() { if odd() { return; } pbfhogg::Scratch::create(&host); }",
            "#[test] fn t() { let x = (if odd() { return }, pbfhogg::Scratch::create(&host)); }",
            "#[test] fn t() { #[cfg(any())] let x = pbfhogg::Scratch::create(&host); }",
        ] {
            assert!(!called(text.to_owned()), "{text}");
        }
        assert!(called(
            "#[test] #[cfg(feature = \"x\")] fn t() { pbfhogg::Scratch::create(&host); }"
                .to_owned()
        ));
    }
}
