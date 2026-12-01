//! Host-section selection, by brokkr's rules.
//!
//! brokkr's own host-selection and data-path conformance fixtures are
//! vendored under `crates/devkit/fixtures/brokkr-host/` and run by the unit
//! tests (`host_tests.rs`), so
//! the two resolvers cannot drift silently. What this module checks is the
//! inventory's shape and spelling: the `[host]` namespace, which top-level
//! tables are hosts, duplicate spellings and empty host tables. It does not
//! type-check host fields the way brokkr's `HostConfig` deserializer does; a
//! wrongly typed field this crate reads (`data`, `scratch`, `datasets`) is
//! refused where it is read.
//!
//! One deliberate divergence: brokkr reads a top-level `program` table as a
//! legacy host when it deserializes as a host config, and otherwise as its
//! named-program registry. Deciding that exactly needs brokkr's whole typed
//! host schema, so here `program` is always reserved, and a host named
//! `program` is selected only as `[host.program]`. Asking for host `program`
//! when only a top-level `program` table exists refuses rather than
//! defaulting, so the divergence is never silent.

use crate::Error;

/// Top-level keys brokkr owns: its `SECTIONS`, its project-owned sections
/// (`project_config::PROJECT_SECTIONS`), and `program`. A table under one of
/// these names is never a legacy `[<hostname>]` table; such a host is spelled
/// `[host.<name>]`.
const RESERVED: &[&str] = &[
    "project",
    "include",
    "host",
    "dependency_rule",
    "check",
    "test",
    "quarantine",
    "capture_env",
    "gremlins",
    "header",
    "textlint",
    "textlint_preset",
    "script_check",
    "manifest",
    "rustdoc",
    "deps",
    "clippy",
    "lints",
    "bin",
    "member_check",
    "fixture_lint",
    "disable_toolchain",
    "cargo_env",
    "bench",
    "bench_params",
    "data",
    "litehtml",
    "sluggrs",
    "ratatoskr",
    "piners",
    "dellingr",
    "mogwai",
    "program",
];

/// Top-level keys brokkr claims only when their value is not a table
/// (brokkr's `VALUE_KEYS`); a table under one of these names is a host.
const VALUE_KEYS: &[&str] = &[
    "strip_rustflags",
    "lint_sweep",
    "install",
    "bench_lib",
    "bench_scripts",
    "bench_scripts_exempt",
    "bench_tests",
];

/// Whether top-level `key`, holding `value`, is a legacy host section (or,
/// not being a table, a misplaced one that refuses).
fn is_host_key(key: &str, value: &toml::Value) -> bool {
    !RESERVED.contains(&key) && (value.is_table() || !VALUE_KEYS.contains(&key))
}

/// How a hostname selected a host table, in brokkr's terms.
#[derive(Debug, Clone, PartialEq)]
pub enum HostSelection<'a> {
    /// The selected table and its key path: `["host", name]` or `[name]`.
    /// A dotted hostname is one segment.
    Matched {
        segments: Vec<String>,
        table: &'a toml::Table,
    },
    /// The config declares no host tables.
    NoSections,
    /// The config declares host tables, sorted here, and none is this host.
    Unmatched { configured: Vec<String> },
}

struct HostSection<'a> {
    name: &'a str,
    segments: Vec<String>,
    table: &'a toml::Table,
}

/// Every host table of a composed config, refusing what brokkr refuses about
/// the inventory's shape: a non-table or empty `[host]`, a non-table host
/// entry, an unclaimed top-level scalar, an empty host table, and any host
/// (requested or not) spelled both ways.
fn inventory(table: &toml::Table) -> Result<Vec<HostSection<'_>>, Error> {
    let mut out: Vec<HostSection<'_>> = Vec::new();
    if let Some(value) = table.get("host") {
        let hosts = value
            .as_table()
            .ok_or_else(|| Error::message("[host] must be a table keyed by hostname"))?;
        if hosts.is_empty() {
            return Err(Error::message(
                "[host] is empty; add a hostname table or remove it",
            ));
        }
        for (name, value) in hosts {
            let host = value
                .as_table()
                .ok_or_else(|| Error::message(format!("[host.{name}] must be a host table")))?;
            if host.is_empty() {
                return Err(Error::message(format!(
                    "[host.{name}] is an empty host section"
                )));
            }
            out.push(HostSection {
                name,
                segments: vec!["host".to_owned(), name.clone()],
                table: host,
            });
        }
    }
    for (name, value) in table {
        if !is_host_key(name, value) {
            continue;
        }
        let host = value.as_table().ok_or_else(|| {
            Error::message(format!(
                "unknown top-level key '{name}'; expected a hostname table"
            ))
        })?;
        if out.iter().any(|h| h.name == name) {
            return Err(Error::message(format!(
                "host '{name}' is configured both as [{name}] and [host.{name}]; keep one spelling"
            )));
        }
        if host.is_empty() {
            return Err(Error::message(format!("[{name}] is an empty host section")));
        }
        out.push(HostSection {
            name,
            segments: vec![name.clone()],
            table: host,
        });
    }
    Ok(out)
}

/// Every host name the composed config declares, sorted.
pub(crate) fn names(table: &toml::Table) -> Result<Vec<String>, Error> {
    let mut out: Vec<String> = inventory(table)?
        .iter()
        .map(|h| h.name.to_owned())
        .collect();
    out.sort_unstable();
    Ok(out)
}

/// Select `host` from a composed config.
pub(crate) fn select<'a>(table: &'a toml::Table, host: &str) -> Result<HostSelection<'a>, Error> {
    let hosts = inventory(table)?;
    if let Some(h) = hosts.iter().find(|h| h.name == host) {
        return Ok(HostSelection::Matched {
            segments: h.segments.clone(),
            table: h.table,
        });
    }
    if host == "program" && table.contains_key("program") {
        return Err(Error::message(
            "this tool reserves the top-level [program] table; select a host named \
             'program' as [host.program]",
        ));
    }
    if hosts.is_empty() {
        return Ok(HostSelection::NoSections);
    }
    let mut configured: Vec<String> = hosts.iter().map(|h| h.name.to_owned()).collect();
    configured.sort_unstable();
    Ok(HostSelection::Unmatched { configured })
}

/// The selected host's table and key path, or an "unknown host" refusal for
/// readers that need the host's own tables (datasets, the registry).
pub(crate) fn require<'a>(
    table: &'a toml::Table,
    host: &str,
) -> Result<(Vec<String>, &'a toml::Table), Error> {
    match select(table, host)? {
        HostSelection::Matched { segments, table } => Ok((segments, table)),
        HostSelection::NoSections => Err(Error::message(format!(
            "unknown host '{host}': the config declares no host sections"
        ))),
        HostSelection::Unmatched { configured } => Err(Error::message(format!(
            "unknown host '{host}'; configured: {}",
            configured.join(", ")
        ))),
    }
}
