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
//!   operation. So a build with all the consumer features is the build with
//!   `commands`, and a test module says which features it needs. Whether it
//!   says so truly is not checked: a module that names one too many drops out
//!   of its feature's sweep;
//! - no gate in the shared test helpers (`COMMON`) names anything but a build
//!   feature, and each package that mounts them (`MOUNTS`) declares every build
//!   feature and forwards it to the library, so that such a gate means there
//!   what it means here. Any other name is missing there or means something
//!   else, and tests would drop out of that package without a word. Whether a
//!   sweep turns the feature on in both is not checked;
//! - each consumer feature has a tested sweep of its own name that builds the
//!   library alone with that feature alone, and `minimal` one with none; and
//!   the library's one dev-dependency from this workspace is the test scratch
//!   crate, since a member that depends on the library turns features on in
//!   its test builds;
//! - the dependency rule on `minimal` forbids exactly the library's optional
//!   crates;
//! - docs.rs documents the default and the build features that gate public
//!   items (`DOCUMENTED`), and the `docs-rs` lint sweep checks that shape;
//! - each page that is some reader's first (`PAGES`) has the same table of
//!   features, with every one that a consumer can name.
//!
//! The gate checks are lexical: they refuse `feature = "commands"` wherever the
//! three tokens stand, macro input included, and do not see a feature name
//! a macro assembles. The checks of the pages compare lines of text: whether a
//! table is shown, and whether it is true, is for review.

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

/// The build features that gate public items. The others only profile.
const DOCUMENTED: [&str; 2] = ["linux-direct-io", "linux-io-uring"];

/// The target docs.rs builds for. Left open, it is docs.rs's to choose, and
/// the documented features are for Linux.
const DOCS_TARGET: &str = "x86_64-unknown-linux-gnu";

const CRATE_ROOT: &str = "crates/lib/src/lib.rs";

/// What makes docs.rs say which feature an item needs.
const DOC_CFG: &str = "#![cfg_attr(docsrs, feature(doc_cfg))]";

/// The pages on crates.io, on the site and on docs.rs that a reader can meet
/// first. Each has the feature table, word for word the same.
const PAGES: [&str; 3] = ["LIBRARY.md", "docs/guide/install.md", CRATE_ROOT];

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

/// The test helpers other packages mount by path.
const COMMON: &str = "crates/lib/tests/common/";

/// The helper that `pbfhogg-guard-portability` mounts too, by way of the
/// promise guard. That package has no library and no features.
const UNGATED: &str = "crates/lib/tests/common/skip.rs";

/// The packages that mount `common/mod.rs`.
const MOUNTS: [&str; 3] = [
    "crates/bench/Cargo.toml",
    "crates/cli/Cargo.toml",
    "crates/harness/Cargo.toml",
];

const MINIMAL_RULE: &str = "minimal-library-has-no-optional-crate";

pub fn errors(corpus: &Corpus) -> Vec<String> {
    let mut found = super::require_sentinels(
        corpus,
        &[
            "crates/lib/src/lib.rs",
            TEST_ROOT,
            "crates/lib/tests/common/mod.rs",
            UNGATED,
        ],
        "features",
    );
    found.extend(gate_errors(corpus));
    found.extend(common_gate_errors(corpus));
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
    for mount in MOUNTS {
        match table(mount) {
            Ok(manifest) => found.extend(mount_errors(mount, &manifest)),
            Err(error) => found.push(format!("features: {error}")),
        }
    }
    let mut pages = Vec::new();
    for page in PAGES {
        match std::fs::read_to_string(corpus.root.join(page)) {
            Ok(text) => pages.push((page, text)),
            Err(error) => found.push(format!("features: {page}: {error}")),
        }
    }
    found.extend(page_errors(&pages));
    if !pages
        .iter()
        .any(|(page, text)| *page == CRATE_ROOT && text.lines().any(|line| line == DOC_CFG))
    {
        found.push(format!(
            "crates/lib/src/lib.rs: no `{DOC_CFG}`: docs.rs would not say which feature an item needs"
        ));
    }
    found
}

// ---- pages ----------------------------------------------------------------

/// The line a page's feature table begins with.
const TABLE_HEAD: &str = "| Feature | What your program does | What it enables |";

/// The first cell of the row for a build without features.
const NO_FEATURE: &str = "no feature";

/// The lines of a page's feature table, from its head to the first line that
/// is no row.
fn feature_table(text: &str) -> Vec<&str> {
    text.lines()
        .skip_while(|line| *line != TABLE_HEAD)
        .take_while(|line| line.starts_with('|'))
        .collect()
}

/// What a row is for: the feature its first cell names, or the whole cell if
/// it is anything else than one name in backticks.
fn row_name(line: &str) -> &str {
    let cell = line.split('|').nth(1).unwrap_or_default().trim();
    if cell == "`commands` (default)" {
        return "commands";
    }
    cell.strip_prefix('`')
        .and_then(|rest| rest.strip_suffix('`'))
        .unwrap_or(cell)
}

fn page_errors(pages: &[(&str, String)]) -> Vec<String> {
    let mut found = Vec::new();
    let mut wanted: Vec<&str> = CONSUMER
        .iter()
        .map(|(name, _)| *name)
        .chain([NO_FEATURE, "commands"])
        .chain(DOCUMENTED)
        .collect();
    wanted.sort_unstable();
    let Some((first, text)) = pages.first() else {
        return found;
    };
    let table = feature_table(text);
    let mut got: Vec<&str> = table.iter().skip(2).map(|line| row_name(line)).collect();
    got.sort_unstable();
    if got != wanted || table.get(1) != Some(&"|---|---|---|") {
        found.push(format!(
            "{first}: the feature table must begin with `{TABLE_HEAD}` and have one row for \
             each of {wanted:?}, not {got:?}"
        ));
    }
    for (page, text) in &pages[1..] {
        if feature_table(text) != table {
            found.push(format!(
                "{page}: the feature table differs from the one in {first}"
            ));
        }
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

/// Gates in the shared helpers that a mounting package would read otherwise.
fn common_gate_errors(corpus: &Corpus) -> Vec<String> {
    let mut found = Vec::new();
    for (path, source) in corpus.under(COMMON) {
        let code = source.code();
        for at in 0..code.len() {
            let Some(name) = names_a_feature(source, &code[at..]) else {
                continue;
            };
            let line = code[at].line;
            if path == UNGATED {
                found.push(format!(
                    "{path}:{line}: a gate on `{name}`: a package without the library or any \
                     feature mounts this file"
                ));
            } else if !BUILD.iter().any(|(feature, _)| *feature == name) {
                found.push(format!(
                    "{path}:{line}: a gate on `{name}`, which the other packages that mount \
                     this directory lack or mean something else by; gate the `mod` line in \
                     {TEST_ROOT} instead"
                ));
            }
        }
    }
    found
}

/// A mounting package's `linux-direct-io` has to be the library's.
fn mount_errors(path: &str, manifest: &Table) -> Vec<String> {
    let features = manifest.get("features").and_then(Value::as_table);
    BUILD
        .iter()
        .flat_map(|(name, implied)| {
            let has = strings(features.and_then(|table| table.get(*name)));
            // The package's own features too: what the library's bring along
            // does not come back to it.
            std::iter::once(format!("pbfhogg/{name}"))
                .chain(implied.iter().map(ToString::to_string))
                .filter(move |needed| !has.contains(needed))
                .map(move |needed| {
                    format!(
                        "{path}: feature `{name}` must bring `{needed}`: the package mounts \
                         {COMMON}, whose gates may name it"
                    )
                })
        })
        .collect()
}

/// The sum `feature = "<sum>"` names at the start of `code`.
fn names_a_sum(source: &Source, code: &[Tok]) -> Option<&'static str> {
    let name = names_a_feature(source, code)?;
    SUMS.into_iter().find(|sum| *sum == name)
}

/// The name in `feature = "<name>"` at the start of `code`.
fn names_a_feature(source: &Source, code: &[Tok]) -> Option<String> {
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
    Some(value.value())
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
        found.extend(self.docs_errors());
        found
    }

    /// What docs.rs builds, and the sweep that checks it. Held to the letter,
    /// since most other keys, such as one that turns the default off, make another
    /// build. One that does not is added here as well.
    fn docs_errors(&self) -> Vec<String> {
        let mut found = Vec::new();
        let mut settings = Table::new();
        settings.insert("features".into(), DOCUMENTED.to_vec().into());
        settings.insert("targets".into(), vec![DOCS_TARGET].into());
        let got = ["package", "metadata", "docs", "rs"]
            .iter()
            .try_fold(&self.library, |table, key| {
                table.get(*key).and_then(Value::as_table)
            });
        if got != Some(&settings) {
            found.push(format!(
                "{LIB}Cargo.toml: [package.metadata.docs.rs] must be {settings:?}"
            ));
        }
        let mut sweep = Table::new();
        sweep.insert("name".into(), "docs-rs".into());
        sweep.insert("resolve".into(), "alone".into());
        sweep.insert("packages".into(), vec!["pbfhogg"].into());
        sweep.insert("features".into(), DOCUMENTED.to_vec().into());
        sweep.insert("rustflags".into(), vec!["--cfg", "docsrs"].into());
        sweep.insert("when".into(), "gate".into());
        if named(&self.checks, "lint_sweep", "docs-rs") != Some(&sweep) {
            found.push(format!(
                "brokkr.d/checks.toml: the lint sweep `docs-rs` must be {sweep:?}"
            ));
        }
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
                expected.insert("resolve".into(), "alone".into());
                expected.insert("without".into(), vec!["pbfhogg/commands"].into());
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
    use super::{
        BUILD, CONSUMER, Config, SUMS, TABLE_HEAD, TEST_ROOT, UNGATED, common_gate_errors,
        gate_errors, mount_errors, page_errors,
    };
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

    #[test]
    fn a_shared_helper_may_gate_on_a_build_feature_only() {
        let count = |path: &str, feature: &str| {
            let gate = format!("#[cfg(any(unix, feature = \"{feature}\"))]\nfn f() {{}}");
            common_gate_errors(&Corpus::from_sources([(path, gate.as_str())])).len()
        };
        let helper = "crates/lib/tests/common/oracle.rs";
        for (feature, _) in BUILD {
            assert_eq!(count(helper, feature), 0, "{feature}");
            assert_eq!(count(UNGATED, feature), 1, "{feature}");
        }
        for feature in CONSUMER
            .iter()
            .map(|(name, _)| *name)
            .chain(SUMS)
            .chain(["not-listed-yet"])
        {
            assert_eq!(count(helper, feature), 1, "{feature}");
            assert_eq!(count("crates/lib/tests/a.rs", feature), 0, "{feature}");
        }
    }

    #[test]
    fn a_mounting_package_forwards_every_build_feature() {
        let entries: Vec<(&str, String)> = BUILD
            .iter()
            .flat_map(|(name, implied)| {
                std::iter::once(format!("pbfhogg/{name}"))
                    .chain(implied.iter().map(ToString::to_string))
                    .map(move |needed| (*name, needed))
            })
            .collect();
        let manifest = |left_out: Option<&(&str, String)>| -> toml::Table {
            let mut text = "[features]\n".to_owned();
            for (name, _) in BUILD {
                let needed: Vec<&String> = entries
                    .iter()
                    .filter(|entry| entry.0 == *name && Some(*entry) != left_out)
                    .map(|entry| &entry.1)
                    .collect();
                text.push_str(&format!("{name} = {needed:?}\n"));
            }
            text.parse().expect("fixture parses")
        };
        assert_eq!(mount_errors("m", &manifest(None)), Vec::<String>::new());
        for entry in &entries {
            let found = mount_errors("m", &manifest(Some(entry)));
            assert_eq!(found.len(), 1, "{found:?}");
            let expected = format!("feature `{}` must bring `{}`", entry.0, entry.1);
            assert!(found[0].contains(&expected), "{found:?}");
        }
        assert_eq!(mount_errors("m", &toml::Table::new()).len(), entries.len());
    }

    const LIBRARY: &str = r#"
[package.metadata.docs.rs]
features = ["linux-direct-io", "linux-io-uring"]
targets = ["x86_64-unknown-linux-gnu"]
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
                    "[[check]]\nname = \"{name}\"\nresolve = \"alone\"\npackages = [\"pbfhogg\"]\n\
                     without = [\"pbfhogg/commands\"]\n\
                     no_default_features = true\nfeatures = [{feature}]\n\
                     parallel = {{ budget = \"cores\" }}\n"
                )
            })
            .chain([DOCS_SWEEP.to_owned()])
            .collect()
    }

    const DOCS_SWEEP: &str = r#"
[[lint_sweep]]
name = "docs-rs"
resolve = "alone"
packages = ["pbfhogg"]
features = ["linux-direct-io", "linux-io-uring"]
rustflags = ["--cfg", "docsrs"]
when = "gate"
"#;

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
            "resolve = \"alone\"",
            "resolve = \"workspace\"",
            "sweep `changes`",
        ),
        (
            "checks",
            "without = [\"pbfhogg/commands\"]",
            "",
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
            "library",
            "features = [\"linux-direct-io\", \"linux-io-uring\"]",
            "features = [\"linux-direct-io\"]",
            "[package.metadata.docs.rs] must be",
        ),
        (
            "library",
            "targets = [\"x86_64-unknown-linux-gnu\"]",
            "targets = [\"x86_64-unknown-linux-gnu\"]\nno-default-features = true",
            "[package.metadata.docs.rs] must be",
        ),
        (
            "checks",
            "\"--cfg\", \"docsrs\"",
            "",
            "lint sweep `docs-rs` must be",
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

    #[test]
    fn a_page_must_have_the_whole_table_and_the_same() {
        let rows: String = CONSUMER
            .iter()
            .map(|(name, _)| *name)
            .chain(["commands", "linux-direct-io", "linux-io-uring"])
            .map(|name| format!("| `{name}` | does it | that |\n"))
            .collect();
        let table = format!("{TABLE_HEAD}\n|---|---|---|\n| no feature | reads | it |\n{rows}");
        let errors = |first: &str, second: &str| {
            page_errors(&[("a.md", first.to_owned()), ("b.md", second.to_owned())])
        };
        let other = format!("| `inspect` | elsewhere |\n\n{table}\n| `for_each` | order |\n");
        assert_eq!(errors(&table, &other), Vec::<String>::new());

        let reworded = table.replacen("does it", "does more", 1);
        let short = table.replacen("| `subset` | does it | that |\n", "", 1);
        let coreless = table.replacen("| no feature | reads | it |\n", "", 1);
        let unruled = table.replacen("|---|---|---|\n", "", 1);
        let twice = format!("{table}| `subset` | does it | that |\n");
        let unknown = format!("{table}| `extract` | does it | that |\n");
        let none = String::new();
        for (first, second, needle) in [
            (&table, &reworded, "b.md: the feature table differs"),
            (&table, &coreless, "b.md: the feature table differs"),
            (&table, &none, "b.md: the feature table differs"),
            (&short, &short, "a.md: the feature table must"),
            (&coreless, &coreless, "a.md: the feature table must"),
            (&unruled, &unruled, "a.md: the feature table must"),
            (&twice, &twice, "a.md: the feature table must"),
            (&unknown, &unknown, "a.md: the feature table must"),
            (&none, &none, "a.md: the feature table must"),
        ] {
            let found = errors(first, second);
            assert_eq!(found.len(), 1, "{found:?}");
            assert!(found[0].starts_with(needle), "{found:?}");
        }
    }
}
