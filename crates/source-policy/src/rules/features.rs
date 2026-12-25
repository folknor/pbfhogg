//! Each consumer feature of the library builds and is tested without the
//! others, and `commands` is only their sum.
//!
//! A feature is a job a consumer comes to do. That claim is held by the
//! sweeps that build one feature alone, and those prove it only while nothing
//! turns the rest on behind them. So this rule holds:
//!
//! - every declared feature is a consumer feature (`CONSUMER`) or a build
//!   feature (`BUILD`), and switches on exactly the features listed there;
//!   `default` is `commands` and nothing else, `commands` is every consumer
//!   feature and nothing else, not even an optional crate of its own;
//! - no gate in the library's sources or tests names `commands` or `default`,
//!   and no target requires either. Two exceptions: the dead-code allowance of
//!   builds without every user of the shared modules (`ALLOWANCE`), and
//!   `mod cancel` in the library's test binary, the inventory of every
//!   command. So a build with all the consumer features is the build with
//!   `commands`, and a test module says which features it needs. Whether it
//!   says so truly is not checked: a module that names one too many drops out
//!   of its feature's sweep;
//! - each consumer feature has a tested sweep of its own name that builds the
//!   library alone with that feature alone, and `minimal` one with none; and
//!   the library's one dev-dependency from this workspace is the test scratch
//!   crate, since a member that depends on the library turns features on in
//!   its test builds;
//! - the dependency rule on `minimal` forbids exactly the library's optional
//!   crates.
//!
//! The gate check is lexical: it refuses `feature = "commands"` wherever the
//! three tokens stand, macro input included, and does not see a feature name
//! a macro assembles.

use std::collections::BTreeSet;

use toml::{Table, Value};

use super::test_modules::{strings, toml_file};
use crate::Corpus;
use crate::lex::{Kind, Source, Tok};

/// The features a consumer selects, with the ones each includes.
const CONSUMER: &[(&str, &[&str])] = &[
    ("changes", &["osc"]),
    ("geocode-builder", &["geocode-reader"]),
    ("geocode-reader", &[]),
    ("geojson", &[]),
    ("inspect", &[]),
    ("osc", &[]),
    ("subset", &[]),
    ("transform", &[]),
];

/// How the library is built and profiled, whatever job it does: outside
/// `commands`.
const BUILD: &[(&str, &[&str])] = &[
    ("hotpath", &[]),
    ("hotpath-alloc", &["hotpath"]),
    ("linux-direct-io", &[]),
    ("linux-io-uring", &[]),
];

/// The features that only sum others, which no gate may name.
const SUMS: [&str; 2] = ["commands", "default"];

/// The one attribute that may name `commands` in the library's sources, as
/// code tokens, on whatever it is put.
const ALLOWANCE: (&str, &str) = ("cfg_attr(not(", "),allow(dead_code))]");

/// The workspace crate the library's tests may use; it depends on `tempfile`
/// alone.
const DEV_MEMBER: &str = "pbfhogg-test-scratch";

const LIB: &str = "crates/lib/";
const TEST_ROOT: &str = "crates/lib/tests/all.rs";
const MINIMAL_RULE: &str = "minimal-library-has-no-optional-crate";

pub fn errors(corpus: &Corpus) -> Vec<String> {
    let mut found =
        super::require_sentinels(corpus, &["crates/lib/src/lib.rs", TEST_ROOT], "features");
    found.extend(gate_errors(corpus));
    let table = |rel: &str| toml_file(&corpus.root, rel);
    let config = table("crates/lib/Cargo.toml").and_then(|library| {
        Ok(Config {
            library,
            workspace: table("Cargo.toml")?,
            checks: table("brokkr.d/checks.toml")?,
            lints: table("brokkr.d/lints.toml")?,
        })
    });
    match config {
        Ok(config) => found.extend(config.errors()),
        Err(error) => found.push(format!("features: {error}")),
    }
    found
}

// ---- gates ----------------------------------------------------------------

fn gate_errors(corpus: &Corpus) -> Vec<String> {
    let mut found = Vec::new();
    for tree in ["crates/lib/src/", "crates/lib/tests/"] {
        for (path, source) in corpus.under(tree) {
            let code = source.code();
            for at in 0..code.len() {
                let Some(name) = names_a_sum(source, &code[at..]) else {
                    continue;
                };
                let around = (&code[..at], &code[at + 3..]);
                let allowed = name == "commands"
                    && if path == TEST_ROOT {
                        is_cancel_gate(source, around)
                    } else {
                        tree.ends_with("src/") && is_allowance(source, around)
                    };
                if !allowed {
                    found.push(format!(
                        "{path}:{}: a gate names `{name}`, which only sums other features; \
                         name the ones that use the item",
                        code[at].line
                    ));
                }
            }
        }
    }
    found
}

/// The sum `feature = "<sum>"` names at the start of `code`.
fn names_a_sum(source: &Source, code: &[Tok]) -> Option<&'static str> {
    let [feature, equals, value, ..] = code else {
        return None;
    };
    if source.name(feature) != Some("feature")
        || !source.is_punct(equals, "=")
        || value.kind != Kind::Str
    {
        return None;
    }
    let value = syn::parse_str::<syn::LitStr>(source.text_of(value)).ok()?;
    SUMS.into_iter().find(|sum| *sum == value.value())
}

fn is_allowance(source: &Source, (before, after): (&[Tok], &[Tok])) -> bool {
    source.compact(before).ends_with(ALLOWANCE.0) && source.compact(after).starts_with(ALLOWANCE.1)
}

fn is_cancel_gate(source: &Source, (before, after): (&[Tok], &[Tok])) -> bool {
    source.compact(before).ends_with("#[cfg(") && source.compact(after).starts_with(")]modcancel;")
}

// ---- configuration --------------------------------------------------------

struct Config {
    library: Table,
    workspace: Table,
    checks: Table,
    lints: Table,
}

fn set<'a>(names: impl IntoIterator<Item = &'a str>) -> BTreeSet<String> {
    names.into_iter().map(str::to_owned).collect()
}

fn entries<'a>(table: &'a Table, key: &str) -> impl Iterator<Item = &'a Table> {
    table
        .get(key)
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(Value::as_table)
}

fn named<'a>(table: &'a Table, key: &str, name: &str) -> Option<&'a Table> {
    entries(table, key).find(|t| t.get("name").and_then(Value::as_str) == Some(name))
}

impl Config {
    fn errors(&self) -> Vec<String> {
        let mut found = self.feature_errors();
        found.extend(self.target_errors());
        found.extend(self.sweep_errors());
        found.extend(self.dependency_errors());
        found.extend(self.dev_member_errors());
        found
    }

    fn dev_member_errors(&self) -> Vec<String> {
        self.dependencies(&["dev-dependencies"])
            .into_iter()
            .filter(|(key, package, spec)| {
                let inherited = spec.get("workspace").and_then(|_| self.inherited(key));
                package != DEV_MEMBER
                    && (spec.get("path").is_some()
                        || inherited.is_some_and(|d| d.get("path").is_some()))
            })
            .map(|(key, ..)| {
                format!(
                    "{LIB}Cargo.toml: dev-dependency `{key}` is a crate of this workspace; one \
                     that depends on the library turns its features on in every test build"
                )
            })
            .collect()
    }

    fn feature_errors(&self) -> Vec<String> {
        let mut found = Vec::new();
        let empty = Table::new();
        let features = self
            .library
            .get("features")
            .and_then(Value::as_table)
            .unwrap_or(&empty);
        let consumer = set(CONSUMER.iter().map(|(name, _)| *name));
        for (sum, wanted) in [("default", set(["commands"])), ("commands", consumer)] {
            let got: BTreeSet<String> = strings(features.get(sum)).into_iter().collect();
            if got != wanted {
                found.push(format!(
                    "{LIB}Cargo.toml: `{sum}` must be exactly {wanted:?}, not {got:?}"
                ));
            }
        }
        let known: Vec<_> = CONSUMER.iter().chain(BUILD).collect();
        for (name, value) in features {
            if SUMS.contains(&name.as_str()) {
                continue;
            }
            let Some((_, wanted)) = known.iter().find(|(n, _)| n == name) else {
                found.push(format!(
                    "{LIB}Cargo.toml: feature `{name}` is new: list it as a consumer or a build \
                     feature in rules/features.rs"
                ));
                continue;
            };
            let got: BTreeSet<String> = strings(Some(value))
                .into_iter()
                .filter(|v| !v.starts_with("dep:") && !v.contains('/'))
                .collect();
            if got != set(wanted.iter().copied()) {
                found.push(format!(
                    "{LIB}Cargo.toml: `{name}` switches on {got:?}, expected {wanted:?}: a \
                     feature that brings another is not tested alone"
                ));
            }
        }
        for (name, _) in known {
            if !features.contains_key(*name) {
                found.push(format!("{LIB}Cargo.toml: no feature `{name}`"));
            }
        }
        // An optional crate no feature names by `dep:` is a feature itself.
        let activated: BTreeSet<String> =
            features.values().flat_map(|v| strings(Some(v))).collect();
        for (key, _) in self.optional() {
            if !activated.contains(&format!("dep:{key}")) {
                found.push(format!(
                    "{LIB}Cargo.toml: no feature activates `dep:{key}`, so the crate is an \
                     implicit feature"
                ));
            }
        }
        found
    }

    fn target_errors(&self) -> Vec<String> {
        ["test", "example", "bench", "bin"]
            .iter()
            .flat_map(|kind| entries(&self.library, kind))
            .filter(|target| {
                strings(target.get("required-features"))
                    .iter()
                    .any(|f| SUMS.contains(&f.as_str()))
            })
            .map(|target| {
                format!(
                    "{LIB}Cargo.toml: target {} requires a feature that only sums others; name \
                     the ones it uses",
                    target.get("name").and_then(Value::as_str).unwrap_or("?")
                )
            })
            .collect()
    }

    /// The sweep of one feature, or of none, is the library, that feature and
    /// nothing else. Any key but `parallel` could build another shape or run
    /// less than the whole of it.
    fn sweep_errors(&self) -> Vec<String> {
        let alone = CONSUMER.iter().map(|(name, _)| (*name, vec![*name]));
        alone
            .chain([("minimal", Vec::new())])
            .filter_map(|(name, features)| {
                let Some(sweep) = named(&self.checks, "check", name) else {
                    return Some(format!("brokkr.d/checks.toml: no tested sweep `{name}`"));
                };
                let mut expected = Table::new();
                expected.insert("name".into(), name.into());
                expected.insert("packages".into(), vec!["pbfhogg"].into());
                expected.insert("no_default_features".into(), true.into());
                expected.insert("features".into(), features.into());
                let mut got = sweep.clone();
                got.remove("parallel");
                (got != expected).then(|| {
                    format!(
                        "brokkr.d/checks.toml: sweep `{name}` must build the library alone with \
                         only its own feature: {expected:?}"
                    )
                })
            })
            .collect()
    }

    fn dependency_errors(&self) -> Vec<String> {
        let Some(rule) = named(&self.lints, "dependency_rule", MINIMAL_RULE) else {
            return vec![format!(
                "brokkr.d/lints.toml: no dependency rule `{MINIMAL_RULE}`"
            )];
        };
        let mut found = Vec::new();
        let mut scope = rule.clone();
        scope.remove("forbid");
        let mut expected = Table::new();
        expected.insert("name".into(), MINIMAL_RULE.into());
        expected.insert("sweep".into(), "minimal".into());
        expected.insert("from".into(), "pbfhogg".into());
        expected.insert("kinds".into(), vec!["normal", "build"].into());
        if scope != expected {
            found.push(format!(
                "brokkr.d/lints.toml: `{MINIMAL_RULE}` must be {expected:?} and a forbid list"
            ));
        }
        let forbidden: BTreeSet<String> = strings(rule.get("forbid")).into_iter().collect();
        let optional: BTreeSet<String> = self.optional().into_iter().map(|(_, p)| p).collect();
        if forbidden != optional {
            found.push(format!(
                "brokkr.d/lints.toml: `{MINIMAL_RULE}` forbids {forbidden:?}, but the library's \
                 optional crates are {optional:?}"
            ));
        }
        found
    }

    /// The library's optional normal and build dependencies: the manifest key,
    /// which `dep:` names, and the package, which a dependency rule names.
    fn optional(&self) -> Vec<(String, String)> {
        self.dependencies(&["dependencies", "build-dependencies"])
            .into_iter()
            .filter(|(.., spec)| spec.get("optional").and_then(Value::as_bool) == Some(true))
            .map(|(key, package, _)| (key, package))
            .collect()
    }

    /// Every library dependency of these kinds, target tables included: its
    /// manifest key, its package and its entry.
    fn dependencies(&self, kinds: &[&str]) -> Vec<(String, String, &Value)> {
        let targets = self.library.get("target").and_then(Value::as_table);
        let tables = [&self.library].into_iter().chain(
            targets
                .into_iter()
                .flat_map(Table::values)
                .filter_map(Value::as_table),
        );
        tables
            .flat_map(|t| kinds.iter().filter_map(|kind| t.get(*kind)))
            .filter_map(Value::as_table)
            .flatten()
            .map(|(key, spec)| {
                let package = spec
                    .get("package")
                    .or_else(|| {
                        spec.get("workspace")
                            .and_then(|_| self.inherited(key))
                            .and_then(|d| d.get("package"))
                    })
                    .and_then(Value::as_str)
                    .unwrap_or(key);
                (key.clone(), package.to_owned(), spec)
            })
            .collect()
    }

    /// The workspace's entry for a dependency a member inherits.
    fn inherited(&self, key: &str) -> Option<&Value> {
        self.workspace
            .get("workspace")
            .and_then(|w| w.get("dependencies"))
            .and_then(|d| d.get(key))
    }
}

#[cfg(test)]
mod tests {
    use super::{CONSUMER, Config, TEST_ROOT, gate_errors};
    use crate::Corpus;

    fn gates(path: &str, src: &str) -> usize {
        gate_errors(&Corpus::from_sources([(path, src)])).len()
    }

    #[test]
    fn a_gate_on_a_sum_is_found_in_every_spelling() {
        for src in [
            "#[cfg(feature = \"commands\")]\nmod a;",
            "#[cfg(any(feature = \"osc\", feature = \"default\"))]\nmod a;",
            "#[cfg_attr(feature = \"commands\", allow(dead_code))]\nmod a;",
            "#[cfg_attr(not(feature = \"commands\"), allow(unused))]\nmod a;",
            "#[cfg_attr(not(feature = \"default\"), allow(dead_code))]\nmod a;",
            "#[cfg_attr(not(feature = \"commands\"), allow(dead_code), cfg(test))]\nmod a;",
            "fn f() -> bool { cfg!(feature = r\"commands\") }",
            "fn f() -> bool { cfg!(feature = \"command\\x73\") }",
            "#[cfg(r#feature = \"commands\")]\nmod a;",
            "m! { #[cfg(feature = \"commands\")] mod a; }",
        ] {
            assert_eq!(gates("crates/lib/src/a.rs", src), 1, "{src}");
            assert_eq!(gates("crates/lib/tests/a.rs", src), 1, "{src}");
        }
        assert_eq!(
            gates(
                "crates/lib/src/a.rs",
                "// feature = \"commands\"\n#[cfg(feature = \"changes\")]\nmod a;"
            ),
            0
        );
    }

    #[test]
    fn only_the_allowance_and_the_inventory_name_a_sum() {
        for allowance in [
            "#![cfg_attr(not(feature = \"commands\"), allow(dead_code))]",
            "#[cfg_attr(not(feature = \"commands\"), allow(dead_code))]\npub(crate) mod a;",
        ] {
            assert_eq!(gates("crates/lib/src/lib.rs", allowance), 0);
            assert_eq!(gates("crates/lib/tests/a.rs", allowance), 1);
        }
        let cancel = "#[cfg(feature = \"commands\")]\nmod cancel;";
        assert_eq!(gates(TEST_ROOT, cancel), 0);
        assert_eq!(gates("crates/lib/tests/a.rs", cancel), 1);
        assert_eq!(gates("crates/lib/src/lib.rs", cancel), 1);
        assert_eq!(
            gates(TEST_ROOT, "#[cfg(feature = \"commands\")]\nmod cancelled;"),
            1
        );
    }

    const LIBRARY: &str = r#"
[features]
default = ["commands"]
changes = ["osc", "dep:quick-xml"]
geocode-builder = ["geocode-reader"]
geocode-reader = []
geojson = []
inspect = ["dep:json"]
osc = ["dep:quick-xml"]
subset = []
transform = []
commands = ["changes", "geocode-builder", "geocode-reader", "geojson", "inspect", "osc", "subset", "transform"]
hotpath = ["dep:hotpath", "hotpath/hotpath"]
hotpath-alloc = ["hotpath", "hotpath/hotpath-alloc"]
linux-direct-io = []
linux-io-uring = []
[dependencies]
libc = "1"
quick-xml = { version = "1", optional = true }
json = { workspace = true, optional = true }
[target.'cfg(unix)'.dependencies]
hotpath = { version = "1", optional = true }
[dev-dependencies]
proptest = "1"
pbfhogg-test-scratch = { path = "../test-scratch" }
[[test]]
name = "all"
"#;
    const WORKSPACE: &str = r#"
[workspace.dependencies]
json = { version = "1", package = "serde_json" }
pbfhogg-cli = { path = "crates/cli" }
"#;
    const LINTS: &str = r#"
[[dependency_rule]]
name = "minimal-library-has-no-optional-crate"
sweep = "minimal"
from = "pbfhogg"
kinds = ["normal", "build"]
forbid = ["hotpath", "quick-xml", "serde_json"]
"#;

    fn checks() -> String {
        CONSUMER
            .iter()
            .map(|(name, _)| (*name, format!("\"{name}\"")))
            .chain([("minimal", String::new())])
            .map(|(name, feature)| {
                format!(
                    "[[check]]\nname = \"{name}\"\npackages = [\"pbfhogg\"]\n\
                     no_default_features = true\nfeatures = [{feature}]\n\
                     parallel = {{ budget = \"cores\" }}\n"
                )
            })
            .collect()
    }

    /// The findings with the first `from` in the named file made `to`.
    fn changed(file: &str, from: &str, to: &str) -> Vec<String> {
        let edit = |name: &str, text: &str| {
            let text = if name == file {
                assert!(text.contains(from), "{from}");
                text.replacen(from, to, 1)
            } else {
                text.to_owned()
            };
            text.parse().expect("fixture parses")
        };
        Config {
            library: edit("library", LIBRARY),
            workspace: edit("workspace", WORKSPACE),
            checks: edit("checks", &checks()),
            lints: edit("lints", LINTS),
        }
        .errors()
    }

    #[test]
    fn the_configuration_as_ruled_passes() {
        assert_eq!(changed("", "", ""), Vec::<String>::new());
    }

    /// File, text, what it becomes, and what the one finding says.
    const BREAKS: &[(&str, &str, &str, &str)] = &[
        (
            "library",
            "default = [\"commands\"]",
            "default = [\"commands\", \"dep:json\"]",
            "`default` must be",
        ),
        (
            "library",
            "commands = [\"changes\", ",
            "commands = [",
            "`commands` must be",
        ),
        (
            "library",
            "commands = [",
            "commands = [\"dep:json\", ",
            "`commands` must be",
        ),
        (
            "library",
            "subset = []",
            "subset = [\"commands\"]",
            "`subset` switches on",
        ),
        (
            "library",
            "geojson = []",
            "geojson = [\"transform\"]",
            "`geojson` switches on",
        ),
        (
            "library",
            "subset = []",
            "subset = []\nroute = []",
            "feature `route` is new",
        ),
        (
            "library",
            "linux-io-uring = []\n",
            "",
            "no feature `linux-io-uring`",
        ),
        (
            "library",
            "inspect = [\"dep:json\"]",
            "inspect = []",
            "activates `dep:json`",
        ),
        (
            "library",
            "name = \"all\"",
            "name = \"all\"\nrequired-features = [\"commands\"]",
            "target all",
        ),
        (
            "checks",
            "name = \"subset\"",
            "name = \"other\"",
            "no tested sweep `subset`",
        ),
        (
            "checks",
            "features = [\"osc\"]",
            "features = [\"osc\", \"subset\"]",
            "sweep `osc`",
        ),
        (
            "checks",
            "packages = [\"pbfhogg\"]",
            "packages = [\"pbfhogg\", \"pbfhogg-cli\"]",
            "sweep `changes`",
        ),
        (
            "checks",
            "no_default_features = true",
            "no_default_features = false",
            "sweep `changes`",
        ),
        (
            "checks",
            "name = \"changes\"",
            "name = \"changes\"\nskip = [\"cat\"]",
            "sweep `changes`",
        ),
        (
            "checks",
            "features = []",
            "features = [\"osc\"]",
            "sweep `minimal`",
        ),
        (
            "lints",
            "minimal-library",
            "other-library",
            "no dependency rule",
        ),
        ("lints", "sweep = \"minimal\"", "sweep = \"all\"", "must be"),
        (
            "lints",
            "from = \"pbfhogg\"",
            "from = \"*\"\nexcept = [\"pbfhogg\"]",
            "must be",
        ),
        ("lints", "\"quick-xml\", ", "", "optional crates are"),
        (
            "library",
            "proptest = \"1\"",
            "tool = { path = \"../cli\", package = \"pbfhogg-cli\" }",
            "dev-dependency `tool`",
        ),
        (
            "library",
            "proptest = \"1\"",
            "pbfhogg-cli = { workspace = true }",
            "dev-dependency `pbfhogg-cli`",
        ),
        (
            "workspace",
            ", package = \"serde_json\"",
            "",
            "optional crates are",
        ),
    ];

    #[test]
    fn every_way_out_of_a_feature_alone_is_found() {
        for &(file, from, to, needle) in BREAKS {
            let found = changed(file, from, to);
            assert_eq!(found.len(), 1, "{to}: {found:?}");
            assert!(found[0].contains(needle), "{to}: {found:?}");
        }
    }
}
