//! `crates/lib/src/commands/` is private to the library.
//!
//! What the library offers of a command is what its group's module re-exports
//! (ADR-0012), so neither `commands` nor a declaration in it is `pub`.
//! `commands/mod.rs` holds module declarations, imports and type aliases only:
//! shared code has a module of its own. What the groups re-export is for the
//! `public_surface` rule, and that every operation is in the cancellation
//! sweeps for `cancel_sweeps`.
//!
//! The rule reads the declarations as syn sees them, whatever feature gates
//! them, and refuses `#[path]`, inline modules and macro calls, which could
//! hide one. Outside its promise: what a macro expands to, and a library root
//! other than `crates/lib/src/lib.rs`.

use syn::{Item, Visibility};

use super::test_modules::redirects;
use crate::Corpus;
use crate::lex::Source;

const ROOT: &str = "crates/lib/src/lib.rs";
const COMMANDS: &str = "crates/lib/src/commands/mod.rs";

pub fn errors(corpus: &Corpus) -> Vec<String> {
    let read = |path: &str, audit: fn(&Source) -> Result<(), String>| {
        corpus
            .files
            .get(path)
            .ok_or_else(|| "missing from the corpus".to_owned())
            .and_then(audit)
            .map_err(|error| format!("{path}: {error}"))
    };
    [read(ROOT, private_commands), read(COMMANDS, declarations)]
        .into_iter()
        .filter_map(Result::err)
        .collect()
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

/// `commands/mod.rs` declares modules in files of their own, and nothing `pub`.
fn declarations(source: &Source) -> Result<(), String> {
    for item in parse(source)?.items {
        let vis = match item {
            Item::Mod(module) => {
                if module.content.is_some() || redirects(&module.attrs)? {
                    return Err(format!(
                        "module `{}` is not in a file of its own name",
                        module.ident
                    ));
                }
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
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn source(text: &str) -> Source {
        Source::new(text.to_owned())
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
        assert_eq!(declarations(&source(text)), Ok(()));
        for (text, needle) in [
            ("pub mod one;", "a `pub` item"),
            ("pub use a::b;", "a `pub` item"),
            ("pub type R = u8;", "a `pub` item"),
            ("mod one { mod two; }", "file of its own name"),
            ("#[path = \"x.rs\"]\nmod one;", "file of its own name"),
            ("include!(\"x.rs\");", "something else"),
            ("fn f() {}", "something else"),
            ("mod one", "does not parse"),
        ] {
            pbfhogg_test_scratch::refused(declarations(&source(text)), needle);
        }
    }
}
