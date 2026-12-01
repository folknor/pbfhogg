//! Host-section selection, by brokkr's rules.
//!
//! brokkr's own host-selection and data-path conformance fixtures are
//! vendored under `crates/devkit/fixtures/brokkr-host/` and run by the unit
//! tests (`host_tests.rs`), so the two resolvers cannot drift silently, and
//! which top-level keys are hosts is read from brokkr's `top-level-keys.toml`
//! in the same folder (`keys.rs`). What this module checks is the
//! inventory's shape and spelling: the `[host]` namespace, which top-level
//! tables are hosts, duplicate spellings and empty host tables. It does not
//! type-check host fields the way brokkr's `HostConfig` deserializer does; a
//! wrongly typed field this crate reads (`data`, `scratch`, `datasets`) is
//! refused where it is read.
//!
//! One deliberate divergence: brokkr reads a top-level `host_shaped` key
//! (today `program`) as a legacy host when it deserializes as a host config,
//! and otherwise as its named-program registry. Deciding that exactly needs
//! brokkr's whole typed host schema, so here such a key is always reserved,
//! and a host of that name is selected only as `[host.program]`. Asking for
//! host `program` when no `[host.program]` but a top-level `program` table
//! exists refuses
//! rather than defaulting, so the divergence is never silent.

use crate::Error;
use crate::keys::{self, Claim};

/// Whether top-level `key`, holding `value`, is a legacy host section (or,
/// not being a table, a misplaced one that refuses), by brokkr's claims as
/// its vendored `top-level-keys.toml` states them (`keys.rs`). An array of
/// tables is not a table.
fn is_host_key(key: &str, value: &toml::Value) -> bool {
    match keys::claim(key) {
        None => true,
        Some(Claim::Always | Claim::HostShaped) => false,
        Some(Claim::Value | Claim::UserOnly) => value.is_table(),
    }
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
    if keys::claim(host) == Some(Claim::HostShaped) && table.contains_key(host) {
        return Err(Error::message(format!(
            "this tool reserves the top-level [{host}] table; select a host named \
             '{host}' as [host.{host}]"
        )));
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
