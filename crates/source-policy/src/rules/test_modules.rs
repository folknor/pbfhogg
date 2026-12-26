//! Every Rust file under a member's `tests/` is reachable from a test target
//! some configured sweep builds, and every module declared in one is
//! enabled in at least one sweep.
//!
//! The graph follows `mod` declarations, `#[path]` attributes and `cfg`
//! gates, evaluated against each sweep in `brokkr.d/checks.toml` (its
//! feature closure per member manifest, its target and its `--cfg`
//! rustflags) on each gate host in `PLATFORMS`, never against this crate's
//! own build, and must hold on every one of them. External
//! modules must be at file scope; inline modules may contain tests but not
//! external declarations. Unknown cfg forms, a `cfg_attr` that could add a `cfg`
//! or `path` (lint-only ones are read past) and a
//! literally named `mod` the parser did not see as a module item (macro
//! input, a function body) fail closed; a module named by a macro
//! metavariable is outside the promise: extend the audit deliberately when the test graph needs a new
//! form. This checks source reachability and module presence, not macro
//! expansion or whether a test executes.

use std::collections::{BTreeSet, HashMap};
use std::path::{Path, PathBuf};

use syn::punctuated::Punctuated;
use syn::spanned::Spanned;
use syn::{Attribute, Expr, Item, Lit, Meta, Token};

use crate::lex::Source;
use crate::{Corpus, normalize, relative};

/// Bare compiler cfgs the project declares in its check-cfg list. One is
/// true in a sweep only when that sweep's rustflags pass `--cfg NAME`.
pub const CUSTOM_CFGS: [&str; 1] = ["pbfhogg_test_hooks"];

/// One module declaration: where, what, its own gates and path.
#[derive(Clone)]
struct Decl {
    line: usize,
    name: String,
    gates: Vec<Meta>,
    path: Option<String>,
    /// Inline content; `None` for an external `mod name;`.
    inline: Option<Vec<Decl>>,
}

/// What the audit reads from one file.
#[derive(Clone)]
struct Shape {
    file_gates: Vec<Meta>,
    decls: Vec<Decl>,
}

pub fn errors(corpus: &Corpus) -> Vec<String> {
    match audit(corpus) {
        Ok(()) => Vec::new(),
        Err(error) => vec![format!("test modules: {error}")],
    }
}

// ---- cfg evaluation -------------------------------------------------------

/// The hosts the gate is claimed to run on: the executable sweeps follow the
/// host architecture, so the audit holds on each of these, not on this
/// crate's own build (a verdict must not depend on the host that checks
/// it). It is the promise guard's supported set (reference/testing.md);
/// riscv64 and other architectures are compile-only coverage, where the
/// guard compiles its cases out by design, not gate hosts.
pub const PLATFORMS: [Platform; 2] = [
    Platform {
        arch: "x86_64",
        endian: "little",
    },
    Platform {
        arch: "aarch64",
        endian: "little",
    },
];

/// One gate host: the target facts a cfg can read beyond the sweep.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Platform {
    pub arch: &'static str,
    pub endian: &'static str,
}

/// The target one sweep compiles for on one platform.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Target {
    pub platform: Platform,
    /// `gnu` or `musl`.
    pub env: &'static str,
}

/// The value of a cfg predicate under `features` (features and the custom
/// cfgs a sweep sets) for `target`.
pub fn cfg_value(meta: &Meta, features: &BTreeSet<String>, target: Target) -> Result<bool, String> {
    let name = meta
        .path()
        .get_ident()
        .map(ToString::to_string)
        .ok_or("unsupported cfg path")?;
    match meta {
        Meta::List(list) => {
            let args = list
                .parse_args_with(Punctuated::<Meta, Token![,]>::parse_terminated)
                .map_err(|e| format!("unsupported cfg {name}: {e}"))?;
            // Evaluate every argument, even after the outcome is known, so
            // unknown syntax is always refused.
            let values = args
                .iter()
                .map(|arg| cfg_value(arg, features, target))
                .collect::<Result<Vec<_>, _>>()?;
            match name.as_str() {
                "all" => Ok(values.iter().all(|v| *v)),
                "any" => Ok(values.iter().any(|v| *v)),
                "not" if values.len() == 1 => Ok(!values[0]),
                _ => Err(format!("unsupported cfg: {name}(..)")),
            }
        }
        Meta::Path(_) => match name.as_str() {
            "test" | "unix" => Ok(true),
            custom if CUSTOM_CFGS.contains(&custom) => Ok(features.contains(custom)),
            _ => Err(format!("unsupported cfg: {name}")),
        },
        Meta::NameValue(pair) => {
            let Expr::Lit(syn::ExprLit {
                lit: Lit::Str(value),
                ..
            }) = &pair.value
            else {
                return Err(format!("unsupported cfg value for {name}"));
            };
            let value = value.value();
            match name.as_str() {
                "feature" => Ok(features.contains(&value)),
                "target_env" => Ok(value == target.env),
                "target_endian" => Ok(value == target.platform.endian),
                "target_arch" => Ok(value == target.platform.arch),
                // `sweep_target` admits only Linux targets.
                "target_os" => Ok(value == "linux"),
                _ => Err(format!("unsupported cfg: {name}")),
            }
        }
    }
}

fn all_true(gates: &[Meta], features: &BTreeSet<String>, target: Target) -> Result<bool, String> {
    let values = gates
        .iter()
        .map(|gate| cfg_value(gate, features, target))
        .collect::<Result<Vec<_>, _>>()?;
    Ok(values.iter().all(|v| *v))
}

/// The custom cfgs a sweep's rustflags set, as `--cfg NAME` or `--cfg=NAME`.
pub fn sweep_cfgs(rustflags: &[String]) -> Result<BTreeSet<String>, String> {
    let mut found = BTreeSet::new();
    for (i, flag) in rustflags.iter().enumerate() {
        if flag == "--cfg" {
            found.insert(
                rustflags
                    .get(i + 1)
                    .ok_or("trailing --cfg in sweep rustflags")?
                    .clone(),
            );
        } else if let Some(name) = flag.strip_prefix("--cfg=") {
            found.insert(name.to_owned());
        }
    }
    Ok(found
        .into_iter()
        .filter(|n| CUSTOM_CFGS.contains(&n.as_str()))
        .collect())
}

// ---- reading one file -----------------------------------------------------

/// Whether an attribute path names `name`: raw prefix stripped (`r#path` is
/// `path` to rustc) and judged on its last segment, so a qualified spelling
/// of a builtin is not read past.
fn named(path: &syn::Path, name: &str) -> bool {
    path.segments.last().is_some_and(|s| {
        let ident = s.ident.to_string();
        ident.strip_prefix("r#").unwrap_or(&ident) == name
    })
}

fn gates_of(attrs: &[Attribute], inner: bool) -> Result<(Vec<Meta>, Option<String>), String> {
    let mut gates = Vec::new();
    let mut paths = Vec::new();
    for attr in attrs {
        let is_inner = matches!(attr.style, syn::AttrStyle::Inner(_));
        if is_inner != inner {
            continue;
        }
        // A `cfg_attr` that can only add lints or docs does not move or gate
        // the module; one that could add `cfg`, `path` or another
        // `cfg_attr`, or that does not parse as metas, is refused.
        if named(attr.path(), "cfg_attr") {
            let refused = attr
                .parse_args_with(Punctuated::<Meta, Token![,]>::parse_terminated)
                .map_or(true, |metas| {
                    metas.len() < 2
                        || metas.iter().skip(1).any(|m| {
                            ["cfg", "path", "cfg_attr"]
                                .iter()
                                .any(|name| named(m.path(), name))
                        })
                });
            if refused {
                return Err(format!(
                    "line {}: cfg_attr modules need explicit audit support",
                    line(attr)
                ));
            }
            continue;
        }
        if named(attr.path(), "cfg") {
            gates.push(
                attr.parse_args::<Meta>()
                    .map_err(|e| format!("line {}: cfg: {e}", line(attr)))?,
            );
        }
        if named(attr.path(), "path") {
            let Meta::NameValue(pair) = &attr.meta else {
                return Err(format!("line {}: unsupported path attribute", line(attr)));
            };
            let Expr::Lit(syn::ExprLit {
                lit: Lit::Str(value),
                ..
            }) = &pair.value
            else {
                return Err(format!("line {}: unsupported path attribute", line(attr)));
            };
            paths.push(value.value());
        }
    }
    if paths.len() > 1 {
        return Err("more than one path attribute on a module".to_owned());
    }
    Ok((gates, paths.pop()))
}

/// Whether `attrs` make rustc read a module from another file than the one
/// its name says; an error on a form [`gates_of`] does not read.
pub(super) fn redirects(attrs: &[Attribute]) -> Result<bool, String> {
    Ok(gates_of(attrs, false)?.1.is_some())
}

fn line(node: &impl Spanned) -> usize {
    node.span().start().line
}

fn decls(items: &[Item], nested: bool) -> Result<Vec<Decl>, String> {
    let mut out = Vec::new();
    for item in items {
        let Item::Mod(module) = item else {
            continue;
        };
        let (mut gates, path) = gates_of(&module.attrs, false)?;
        let inline = match &module.content {
            None if nested => {
                return Err(format!(
                    "line {}: external module inside inline body needs explicit audit support",
                    line(&module.mod_token)
                ));
            }
            None => None,
            Some((_, items)) => {
                let (inner, _) = gates_of(&module.attrs, true)?;
                gates.extend(inner);
                Some(decls(items, true)?)
            }
        };
        out.push(Decl {
            line: line(&module.mod_token),
            name: module.ident.to_string(),
            gates,
            path,
            inline,
        });
    }
    Ok(out)
}

fn count_decls(decls: &[Decl]) -> usize {
    decls
        .iter()
        .map(|d| 1 + d.inline.as_deref().map_or(0, count_decls))
        .sum()
}

/// Read one file's module shape. Every `mod` keyword token must be a
/// declaration the parser reached at item level: one inside macro input or
/// a function body is a module this audit cannot place.
fn shape(source: &Source) -> Result<Shape, String> {
    let file = syn::parse_file(&source.text).map_err(|e| {
        let at = e.span().start();
        format!("line {}: does not parse: {e}", at.line)
    })?;
    let (file_gates, _) = gates_of(&file.attrs, true)?;
    let decls = decls(&file.items, false)?;
    // A `mod $name` built from a macro metavariable names no module the
    // source can place and is outside the promise, as macro expansion is.
    let code = source.code();
    let keywords = code
        .windows(2)
        .filter(|w| source.is_word(&w[0], "mod") && source.name(&w[1]).is_some())
        .count();
    if keywords != count_decls(&decls) {
        return Err(format!(
            "{keywords} `mod` keywords but {} module items: a module inside macro input \
             or a function body needs explicit audit support",
            count_decls(&decls)
        ));
    }
    Ok(Shape { file_gates, decls })
}

// ---- the graph ------------------------------------------------------------

/// Every corpus file the module graph from `root` (repo-relative) mounts
/// under any configuration, `#[path]` targets outside the root's directory
/// included, as repo-relative keys. The same fail-closed shapes as the test
/// graph: a module the parser cannot place is an error, not an omission.
pub fn mounted(corpus: &Corpus, root: &str) -> Result<BTreeSet<String>, String> {
    let mut shapes = Shapes {
        corpus,
        cache: HashMap::new(),
    };
    let graph = shapes.reachable(&[normalize(&corpus.root.join(root))], None)?;
    Ok(graph.iter().map(|p| relative(&corpus.root, p)).collect())
}

/// Shapes by absolute path, read through the corpus once each.
struct Shapes<'a> {
    corpus: &'a Corpus,
    cache: HashMap<PathBuf, Result<Shape, String>>,
}

impl Shapes<'_> {
    fn get(&mut self, path: &Path) -> Result<Shape, String> {
        if let Some(found) = self.cache.get(path) {
            return found.clone();
        }
        let key = relative(&self.corpus.root, path);
        let result = match self.corpus.files.get(&key) {
            Some(source) => shape(source),
            None => Err("declared module missing".to_owned()),
        }
        .map_err(|e| format!("{key}: {e}"));
        self.cache.insert(path.to_path_buf(), result.clone());
        result
    }

    fn exists(&self, path: &Path) -> bool {
        self.corpus
            .files
            .contains_key(&relative(&self.corpus.root, path))
    }

    /// Files reachable from `roots`, skipping those whose inner gates fail.
    /// With `config` `None`, every gate is taken: the union over every
    /// configuration, whatever cfg forms it uses.
    fn reachable(
        &mut self,
        roots: &[PathBuf],
        config: Option<(&BTreeSet<String>, Target)>,
    ) -> Result<BTreeSet<PathBuf>, String> {
        let gated = |gates: &[Meta]| config.map_or(Ok(true), |(f, t)| all_true(gates, f, t));
        // (file, owns its directory). A root, a `mod.rs` and a file loaded
        // through `#[path]` own the directory they sit in, so their children
        // are siblings (rustc_expand's module resolution); an ordinary
        // `foo.rs` keeps its children under `foo/`. The same file mounted
        // both ways resolves its children both ways.
        let mut seen: BTreeSet<(PathBuf, bool)> = BTreeSet::new();
        let mut visited = BTreeSet::new();
        let mut pending: Vec<(PathBuf, bool)> = roots.iter().map(|r| (r.clone(), true)).collect();
        while let Some((path, owns)) = pending.pop() {
            if !seen.insert((path.clone(), owns)) {
                continue;
            }
            let shape = self.get(&path)?;
            if !gated(&shape.file_gates)? {
                continue;
            }
            visited.insert(path.clone());
            let parent = path.parent().map(Path::to_path_buf).unwrap_or_default();
            let base = if owns || path.file_name().is_some_and(|n| n == "mod.rs") {
                parent.clone()
            } else {
                path.with_extension("")
            };
            for decl in &shape.decls {
                // Evaluate every gate, even after a false one, to reject
                // unknown syntax.
                if decl.inline.is_some() || !gated(&decl.gates)? {
                    continue;
                }
                pending.push((self.edge(decl, &base, &parent)?, decl.path.is_some()));
            }
        }
        Ok(visited)
    }

    /// A `#[path]` resolves beside the declaring file (Rust reference, path
    /// attribute), which differs from `base` for a non-mod.rs file; a
    /// default name resolves under `base`.
    fn edge(&self, decl: &Decl, base: &Path, directory: &Path) -> Result<PathBuf, String> {
        if let Some(path) = &decl.path {
            return Ok(normalize(&directory.join(path)));
        }
        let candidates = [
            base.join(format!("{}.rs", decl.name)),
            base.join(&decl.name).join("mod.rs"),
        ];
        let existing: Vec<&PathBuf> = candidates.iter().filter(|p| self.exists(p)).collect();
        match existing[..] {
            [one] => Ok(normalize(one)),
            _ => Err(format!(
                "module {}: expected exactly one of {}",
                decl.name,
                candidates
                    .iter()
                    .map(|p| p.display().to_string())
                    .collect::<Vec<_>>()
                    .join(", ")
            )),
        }
    }
}

/// (line, name) of every declaration, and of those enabled under `features`
/// (their own gates and every enclosing inline module's).
fn presence(
    decls: &[Decl],
    features: &BTreeSet<String>,
    target: Target,
    active: bool,
    out: &mut Seen,
) -> Result<(), String> {
    for decl in decls {
        let on = all_true(&decl.gates, features, target)? && active;
        out.0.insert((decl.line, decl.name.clone()));
        if on {
            out.1.insert((decl.line, decl.name.clone()));
        }
        if let Some(inner) = &decl.inline {
            presence(inner, features, target, on, out)?;
        }
    }
    Ok(())
}

type Identity = (PathBuf, usize, String);

/// Declarations as (line, name): every one, and those enabled.
type Seen = (BTreeSet<(usize, String)>, BTreeSet<(usize, String)>);

/// A disabled declaration is a platform alternative when an enabled module
/// of the same name exists in the file; only never-enabled names fail.
fn require_module_coverage(
    declared: &BTreeSet<Identity>,
    enabled: &BTreeSet<Identity>,
) -> Result<(), String> {
    let enabled_names: BTreeSet<(&PathBuf, &String)> =
        enabled.iter().map(|(p, _, n)| (p, n)).collect();
    let missing: Vec<String> = declared
        .difference(enabled)
        .filter(|(p, _, n)| !enabled_names.contains(&(p, n)))
        .map(|(p, line, n)| format!("{}:{line}: mod {n}", p.display()))
        .collect();
    if missing.is_empty() {
        Ok(())
    } else {
        Err(format!(
            "Test module declarations outside executable sweep shapes:\n{}",
            missing.join("\n")
        ))
    }
}

// ---- configuration --------------------------------------------------------

pub(super) fn toml_file(root: &Path, rel: &str) -> Result<toml::Table, String> {
    crate::read(&root.join(rel))?
        .parse::<toml::Table>()
        .map_err(|e| format!("{rel}: {e}"))
}

pub(super) fn strings(value: Option<&toml::Value>) -> Vec<String> {
    value
        .and_then(toml::Value::as_array)
        .map(|a| {
            a.iter()
                .filter_map(|v| v.as_str().map(str::to_owned))
                .collect()
        })
        .unwrap_or_default()
}

/// One sweep's evaluation set for one member: the feature closure under
/// the member's manifest, the target environment and the sweep's cfgs.
fn sweep_features(
    sweep: &toml::Table,
    manifest_features: &toml::Table,
) -> Result<BTreeSet<String>, String> {
    let mut features: BTreeSet<String> = strings(sweep.get("features")).into_iter().collect();
    if !sweep
        .get("no_default_features")
        .and_then(toml::Value::as_bool)
        .unwrap_or(false)
    {
        features.insert("default".to_owned());
    }
    loop {
        let expanded: BTreeSet<String> = features
            .iter()
            .flat_map(|f| strings(manifest_features.get(f)))
            .filter(|v| !v.contains('/') && !v.starts_with("dep:"))
            .chain(features.iter().cloned())
            .collect();
        if expanded == features {
            break;
        }
        features = expanded;
    }
    // Custom cfgs share the evaluator's name set with features, so a
    // feature of the same name (declared, or implicit from an optional
    // dependency and reached by expansion) would credit them without the
    // cfg. Checked after expansion, before the cfgs join.
    let clash: Vec<&String> = features
        .iter()
        .chain(manifest_features.keys())
        .filter(|f| CUSTOM_CFGS.contains(&f.as_str()))
        .collect();
    if !clash.is_empty() {
        return Err(format!("feature named like a custom cfg: {clash:?}"));
    }
    features.extend(sweep_cfgs(&strings(sweep.get("rustflags")))?);
    Ok(features)
}

/// The target a sweep's `target` key compiles for on `platform`, or `None`
/// when it pins another architecture and so earns no coverage there. Only
/// the shapes modelled are accepted: absent (the host's own GNU target),
/// or `ARCH-unknown-linux-gnu|musl` where ARCH is `{host_arch}` (brokkr's
/// template, resolved to the host) or a literal gate-host architecture.
/// Anything else fails closed, checked before the architecture skip so an
/// unmodelled target cannot hide behind it.
pub fn sweep_target(target: Option<&str>, platform: Platform) -> Result<Option<Target>, String> {
    let Some(triple) = target else {
        return Ok(Some(Target {
            platform,
            env: "gnu",
        }));
    };
    let refused = || format!("unsupported sweep target {triple:?}");
    let (arch, env) = triple.split_once("-unknown-linux-").ok_or_else(refused)?;
    let env = match env {
        "gnu" => "gnu",
        "musl" => "musl",
        _ => return Err(refused()),
    };
    if arch == "{host_arch}" {
        return Ok(Some(Target { platform, env }));
    }
    if !PLATFORMS.iter().any(|p| p.arch == arch) {
        return Err(refused());
    }
    Ok((arch == platform.arch).then_some(Target { platform, env }))
}

/// The audit holds on every gate host. Each platform is judged alone, so a
/// file or module compiled only on another platform is not covered on this
/// one; the same-name alternative rule applies to declarations, and a
/// file-backed platform alternative (`#[path]` files chosen by
/// architecture) is refused, since one of its files is unreachable on
/// each host.
fn audit(corpus: &Corpus) -> Result<(), String> {
    for platform in PLATFORMS {
        audit_on(corpus, platform).map_err(|e| format!("on {}: {e}", platform.arch))?;
    }
    Ok(())
}

fn audit_on(corpus: &Corpus, platform: Platform) -> Result<(), String> {
    let root = corpus.root.as_path();
    let checks = toml_file(root, "brokkr.d/checks.toml")?;
    let sweeps: Vec<&toml::Table> = checks
        .get("check")
        .and_then(toml::Value::as_array)
        .map(|a| a.iter().filter_map(toml::Value::as_table).collect())
        .unwrap_or_default();
    let workspace = toml_file(root, "Cargo.toml")?;
    let members = strings(workspace.get("workspace").and_then(|w| w.get("members")));
    let mut shapes = Shapes {
        corpus,
        cache: HashMap::new(),
    };
    let mut found = BTreeSet::new();
    let mut covered = BTreeSet::new();
    let mut enabled = BTreeSet::new();
    for member in &members {
        let manifest = toml_file(root, &format!("{member}/Cargo.toml"))?;
        let package = manifest
            .get("package")
            .and_then(toml::Value::as_table)
            .ok_or(format!("{member}: no package"))?;
        if package.get("autotests").and_then(toml::Value::as_bool) != Some(false) {
            return Err(format!(
                "{member}: audit expects explicit test targets (autotests = false)"
            ));
        }
        let name = package
            .get("name")
            .and_then(toml::Value::as_str)
            .unwrap_or("");
        let prefix = format!("{member}/tests/");
        found.extend(corpus.under(&prefix).map(|(p, _)| root.join(p)));
        let empty = toml::Table::new();
        let manifest_features = manifest
            .get("features")
            .and_then(toml::Value::as_table)
            .unwrap_or(&empty);
        let targets: Vec<&toml::Table> = manifest
            .get("test")
            .and_then(toml::Value::as_array)
            .map(|a| a.iter().filter_map(toml::Value::as_table).collect())
            .unwrap_or_default();
        for sweep in sweeps
            .iter()
            .filter(|s| strings(s.get("packages")).iter().any(|p| p == name))
        {
            let Some(compiled) =
                sweep_target(sweep.get("target").and_then(toml::Value::as_str), platform)?
            else {
                continue;
            };
            let features =
                sweep_features(sweep, manifest_features).map_err(|e| format!("{member}: {e}"))?;
            for target in &targets {
                if !strings(target.get("required-features"))
                    .iter()
                    .all(|f| features.contains(f))
                {
                    continue;
                }
                let target_name = target
                    .get("name")
                    .and_then(toml::Value::as_str)
                    .unwrap_or("");
                let path = target
                    .get("path")
                    .and_then(toml::Value::as_str)
                    .map_or_else(|| format!("tests/{target_name}.rs"), str::to_owned);
                let graph = shapes.reachable(
                    &[normalize(&root.join(member).join(path))],
                    Some((&features, compiled)),
                )?;
                for file in &graph {
                    let mut seen = (BTreeSet::new(), BTreeSet::new());
                    presence(
                        &shapes.get(file)?.decls,
                        &features,
                        compiled,
                        true,
                        &mut seen,
                    )?;
                    enabled.extend(seen.1.into_iter().map(|(l, n)| (file.clone(), l, n)));
                }
                covered.extend(graph);
            }
        }
    }
    let missing: Vec<String> = found
        .difference(&covered)
        .map(|p| p.display().to_string())
        .collect();
    if !missing.is_empty() {
        return Err(format!(
            "Rust test files outside executable sweep module graphs:\n{}",
            missing.join("\n")
        ));
    }
    let declared = declarations(&mut shapes, &found, platform)?;
    require_module_coverage(&declared, &enabled)
}

/// Every declaration in `files`, whatever its gates say; the target only
/// satisfies the evaluator, which still refuses unknown cfg forms.
fn declarations(
    shapes: &mut Shapes<'_>,
    files: &BTreeSet<PathBuf>,
    platform: Platform,
) -> Result<BTreeSet<Identity>, String> {
    let target = Target {
        platform,
        env: "gnu",
    };
    let mut declared = BTreeSet::new();
    for file in files {
        let mut seen = (BTreeSet::new(), BTreeSet::new());
        presence(
            &shapes.get(file)?.decls,
            &BTreeSet::new(),
            target,
            true,
            &mut seen,
        )?;
        declared.extend(seen.0.into_iter().map(|(l, n)| (file.clone(), l, n)));
    }
    Ok(declared)
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeSet;
    use std::path::PathBuf;

    use super::{
        Identity, PLATFORMS, Seen, Shapes, Target, cfg_value, presence, require_module_coverage,
        shape, sweep_cfgs, sweep_target,
    };
    use crate::Corpus;
    use crate::lex::Source;

    const GNU: Target = Target {
        platform: PLATFORMS[0],
        env: "gnu",
    };

    fn set(names: &[&str]) -> BTreeSet<String> {
        names.iter().map(|n| (*n).to_owned()).collect()
    }

    fn cfg_on(text: &str, features: &[&str], target: Target) -> Result<bool, String> {
        let meta = syn::parse_str(text).map_err(|e| e.to_string())?;
        cfg_value(&meta, &set(features), target)
    }

    fn cfg(text: &str, features: &[&str]) -> Result<bool, String> {
        cfg_on(text, features, GNU)
    }

    fn present_on(src: &str, features: &[&str], target: Target) -> Seen {
        let shape = shape(&Source::new(src.to_owned())).expect("shape");
        let mut out = (BTreeSet::new(), BTreeSet::new());
        presence(&shape.decls, &set(features), target, true, &mut out).expect("presence");
        out
    }

    fn present(src: &str, features: &[&str]) -> Seen {
        present_on(src, features, GNU)
    }

    #[test]
    fn targets_follow_the_platform_and_fail_closed() {
        let [x86, arm] = PLATFORMS;
        let on = |t: Option<&str>, p| sweep_target(t, p);
        assert_eq!(
            on(None, arm),
            Ok(Some(Target {
                platform: arm,
                env: "gnu"
            }))
        );
        assert_eq!(
            on(Some("{host_arch}-unknown-linux-musl"), arm),
            Ok(Some(Target {
                platform: arm,
                env: "musl"
            }))
        );
        // A pinned architecture earns coverage only on its own platform.
        let pinned = Some("x86_64-unknown-linux-musl");
        assert_eq!(on(pinned, arm), Ok(None));
        assert_eq!(on(pinned, x86).map(|t| t.map(|t| t.env)), Ok(Some("musl")));
        for refused in [
            "riscv64gc-unknown-linux-gnu",
            "x86_64-pc-windows-msvc",
            "x86_64-unknown-linux-gnux32",
            "{target_arch}-unknown-linux-gnu",
            "musl",
        ] {
            pbfhogg_test_scratch::refused(
                on(Some(refused), arm),
                &format!("unsupported sweep target {refused:?}"),
            );
        }
    }

    #[test]
    fn arch_gates_read_the_platform() {
        let [x86, arm] = PLATFORMS;
        let musl_arm = Target {
            platform: arm,
            env: "musl",
        };
        assert_eq!(cfg_on("target_arch = \"aarch64\"", &[], musl_arm), Ok(true));
        assert_eq!(cfg_on("target_arch = \"x86_64\"", &[], musl_arm), Ok(false));
        assert_eq!(cfg_on("target_env = \"musl\"", &[], musl_arm), Ok(true));
        // A feature named like an environment is not the environment.
        assert_eq!(cfg("target_env = \"musl\"", &["musl"]), Ok(false));
        assert_eq!(cfg("feature = \"gnu\"", &[]), Ok(false));
        // An x86_64-only module is missing on aarch64 unless a twin of the
        // same name is enabled there.
        let lone = "#[cfg(target_arch = \"x86_64\")]\nmod only {}";
        let (declared, enabled) = present_on(
            lone,
            &[],
            Target {
                platform: x86,
                env: "gnu",
            },
        );
        assert!(require_module_coverage(&qualify(&declared), &qualify(&enabled)).is_ok());
        let (_, enabled) = present_on(lone, &[], musl_arm);
        pbfhogg_test_scratch::refused(
            require_module_coverage(&qualify(&declared), &qualify(&enabled)),
            "outside executable sweep shapes:\n/g.rs:2: mod only",
        );
        let twins = "#[cfg(target_arch = \"x86_64\")]\nmod arch {}\n\
                     #[cfg(not(target_arch = \"x86_64\"))]\nmod arch {}";
        let (declared, enabled) = present_on(twins, &[], musl_arm);
        assert!(require_module_coverage(&qualify(&declared), &qualify(&enabled)).is_ok());
    }

    fn qualify(entries: &BTreeSet<(usize, String)>) -> BTreeSet<Identity> {
        entries
            .iter()
            .map(|(l, n)| (PathBuf::from("/g.rs"), *l, n.clone()))
            .collect()
    }

    #[test]
    fn cfg_evaluation_is_closed() {
        assert_eq!(
            cfg(
                "all(feature = \"commands\", not(pbfhogg_test_hooks))",
                &["commands"]
            ),
            Ok(true)
        );
        assert_eq!(cfg("pbfhogg_test_hooks", &["commands"]), Ok(false));
        assert_eq!(
            cfg("all(test, pbfhogg_test_hooks)", &["pbfhogg_test_hooks"]),
            Ok(true)
        );
        assert_eq!(cfg("feature = \"new-feature\"", &["commands"]), Ok(false));
        assert_eq!(
            cfg("any(feature = \"a\", feature = \"b\")", &["b"]),
            Ok(true)
        );
        pbfhogg_test_scratch::refused(cfg("unknown", &[]), "unsupported cfg: unknown");
        pbfhogg_test_scratch::refused(cfg("any(test, unknown)", &[]), "unsupported cfg: unknown");
        let flags = |f: &[&str]| sweep_cfgs(&f.iter().map(|s| (*s).to_owned()).collect::<Vec<_>>());
        assert_eq!(
            flags(&["--cfg", "pbfhogg_test_hooks"]),
            Ok(set(&["pbfhogg_test_hooks"]))
        );
        assert_eq!(
            flags(&["--cfg=pbfhogg_test_hooks"]),
            Ok(set(&["pbfhogg_test_hooks"]))
        );
        assert_eq!(flags(&["--cfg", "other"]), Ok(set(&[])));
        pbfhogg_test_scratch::refused(flags(&["--cfg"]), "trailing --cfg in sweep rustflags");
    }

    #[test]
    fn a_hook_module_is_covered_only_by_a_hook_sweep() {
        let src = "#[cfg(pbfhogg_test_hooks)]\nmod hooked {}\nmod always {}";
        let (declared, plain) = present(src, &[]);
        let (_, hooked) = present(src, &["pbfhogg_test_hooks"]);
        assert!(require_module_coverage(&qualify(&declared), &qualify(&hooked)).is_ok());
        let error =
            require_module_coverage(&qualify(&declared), &qualify(&plain)).expect_err("refused");
        assert!(error.contains("mod hooked"), "{error}");
    }

    #[test]
    fn inline_modules_inherit_enclosing_gates() {
        let src = "#[cfg(feature = \"outer\")]\nmod outer {\n#[cfg(feature = \"inner\")]\nmod inner {}\nmod inherited {}\n}\nmod always {}";
        let (declared, none) = present(src, &[]);
        assert_eq!(declared.len(), 4);
        assert_eq!(
            none.iter().map(|(_, n)| n.as_str()).collect::<Vec<_>>(),
            ["always"]
        );
        let (_, outer) = present(src, &["outer"]);
        assert_eq!(outer.len(), 3);
        let (_, both) = present(src, &["outer", "inner"]);
        assert_eq!(both, declared);
        let error =
            require_module_coverage(&qualify(&declared), &qualify(&outer)).expect_err("refused");
        assert!(error.contains("mod inner"), "{error}");
        assert_eq!(
            present("// mod fake {}\nconst S: &str = \"mod fake {}\";", &[])
                .0
                .len(),
            0
        );
    }

    #[test]
    fn unsupported_module_shapes_fail_closed() {
        let cfg_attr = "cfg_attr modules need explicit audit support";
        let hidden = "1 `mod` keywords but 0 module items";
        let unknown = "unsupported cfg: unknown";
        for (src, needle) in [
            (
                "mod inline { mod child; }",
                "external module inside inline body needs explicit audit support",
            ),
            ("#[cfg_attr(test, path = \"x.rs\")]\nmod x;", cfg_attr),
            (
                "#[cfg_attr(test, allow(dead_code), cfg(any()))]\nmod x;",
                cfg_attr,
            ),
            (
                "#![cfg_attr(test, cfg_attr(test, path = \"x.rs\"))]",
                cfg_attr,
            ),
            (
                "#[cfg_attr(all(), r#path = \"../hidden.inc\")]\nmod x;",
                cfg_attr,
            ),
            ("#[r#cfg(unknown)]\nmod x;", unknown),
            (
                "macro_rules! m { () => { #[cfg(any())] mod forgotten {} }; }\nm!();",
                hidden,
            ),
            ("fn f() { mod hidden {} }", hidden),
            ("#[cfg(unknown)]\nmod x;", unknown),
        ] {
            let result = shape(&Source::new(src.to_owned())).and_then(|s| {
                let mut out = (BTreeSet::new(), BTreeSet::new());
                presence(&s.decls, &BTreeSet::new(), GNU, true, &mut out)
            });
            pbfhogg_test_scratch::refused(result, needle);
        }
        // Lint-only `cfg_attr`, inner or outer, neither moves nor gates.
        let lints = "#![cfg_attr(not(test), deny(clippy::print_stdout))]\n\
                     #[cfg_attr(test, allow(dead_code))]\nmod x;";
        assert!(shape(&Source::new(lints.to_owned())).is_ok());
    }

    fn graph_on(
        files: &[(&str, &str)],
        features: &[&str],
        target: Target,
    ) -> Result<BTreeSet<String>, String> {
        let corpus = Corpus::from_sources(files.iter().copied());
        let mut shapes = Shapes {
            corpus: &corpus,
            cache: Default::default(),
        };
        let root = corpus.root.join("t/all.rs");
        shapes
            .reachable(&[root], Some((&set(features), target)))
            .map(|g| g.iter().map(|p| crate::relative(&corpus.root, p)).collect())
    }

    fn graph(files: &[(&str, &str)], features: &[&str]) -> Result<BTreeSet<String>, String> {
        graph_on(files, features, GNU)
    }

    #[test]
    fn a_file_backed_platform_alternative_is_unreachable_on_each_host() {
        let files = [
            (
                "t/all.rs",
                "#[cfg(target_arch = \"x86_64\")]\n#[path = \"x86.rs\"]\nmod arch;\n\
                 #[cfg(target_arch = \"aarch64\")]\n#[path = \"arm.rs\"]\nmod arch;",
            ),
            ("t/x86.rs", ""),
            ("t/arm.rs", ""),
        ];
        for (platform, file) in PLATFORMS.into_iter().zip(["t/x86.rs", "t/arm.rs"]) {
            let target = Target {
                platform,
                env: "gnu",
            };
            assert_eq!(graph_on(&files, &[], target), Ok(set(&["t/all.rs", file])));
        }
    }

    #[test]
    fn the_graph_follows_rust_module_paths_and_gates() {
        assert_eq!(
            graph(&[("t/all.rs", "mod child;"), ("t/child.rs", "")], &[]),
            Ok(set(&["t/all.rs", "t/child.rs"]))
        );
        let files = [
            ("t/all.rs", "mod child;"),
            (
                "t/child.rs",
                "#[path = \"shared.rs\"]\nmod shared;\nmod nested;",
            ),
            ("t/shared.rs", ""),
            ("t/child/nested.rs", ""),
        ];
        assert_eq!(
            graph(&files, &[]),
            Ok(set(&[
                "t/all.rs",
                "t/child.rs",
                "t/shared.rs",
                "t/child/nested.rs"
            ]))
        );
        let gated = [
            ("t/all.rs", "mod child;"),
            ("t/child.rs", "#![cfg(feature = \"never-enabled\")]"),
        ];
        assert_eq!(graph(&gated, &[]), Ok(set(&["t/all.rs"])));
        assert_eq!(
            graph(&gated, &["never-enabled"]),
            Ok(set(&["t/all.rs", "t/child.rs"]))
        );
        let helper = [
            (
                "t/all.rs",
                "#[cfg(feature = \"hooks\")]\n#[path = \"helper.rs\"]\nmod helper;",
            ),
            ("t/helper.rs", ""),
        ];
        assert_eq!(graph(&helper, &[]), Ok(set(&["t/all.rs"])));
        assert_eq!(
            graph(&helper, &["hooks"]),
            Ok(set(&["t/all.rs", "t/helper.rs"]))
        );
        pbfhogg_test_scratch::refused(
            graph(&[("t/all.rs", "mod child;")], &[]),
            "module child: expected exactly one of",
        );
        // A `#[path]`-loaded file owns its directory: its children are its
        // siblings, and a decoy under its stem is not what rustc loads.
        let owned = [
            ("t/all.rs", "#[path = \"../h/shared.rs\"]\nmod shared;"),
            ("h/shared.rs", "mod child;"),
            ("h/child.rs", ""),
            ("h/shared/child.rs", ""),
        ];
        assert_eq!(
            graph(&owned, &[]),
            Ok(set(&["t/all.rs", "h/shared.rs", "h/child.rs"]))
        );
    }
}
