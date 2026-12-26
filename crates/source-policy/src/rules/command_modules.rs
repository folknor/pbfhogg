//! `crates/lib/src/commands/` is private to the library, and every module in
//! it is accounted for: a command that the cancellation sweeps run, or a
//! helper named here.
//!
//! What the library offers of a command is what its group's module re-exports
//! (ADR-0012), so neither `commands` nor a declaration in it is `pub`. The
//! tests in `crates/lib/tests/cancel.rs` need the list of commands, and no
//! visibility tells a command from a helper. So `HELPERS` does, and the
//! audit holds that the modules declared are the helpers and the names of the
//! `sweeps!` call together, with none in both; the call also has the names in
//! `OUTSIDE`, which are no module of `commands`. A module that is added fails
//! until it is put in one of the two; in the call, it needs scenarios too,
//! since `cancel.rs` checks the call against its registry.
//!
//! The audit reads the declarations as syn sees them, whatever feature gates
//! them, and refuses what could hide one: `#[path]` on `commands` or in it, a
//! macro call, an inline module, a raw or repeated name. `commands/mod.rs`
//! holds module declarations, imports and type aliases only: shared code has
//! a module of its own.
//!
//! It counts modules. A further operation in a module that is swept already,
//! or one put in a helper, is for review. Outside its promise too: what a
//! macro expands to, and a library root other than `crates/lib/src/lib.rs`.

use std::collections::BTreeSet;

use syn::{Item, Visibility};

use super::test_modules::redirects;
use crate::Corpus;
use crate::lex::{Kind, Source};

const ROOT: &str = "crates/lib/src/lib.rs";
const COMMANDS: &str = "crates/lib/src/commands/mod.rs";
const SWEEPS: &str = "crates/lib/tests/cancel.rs";

/// Modules of `commands` that are no command: what commands share, and parts
/// of one that are large enough to stand alone.
const HELPERS: [&str; 14] = [
    "blob_merge",
    "clean",
    "descriptors",
    "framed_blocks",
    "header_overrides",
    "input_front",
    "output_header",
    "pbf_output",
    "prepared",
    "relation_closure",
    "spatial",
    "split",
    "tag_select",
    "way_locations",
];

/// Swept names that are no module of `commands`: the index builder is in
/// `geocode_index`.
const OUTSIDE: [&str; 1] = ["geocode_builder"];

pub fn errors(corpus: &Corpus) -> Vec<String> {
    let read = |path: &str, audit: fn(&Source) -> Result<Vec<String>, String>| {
        corpus
            .files
            .get(path)
            .ok_or_else(|| "missing from the corpus".to_owned())
            .and_then(audit)
            .map_err(|error| format!("{path}: {error}"))
    };
    let (root, declared, swept) = (
        read(ROOT, |source| private_commands(source).map(|()| Vec::new())),
        read(COMMANDS, declarations),
        read(SWEEPS, swept_names),
    );
    let listed = distinct(
        HELPERS
            .iter()
            .chain(&OUTSIDE)
            .map(|n| (*n).to_owned())
            .collect(),
    );
    let mut found: Vec<String> = [root.err(), listed.err()].into_iter().flatten().collect();
    match (declared, swept) {
        (Ok(declared), Ok(swept)) => found.extend(partition(&declared, &swept, &HELPERS)),
        (declared, swept) => found.extend([declared.err(), swept.err()].into_iter().flatten()),
    }
    found
}

fn parse(source: &Source) -> Result<syn::File, String> {
    syn::parse_file(&source.text)
        .map_err(|e| format!("line {}: does not parse: {e}", e.span().start().line))
}

/// The name rustc reads: `r#name` is `name`.
fn plain(ident: &syn::Ident) -> String {
    let text = ident.to_string();
    text.strip_prefix("r#").unwrap_or(&text).to_owned()
}

/// `mod commands;` once, not `pub`, and read from where rustc looks by itself.
fn private_commands(source: &Source) -> Result<(), String> {
    let file = parse(source)?;
    let modules: Vec<_> = file
        .items
        .iter()
        .filter_map(|item| match item {
            Item::Mod(module) if plain(&module.ident) == "commands" => Some(module),
            _ => None,
        })
        .collect();
    let [module] = modules[..] else {
        return Err(format!(
            "{} declarations of `mod commands`, expected one",
            modules.len()
        ));
    };
    if matches!(module.vis, Visibility::Public(_)) {
        return Err(
            "`commands` is `pub`; export what is needed from the module of its group".to_owned(),
        );
    }
    if module.content.is_some() || redirects(&module.attrs)? {
        return Err("`commands` is not read from commands/mod.rs".to_owned());
    }
    Ok(())
}

/// The names of the modules declared in `commands/mod.rs`.
fn declarations(source: &Source) -> Result<Vec<String>, String> {
    let mut names = Vec::new();
    for item in parse(source)?.items {
        let vis = match item {
            Item::Mod(module) => {
                let name = module.ident.to_string();
                if module.content.is_some() || redirects(&module.attrs)? {
                    return Err(format!("module `{name}` is not in a file of its own name"));
                }
                names.push(name);
                module.vis
            }
            Item::Use(item) => item.vis,
            Item::Type(item) => item.vis,
            _ => {
                return Err(
                    "holds something else than modules, imports and type aliases".to_owned(),
                );
            }
        };
        if matches!(vis, Visibility::Public(_)) {
            return Err(
                "a `pub` item; export it from the module of its group, and make this one \
                 `pub(crate)`"
                    .to_owned(),
            );
        }
    }
    distinct(names)
}

/// The names in the one `sweeps!` call.
fn swept_names(source: &Source) -> Result<Vec<String>, String> {
    let file = parse(source)?;
    let calls: Vec<_> = file
        .items
        .iter()
        .filter_map(|item| match item {
            Item::Macro(call) => {
                let name = call.mac.path.segments.last()?;
                (plain(&name.ident) == "sweeps").then_some(call)
            }
            _ => None,
        })
        .collect();
    let [call] = calls[..] else {
        return Err(format!(
            "{} calls of `sweeps!` at file level, expected one",
            calls.len()
        ));
    };
    if !call.attrs.is_empty() {
        return Err("the `sweeps!` call has an attribute".to_owned());
    }
    let list = Source::new(call.mac.tokens.to_string());
    let mut names = Vec::new();
    for (at, tok) in list.code().iter().enumerate() {
        match at % 2 {
            0 if matches!(tok.kind, Kind::Ident | Kind::RawIdent) => {
                names.push(list.text_of(tok).to_owned());
            }
            1 if list.is_punct(tok, ",") => {}
            _ => return Err("the `sweeps!` call holds more than names and commas".to_owned()),
        }
    }
    distinct(names)
}

/// `names`, unless one is spelled raw or occurs twice.
fn distinct(names: Vec<String>) -> Result<Vec<String>, String> {
    let mut seen = BTreeSet::new();
    for name in &names {
        if name.starts_with("r#") {
            return Err(format!("`{name}` is a raw name"));
        }
        if !seen.insert(name) {
            return Err(format!("`{name}` occurs twice"));
        }
    }
    Ok(names)
}

fn partition(declared: &[String], swept: &[String], helpers: &[&str]) -> Vec<String> {
    let is_in = |names: &[String], name: &str| names.iter().any(|n| n == name);
    let mut found = Vec::new();
    for name in declared {
        match (
            helpers.contains(&name.as_str()),
            is_in(swept, name),
            OUTSIDE.contains(&name.as_str()),
        ) {
            (_, _, true) => found.push(format!(
                "{COMMANDS}: `{name}` is the name of something outside `commands`"
            )),
            (false, false, false) => found.push(format!(
                "{COMMANDS}: is `{name}` a command? Then give it scenarios in {SWEEPS}; if not, \
                 list it in HELPERS of the `command_modules` rule"
            )),
            (true, true, false) => {
                found.push(format!("`{name}` is both swept as a command and a helper"));
            }
            _ => {}
        }
    }
    for name in helpers {
        if !is_in(declared, name) {
            found.push(format!("helper `{name}` is no module of `commands`"));
        }
    }
    for name in swept {
        if !is_in(declared, name) && !OUTSIDE.contains(&name.as_str()) {
            found.push(format!(
                "{SWEEPS}: `{name}` is swept and no module of `commands`"
            ));
        }
    }
    for name in OUTSIDE {
        if !is_in(swept, name) {
            found.push(format!("{SWEEPS}: `{name}` is not swept"));
        }
    }
    found
}

#[cfg(test)]
mod tests {
    use super::*;

    fn source(text: &str) -> Source {
        Source::new(text.to_owned())
    }

    fn names(names: &[&str]) -> Vec<String> {
        names.iter().map(|n| (*n).to_owned()).collect()
    }

    #[test]
    fn commands_is_private_and_in_its_own_file() {
        let gated = "#[cfg(feature = \"a\")]\npub(crate) mod commands;\npub mod other;";
        assert_eq!(private_commands(&source(gated)), Ok(()));
        for (text, needle) in [
            ("pub mod commands;", "is `pub`"),
            ("pub mod r#commands;", "is `pub`"),
            (
                "#[cfg(any())]\nmod commands;\npub mod r#commands;",
                "2 declarations",
            ),
            ("mod other;", "0 declarations"),
            (
                "#[cfg(a)]\nmod commands;\n#[cfg(b)]\nmod commands;",
                "2 declarations",
            ),
            ("mod commands {}", "not read from"),
            ("#[path = \"x.rs\"]\nmod commands;", "not read from"),
            (
                "#[cfg_attr(a, path = \"x.rs\")]\nmod commands;",
                "cfg_attr modules",
            ),
        ] {
            pbfhogg_test_scratch::refused(private_commands(&source(text)), needle);
        }
    }

    #[test]
    fn every_declaration_is_read_or_refused() {
        let text = "//! mod doc;\nuse a::b;\npub(crate) type R = u8;\n\
                    #[cfg(feature = \"a\")] pub(crate) mod one;\nmod\n  two;\n\
                    #[cfg_attr(not(a), allow(dead_code))]\npub(super) mod three;\n\
                    // pub mod four;\npub(in crate::commands) mod five;";
        assert_eq!(
            declarations(&source(text)),
            Ok(names(&["one", "two", "three", "five"]))
        );
        for (text, needle) in [
            ("pub mod one;", "a `pub` item"),
            ("pub use a::b;", "a `pub` item"),
            ("pub type R = u8;", "a `pub` item"),
            ("mod one { mod two; }", "file of its own name"),
            ("#[path = \"x.rs\"]\nmod one;", "file of its own name"),
            ("include!(\"x.rs\");", "something else"),
            ("fn f() {}", "something else"),
            (
                "#[cfg(a)]\nmod one;\n#[cfg(b)]\nmod one;",
                "`one` occurs twice",
            ),
            ("mod r#one;", "raw name"),
            ("mod one", "does not parse"),
        ] {
            pbfhogg_test_scratch::refused(declarations(&source(text)), needle);
        }
    }

    #[test]
    fn the_sweeps_call_is_a_list_of_names() {
        let text = "macro_rules! sweeps { () => {} }\nsweeps!(\n    one, // a\n    two,\n);";
        assert_eq!(swept_names(&source(text)), Ok(names(&["one", "two"])));
        assert_eq!(
            swept_names(&source("sweeps!(one, two);")),
            Ok(names(&["one", "two"]))
        );
        for (text, needle) in [
            ("fn f() { sweeps!(one); }", "0 calls"),
            ("sweeps!(one);\nsweeps!(two);", "2 calls"),
            ("sweeps!(one);\nr#sweeps!(two);", "2 calls"),
            ("#[cfg(any())]\nsweeps!(one);", "an attribute"),
            ("sweeps!(one two);", "more than names"),
            ("sweeps!(one, one);", "`one` occurs twice"),
        ] {
            pbfhogg_test_scratch::refused(swept_names(&source(text)), needle);
        }
    }

    #[test]
    fn a_module_is_a_command_or_a_helper() {
        let swept = names(&["one", "geocode_builder"]);
        assert_eq!(
            partition(&names(&["one", "help"]), &swept, &["help"]),
            Vec::<String>::new()
        );
        for (declared, swept, needle) in [
            (vec!["one", "help", "new"], swept.clone(), "is `new` a"),
            (vec!["one"], swept.clone(), "helper `help` is no module"),
            (vec!["help"], swept.clone(), "`one` is swept and no"),
            (
                vec!["one", "help"],
                names(&["one", "help", "geocode_builder"]),
                "both swept",
            ),
            (
                vec!["one", "help"],
                names(&["one"]),
                "`geocode_builder` is not swept",
            ),
            (
                vec!["one", "help", "geocode_builder"],
                swept.clone(),
                "outside `commands`",
            ),
        ] {
            let found = partition(&names(&declared), &swept, &["help"]);
            assert_eq!(found.len(), 1, "{found:?}");
            assert!(found[0].contains(needle), "{found:?}");
        }
    }
}
