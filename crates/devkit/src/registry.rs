//! The host dataset registry: a typed read view of one dataset, and the one
//! writer that edits it.
//!
//! The writer is a port of brokkr's `DatasetToml`. Every edit is one
//! transaction under a locked [`crate::Registry`] (see `lock.rs` for what
//! the lock guarantees): parse the file that owns the dataset's table into
//! a `toml_edit` document, apply the whole batch in memory, and commit once
//! with an atomic replace (sibling temp file, fsync, rename, directory
//! fsync). A failure before the rename leaves the file byte-identical; a
//! failed directory fsync after it is reported as an unconfirmed
//! publication, not a failure. Comments and formatting of everything the
//! edit does not touch survive (`toml_edit` is lossless). Keys and values
//! are written by `toml_edit`, so a quote, backslash or dot in a name stays
//! one key.
//!
//! The writer only emits keys brokkr's host schema accepts (`origin`,
//! `download_date`, `file`, `xxhash`, `seq`, `snapshot.KEY.*`), because brokkr
//! still reads these files and refuses unknown keys.

use std::collections::BTreeMap;
use std::io::Write;
use std::path::{Path, PathBuf};

use crate::datasets::{normalize_digest, refuse_retired_pin};
use crate::{Config, Error};

/// One registered file: `file` relative to the host data directory (or
/// absolute), with its optional pin and replication sequence.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FileEntry {
    pub file: String,
    pub xxhash: Option<String>,
    pub seq: Option<u64>,
}

/// The primary data or one named snapshot of a dataset.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Generation {
    pub download_date: Option<String>,
    pub pbf: BTreeMap<String, FileEntry>,
    pub osc: BTreeMap<u64, FileEntry>,
}

/// What the registry says about one dataset of one host.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct DatasetView {
    pub origin: Option<String>,
    pub primary: Generation,
    pub snapshots: BTreeMap<String, Generation>,
}

/// What a registration names, which decides what changing a directory
/// entry does to it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Kind {
    /// A string `file` anywhere under a dataset: one file, broken by a
    /// change to any entry its resolution looks up.
    File,
    /// A string `path` directly on a dataset (brokkr's plain input, pinned
    /// by `xxh128`/`tree_digest` or not): a file or a directory tree, so
    /// also broken by a change to any entry inside the tree it resolves to.
    Input,
}

/// One registration of the composed config, resolved to the path brokkr
/// reads.
#[derive(Debug, Clone)]
pub(crate) struct Registration {
    /// Who registers it, for refusals: `'KEY' of host 'HOST'` or the
    /// reserved section's wording.
    pub(crate) owner: String,
    pub(crate) path: PathBuf,
    pub(crate) kind: Kind,
    /// An inferred candidate (a reserved top-level table brokkr may read as
    /// a legacy host): a resolution error counts as no match rather than
    /// failing an unrelated operation.
    pub(crate) best_effort: bool,
}

impl Config {
    /// Every registration of every host of the composed config, and the
    /// candidates of the reserved top-level tables, resolved as brokkr
    /// resolves them: a `file` against its host's `data` directory, a
    /// dataset-level `path` against the project root (the root `data`
    /// resolves against, whichever composed file defines the dataset).
    ///
    /// `file` is kind-agnostic: any table, or table in an array, anywhere
    /// under a dataset that carries a string `file` is a registration (PBF,
    /// OSC, polygon, PMTiles, or a kind this crate does not read), so `file`
    /// is a reserved field in dataset tables. `path` counts only directly on
    /// the dataset, where brokkr reads it.
    ///
    /// A malformed host (`datasets` not a table, a non-string `data`) is an
    /// error. A reserved top-level table (`host_shaped` keys, today
    /// `program`) is read as brokkr would read it if it were a legacy host,
    /// which this crate does not decide (see `hosts.rs`), so it is never in
    /// the host inventory, yet it could still register a file. Its
    /// candidates are taken without judging whether it is a host, best
    /// effort: a non-string `data` cannot be a brokkr host, so only absolute
    /// files and the root-relative `path` are kept then.
    pub(crate) fn registrations(&self) -> Result<Vec<Registration>, Error> {
        let mut out = Vec::new();
        for host in crate::hosts::names(&self.table)? {
            let dir = self.data_dir(&host)?;
            let table = self.selected_host(&host)?;
            let Some(datasets) = table.get("datasets") else {
                continue;
            };
            let datasets = datasets.as_table().ok_or_else(|| {
                Error::message(format!("host '{host}': datasets must be a table"))
            })?;
            let owner = |key: &str| format!("'{key}' of host '{host}'");
            for (key, file) in files_under(datasets) {
                out.push(Registration {
                    owner: owner(&key),
                    path: dir.join(file),
                    kind: Kind::File,
                    best_effort: false,
                });
            }
            for (key, path) in inputs_under(datasets) {
                out.push(Registration {
                    owner: owner(&key),
                    path: self.root.join(path),
                    kind: Kind::Input,
                    best_effort: false,
                });
            }
        }
        for (name, value) in &self.table {
            if crate::keys::claim(name) != Some(crate::keys::Claim::HostShaped) {
                continue;
            }
            let Some(section) = value.as_table() else {
                continue;
            };
            let Some(datasets) = section.get("datasets").and_then(toml::Value::as_table) else {
                continue;
            };
            let dir = match section.get("data") {
                None => Some(self.root.join("data")),
                Some(toml::Value::String(data)) => Some(self.root.join(data)),
                Some(_) => None,
            };
            let owner = |key: &str| {
                format!(
                    "'{key}' of the reserved top-level [{name}] table, which brokkr may read \
                     as a legacy host,"
                )
            };
            for (key, file) in files_under(datasets) {
                let path = match &dir {
                    Some(dir) => dir.join(&file),
                    None if Path::new(&file).is_absolute() => PathBuf::from(&file),
                    None => continue,
                };
                out.push(Registration {
                    owner: owner(&key),
                    path,
                    kind: Kind::File,
                    best_effort: true,
                });
            }
            for (key, path) in inputs_under(datasets) {
                out.push(Registration {
                    owner: owner(&key),
                    path: self.root.join(path),
                    kind: Kind::Input,
                    best_effort: true,
                });
            }
        }
        Ok(out)
    }

    /// The dataset `key` of `host`, or `None` when the host has no such
    /// dataset. An unknown host is an error.
    pub fn dataset(&self, host: &str, key: &str) -> Result<Option<DatasetView>, Error> {
        let host_table = self.selected_host(host)?;
        let Some(datasets) = host_table.get("datasets") else {
            return Ok(None);
        };
        let datasets = datasets
            .as_table()
            .ok_or_else(|| Error::message("'datasets' must be a table"))?;
        let Some(ds) = datasets.get(key) else {
            return Ok(None);
        };
        let ds = ds
            .as_table()
            .ok_or_else(|| Error::message(format!("dataset '{key}' must be a table")))?;
        let mut snapshots = BTreeMap::new();
        if let Some(snaps) = ds.get("snapshot") {
            let snaps = snaps
                .as_table()
                .ok_or_else(|| Error::message("'snapshot' must be a table"))?;
            for (name, snap) in snaps {
                let snap = snap
                    .as_table()
                    .ok_or_else(|| Error::message(format!("snapshot '{name}' must be a table")))?;
                snapshots.insert(name.clone(), generation(snap)?);
            }
        }
        Ok(Some(DatasetView {
            origin: string(ds, "origin")?,
            primary: generation(ds)?,
            snapshots,
        }))
    }

    /// The index in `sources` of the file that owns `HOST.datasets.KEY`, and
    /// the dataset table's key path. The host is the composed selection (it
    /// must have a table of its own), so its spelling and segments are the
    /// ones brokkr selects. A dataset declared in exactly one file is edited
    /// there; one declared in several is refused, because a rotation moves
    /// whole `pbf`/`osc` trees. That is a rule about source declarations:
    /// a declaration a later file shadowed still counts. A dataset not yet
    /// declared goes into the one file declaring the host's datasets table,
    /// else the project's own file. Whether the edit then takes effect in the
    /// composed config is checked separately (`visible`).
    fn dataset_owner(&self, host: &str, key: &str) -> Result<(usize, Vec<String>), Error> {
        let (segments, _) = crate::hosts::require(&self.table, host)?;
        let mut path: Vec<String> = segments;
        path.push("datasets".to_owned());
        path.push(key.to_owned());
        let holders = |path: &[String]| -> Vec<usize> {
            (0..self.sources.len())
                .filter(|&i| lookup(&self.sources[i].table, path).is_some())
                .collect()
        };
        match holders(&path).as_slice() {
            [one] => return Ok((*one, path)),
            [] => {}
            many => {
                return Err(Error::message(format!(
                    "dataset '{key}' of host '{host}' is split across {}; keep it in one file",
                    many.iter()
                        .map(|&i| self.sources[i].path.display().to_string())
                        .collect::<Vec<_>>()
                        .join(", ")
                )));
            }
        }
        let owner = match holders(&path[..path.len() - 1]).as_slice() {
            [one] => *one,
            _ => self
                .sources
                .len()
                .checked_sub(1)
                .ok_or_else(|| Error::message("config has no project file"))?,
        };
        Ok((owner, path))
    }

    /// The composed config with source `index` replaced by `table`.
    fn compose_with(&self, index: usize, table: toml::Table) -> toml::Table {
        let mut replacement = Some(table);
        crate::compose::compose(self.sources.iter().enumerate().map(|(i, s)| {
            if i == index
                && let Some(table) = replacement.take()
            {
                table
            } else {
                s.table.clone()
            }
        }))
    }
}

/// A key that cannot clash with any registry key, for the visibility probe.
const PROBE: &str = "\u{0}pbfhogg-devkit-visibility-probe";

impl crate::Registry {
    /// Open one registry transaction on the file owning `HOST.datasets.KEY`.
    /// The registry is revalidated against disk first, and the transaction
    /// is refused, before anything is published, when a key written at the
    /// dataset's path in the owning file would not be visible in the
    /// composed config (a later file shadows it).
    pub fn edit_dataset(&self, host: &str, key: &str) -> Result<DatasetEdit<'_>, Error> {
        self.authorize()?;
        let config: &Config = self;
        let (owner, base) = config.dataset_owner(host, key)?;
        let source = &config.sources[owner];
        let mut probe = source.table.clone();
        let mut table = &mut probe;
        for segment in &base {
            let entry = table
                .entry(segment.clone())
                .or_insert_with(|| toml::Value::Table(toml::Table::new()));
            table = entry.as_table_mut().ok_or_else(|| {
                Error::message(format!(
                    "{}: [{}] is not a table",
                    source.path.display(),
                    base.join(".")
                ))
            })?;
        }
        table.insert(PROBE.to_owned(), toml::Value::Boolean(true));
        let composed = config.compose_with(owner, probe);
        let mut probed = base.clone();
        probed.push(PROBE.to_owned());
        if lookup(&composed, &probed).is_none() {
            return Err(shadowed(&source.path, &base));
        }
        let doc: toml_edit::DocumentMut = source
            .text
            .parse()
            .map_err(|e| Error::message(format!("{}: {e}", source.path.display())))?;
        Ok(DatasetEdit {
            registry: self,
            owner,
            host: host.to_owned(),
            path: source.path.clone(),
            doc,
            base,
            changes: Vec::new(),
        })
    }
}

impl crate::Registry {
    /// Refuse now, before anything is published, what a registry edit of
    /// `HOST.datasets.KEY` would refuse whatever its entries: what
    /// [`crate::Registry::edit_dataset`] refuses (an unknown host, split
    /// ownership, an edit a later file would shadow) and a registry staging
    /// name whose creation would fill a protected path. The transaction
    /// itself is opened later, when its entries are known; the commit checks
    /// again. What depends on the entries (a table on the edited path the
    /// writer cannot edit in place, being inline or a dotted key) still
    /// refuses only at the edit, after publication, leaving the published
    /// file unregistered and recoverable.
    pub fn preflight_edit(&self, host: &str, key: &str) -> Result<(), Error> {
        let edit = self.edit_dataset(host, key)?;
        self.refuse_protected(&staging_path(&edit.path)?, "registry staging name")?;
        self.refuse_replacing_config(&edit.path)
    }
}

/// Every string `file` under `value`, at any depth: the registrations of a
/// dataset table, whatever their kind (see `Config::registrations`).
fn file_values(value: &toml::Value) -> Vec<String> {
    fn walk(value: &toml::Value, out: &mut Vec<String>) {
        match value {
            toml::Value::Table(table) => {
                if let Some(toml::Value::String(file)) = table.get("file") {
                    out.push(file.clone());
                }
                for child in table.values() {
                    walk(child, out);
                }
            }
            toml::Value::Array(items) => {
                for child in items {
                    walk(child, out);
                }
            }
            _ => {}
        }
    }
    let mut out = Vec::new();
    walk(value, &mut out);
    out
}

fn shadowed(path: &Path, base: &[String]) -> Error {
    Error::message(format!(
        "{}: [{}] would not take effect: a file merged after it overrides it; \
         edit the overriding file",
        path.display(),
        base.join(".")
    ))
}

fn lookup<'a, S: AsRef<str>>(table: &'a toml::Table, path: &[S]) -> Option<&'a toml::Value> {
    let (first, rest) = path.split_first()?;
    let mut value = table.get(first.as_ref())?;
    for key in rest {
        value = value.as_table()?.get(key.as_ref())?;
    }
    Some(value)
}

fn string(table: &toml::Table, key: &str) -> Result<Option<String>, Error> {
    table
        .get(key)
        .map(|v| {
            v.as_str()
                .map(str::to_owned)
                .ok_or_else(|| Error::message(format!("'{key}' must be a string")))
        })
        .transpose()
}

fn generation(table: &toml::Table) -> Result<Generation, Error> {
    let mut pbf = BTreeMap::new();
    if let Some(variants) = table.get("pbf") {
        let variants = variants
            .as_table()
            .ok_or_else(|| Error::message("'pbf' must be a table"))?;
        for (variant, entry) in variants {
            pbf.insert(variant.clone(), file_entry(entry)?);
        }
    }
    let mut osc = BTreeMap::new();
    for (seq, entry) in osc_entries(table)?.unwrap_or_default() {
        osc.insert(seq, file_entry_table(entry)?);
    }
    Ok(Generation {
        download_date: string(table, "download_date")?,
        pbf,
        osc,
    })
}

/// The one decoder of a generation's `osc` table, shared by acquisition
/// (`generation`) and selection (`select_osc`), so both read the same
/// sequences. `None` when the table is absent. Every key must be a canonical
/// decimal sequence (digits only, no sign, no leading zero except `0`) and
/// every entry a table: `011` and `11` would otherwise name one sequence
/// with two files, and the registry writer only ever emits canonical keys.
pub(crate) fn osc_entries(
    generation: &toml::Table,
) -> Result<Option<BTreeMap<u64, &toml::Table>>, Error> {
    let Some(seqs) = generation.get("osc") else {
        return Ok(None);
    };
    let seqs = seqs
        .as_table()
        .ok_or_else(|| Error::message("'osc' must be a table"))?;
    let mut out = BTreeMap::new();
    for (key, entry) in seqs {
        let entry = entry
            .as_table()
            .ok_or_else(|| Error::message(format!("osc.{key} must be a table")))?;
        out.insert(osc_sequence(key)?, entry);
    }
    Ok(Some(out))
}

/// The sequence a key names. `benches/lib/osc.lua` applies the same rule to
/// the keys a bench selects.
pub(crate) fn osc_sequence(key: &str) -> Result<u64, Error> {
    let canonical = !key.is_empty()
        && key.bytes().all(|b| b.is_ascii_digit())
        && (key == "0" || !key.starts_with('0'));
    canonical
        .then(|| key.parse::<u64>().ok())
        .flatten()
        .ok_or_else(|| {
            Error::message(format!(
                "osc key '{key}' is not a canonical sequence (unsigned 64-bit decimal, \
                 no leading zero)"
            ))
        })
}

fn file_entry(value: &toml::Value) -> Result<FileEntry, Error> {
    file_entry_table(
        value
            .as_table()
            .ok_or_else(|| Error::message("a file entry must be a table"))?,
    )
}

fn file_entry_table(table: &toml::Table) -> Result<FileEntry, Error> {
    // Literal, as brokkr reads it; only the empty name is refused.
    let file = string(table, "file")?
        .filter(|f| !f.is_empty())
        .ok_or_else(|| Error::message("a file entry requires a non-empty 'file'"))?;
    refuse_retired_pin(table)?;
    let xxhash = string(table, "xxhash")?
        .map(|d| normalize_digest(&d))
        .transpose()?;
    let seq = table
        .get("seq")
        .map(|v| {
            v.as_integer()
                .and_then(|n| u64::try_from(n).ok())
                .ok_or_else(|| Error::message("'seq' must be a non-negative integer"))
        })
        .transpose()?;
    Ok(FileEntry { file, xxhash, seq })
}

/// One read-modify-write transaction on the file owning a dataset table,
/// under a locked [`crate::Registry`]. Dropping it without
/// [`DatasetEdit::commit`] writes nothing.
#[derive(Debug)]
pub struct DatasetEdit<'r> {
    registry: &'r crate::Registry,
    /// Index of the owning file in the registry's sources.
    owner: usize,
    host: String,
    path: PathBuf,
    doc: toml_edit::DocumentMut,
    /// `[host.]HOST.datasets.KEY` as table keys.
    base: Vec<String>,
    /// One narration line per change, returned only once the commit lands.
    changes: Vec<String>,
}

/// What a commit did.
#[derive(Debug)]
pub struct Committed {
    /// One line per change, for the caller to narrate; empty when unchanged.
    pub changes: Vec<String>,
    pub outcome: Publication,
}

/// Whether, and how surely, a registry edit was published.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Publication {
    /// Nothing was written: the transaction had no change.
    Unchanged,
    /// The edit replaced the file and the directory fsync confirmed it.
    Durable,
    /// The edit replaced the file, so it is in effect, but the directory
    /// fsync failed: a power loss could still revert it. The text says why.
    Unconfirmed(String),
}

impl DatasetEdit<'_> {
    /// The file this transaction edits.
    pub fn path(&self) -> &Path {
        &self.path
    }

    fn label(&self, rest: &[&str]) -> String {
        let mut parts = self.base.clone();
        parts.extend(rest.iter().map(|p| (*p).to_owned()));
        format!("[{}]", parts.join("."))
    }

    /// The table-like item at `base.rest...`, in whatever spelling the file
    /// uses: a standard table, a dotted-key table or an inline table. With
    /// `create`, a missing level is created in its parent's spelling (an
    /// implicit standard table, with no header of its own, under a standard
    /// parent; an inline table under an inline parent); without it, a missing
    /// level is `None` and nothing is created. A level that exists and is not
    /// a table refuses.
    fn walk(&mut self, rest: &[&str], create: bool) -> Result<Option<&mut toml_edit::Item>, Error> {
        let mut path = self.base.clone();
        path.extend(rest.iter().map(|p| (*p).to_owned()));
        let shown = self.path.display().to_string();
        let not_table = |depth: usize| {
            Error::message(format!(
                "{shown}: [{}] is not a table",
                path[..depth].join(".")
            ))
        };
        let mut item = self.doc.as_item_mut();
        for (depth, key) in path.iter().enumerate() {
            let inline = item.is_inline_table();
            let table = item.as_table_like_mut().ok_or_else(|| not_table(depth))?;
            if !table.contains_key(key) {
                if !create {
                    return Ok(None);
                }
                let fresh = if inline {
                    toml_edit::Item::Value(toml_edit::Value::InlineTable(
                        toml_edit::InlineTable::new(),
                    ))
                } else {
                    let mut fresh = toml_edit::Table::new();
                    fresh.set_implicit(true);
                    toml_edit::Item::Table(fresh)
                };
                table.insert(key, fresh);
            }
            item = table.get_mut(key).ok_or_else(|| not_table(depth + 1))?;
        }
        if !item.is_table_like() {
            return Err(not_table(path.len()));
        }
        Ok(Some(item))
    }

    /// [`Self::walk`] with creation: the item is always there.
    fn walk_create(&mut self, rest: &[&str]) -> Result<&mut toml_edit::Item, Error> {
        let label = self.label(rest);
        self.walk(rest, true)?
            .ok_or_else(|| Error::message(format!("{label} could not be created")))
    }

    /// Insert `key = value` into the dataset table (made explicit when it is
    /// a standard one).
    fn set_dataset_value(&mut self, key: &str, value: toml_edit::Item) -> Result<(), Error> {
        let ds = self.walk_create(&[])?;
        if let toml_edit::Item::Table(table) = ds {
            table.set_implicit(false);
        }
        table_like(ds)?.insert(key, value);
        Ok(())
    }

    /// Make the dataset table explicit and set its `origin`.
    pub fn set_origin(&mut self, origin: &str) -> Result<(), Error> {
        let label = self.label(&[]);
        self.set_dataset_value("origin", toml_edit::value(origin))?;
        self.changes.push(format!("set origin of {label}"));
        Ok(())
    }

    /// Set the primary data's `download_date` (`YYYY-MM-DD`).
    pub fn set_download_date(&mut self, date: &str) -> Result<(), Error> {
        let label = self.label(&[]);
        self.set_dataset_value("download_date", toml_edit::value(date))?;
        self.changes.push(format!("set download_date of {label}"));
        Ok(())
    }

    /// Add the entry `key` under `base.rest...`, in the parent's spelling.
    /// The entry is validated before any level is created.
    fn set_file_entry(&mut self, rest: &[&str], key: &str, entry: &FileEntry) -> Result<(), Error> {
        let mut full = rest.to_vec();
        full.push(key);
        let label = self.label(&full);
        if entry.file.is_empty() {
            return Err(Error::message(format!(
                "{label}: a file entry requires a non-empty 'file'"
            )));
        }
        let mut table = toml_edit::Table::new();
        table.decor_mut().set_prefix("\n");
        table.insert("file", toml_edit::value(entry.file.as_str()));
        if let Some(xxhash) = &entry.xxhash {
            table.insert("xxhash", toml_edit::value(xxhash.as_str()));
        }
        if let Some(seq) = entry.seq {
            let seq = i64::try_from(seq)
                .map_err(|_| Error::message(format!("seq {seq} does not fit a TOML integer")))?;
            table.insert("seq", toml_edit::value(seq));
        }
        let parent = self.walk_create(rest)?;
        let item = if parent.is_inline_table() {
            toml_edit::Item::Value(toml_edit::Value::InlineTable(table.into_inline_table()))
        } else {
            toml_edit::Item::Table(table)
        };
        table_like(parent)?.insert(key, item);
        self.changes.push(format!("added {label}"));
        Ok(())
    }

    /// `[..pbf.VARIANT]` on the primary data.
    pub fn set_pbf(&mut self, variant: &str, entry: &FileEntry) -> Result<(), Error> {
        self.set_file_entry(&["pbf"], variant, entry)
    }

    /// Insert a sequence on an existing primary PBF entry, never replacing one.
    pub fn set_pbf_seq(&mut self, variant: &str, seq: u64) -> Result<(), Error> {
        self.set_seq(&["pbf"], variant, seq)
    }

    /// Insert a sequence on an existing snapshot PBF, never replacing one.
    pub fn set_snapshot_pbf_seq(
        &mut self,
        snap: &str,
        variant: &str,
        seq: u64,
    ) -> Result<(), Error> {
        self.set_seq(&["snapshot", snap, "pbf"], variant, seq)
    }

    /// Insert `seq` on an existing entry in whatever spelling it has; the
    /// entry and its parents are never created.
    fn set_seq(&mut self, rest: &[&str], variant: &str, seq: u64) -> Result<(), Error> {
        let full = [rest, &[variant]].concat();
        let label = self.label(&full);
        let seq = i64::try_from(seq)
            .map_err(|_| Error::message("sequence does not fit a TOML integer"))?;
        let entry = self
            .walk(&full, false)?
            .ok_or_else(|| Error::message(format!("{label} does not exist")))?;
        let table = table_like(entry)?;
        if table.contains_key("seq") {
            return Err(Error::message(format!("{label} already has seq")));
        }
        table.insert("seq", toml_edit::value(seq));
        self.changes.push(format!("set seq of {label}"));
        Ok(())
    }

    /// `[..osc.SEQ]` on the primary data.
    pub fn set_osc(&mut self, seq: u64, entry: &FileEntry) -> Result<(), Error> {
        self.set_file_entry(&["osc"], &seq.to_string(), entry)
    }

    /// `[..snapshot.KEY]` with its `download_date`.
    pub fn set_snapshot_header(&mut self, snap: &str, date: &str) -> Result<(), Error> {
        let label = self.label(&["snapshot", snap]);
        let item = self.walk_create(&["snapshot", snap])?;
        if let toml_edit::Item::Table(table) = item {
            table.set_implicit(false);
            if table.decor().prefix().is_none() {
                table.decor_mut().set_prefix("\n");
            }
        }
        table_like(item)?.insert("download_date", toml_edit::value(date));
        self.changes.push(format!("added {label}"));
        Ok(())
    }

    /// Remove an entire snapshot, including OSCs and extension tables; an
    /// absent snapshot is no change. The caller must explicitly authorize
    /// replacement before calling this.
    pub fn remove_snapshot(&mut self, snap: &str) -> Result<(), Error> {
        let label = self.label(&["snapshot", snap]);
        let Some(snapshots) = self.walk(&["snapshot"], false)? else {
            return Ok(());
        };
        if table_like(snapshots)?.remove(snap).is_some() {
            self.changes.push(format!("removed {label}"));
        }
        Ok(())
    }

    /// `[..snapshot.KEY.pbf.VARIANT]`.
    pub fn set_snapshot_pbf(
        &mut self,
        snap: &str,
        variant: &str,
        entry: &FileEntry,
    ) -> Result<(), Error> {
        self.set_file_entry(&["snapshot", snap, "pbf"], variant, entry)
    }

    /// `[..snapshot.KEY.osc.SEQ]`.
    pub fn set_snapshot_osc(
        &mut self,
        snap: &str,
        seq: u64,
        entry: &FileEntry,
    ) -> Result<(), Error> {
        self.set_file_entry(&["snapshot", snap, "osc"], &seq.to_string(), entry)
    }

    /// Move the primary `pbf`/`osc` tables under `snapshot.SNAP` (bodies,
    /// `seq` and comments kept), give that snapshot `old_date`, and set the
    /// dataset's own `download_date` to `new_date`. The snapshot header is
    /// pinned just ahead of the first moved table so it renders above them.
    ///
    /// The archive key must be new, and that is checked before anything
    /// moves. Under a standard dataset table an inline `snapshot` namespace
    /// is first expanded to a standard table, so the moved standard tables
    /// stay standard and keep their comments instead of being reformatted
    /// into inline values; under an inline dataset everything moved is
    /// already inline.
    pub fn rotate_primary_to_snapshot(
        &mut self,
        snap: &str,
        old_date: &str,
        new_date: &str,
    ) -> Result<(), Error> {
        let label = self.label(&[]);
        if self.walk(&["snapshot", snap], false)?.is_some() {
            return Err(Error::message(format!(
                "{} already exists",
                self.label(&["snapshot", snap])
            )));
        }
        let ds = self.walk_create(&[])?;
        if let toml_edit::Item::Table(ds) = ds
            && let Some(namespace) = ds.get_mut("snapshot")
            && namespace.is_inline_table()
            && let toml_edit::Item::Value(toml_edit::Value::InlineTable(inline)) =
                std::mem::take(namespace)
        {
            *namespace = toml_edit::Item::Table(expand_inline(&inline));
        }
        let ds = table_like(ds)?;
        let pbf = remove_keyed(ds, "pbf");
        let osc = remove_keyed(ds, "osc");
        self.set_dataset_value("download_date", toml_edit::value(new_date))?;
        let first = [pbf.as_ref(), osc.as_ref()]
            .into_iter()
            .flatten()
            .filter_map(|(_, item)| min_table_position(item))
            .min();
        self.set_snapshot_header(snap, old_date)?;
        let item = self.walk_create(&["snapshot", snap])?;
        if let (toml_edit::Item::Table(table), Some(pos)) = (&mut *item, first) {
            table.set_position(Some(pos));
        }
        for (key, moved) in [pbf, osc].into_iter().flatten() {
            // The key travels with its formatting, so a comment written
            // before `pbf = { ... }` in an inline dataset moves with it
            // (`TableLike::entry_format` drops it for inline tables).
            match &mut *item {
                toml_edit::Item::Table(table) => {
                    table.insert_formatted(&key, moved);
                }
                toml_edit::Item::Value(toml_edit::Value::InlineTable(table)) => {
                    let value = moved
                        .into_value()
                        .map_err(|_| Error::message(format!("{label}: cannot inline {key}")))?;
                    table.insert_formatted(&key, value);
                }
                _ => return Err(Error::message(format!("{label}: expected a table"))),
            }
        }
        self.changes
            .push(format!("rotated {label} pbf/osc tables -> snapshot.{snap}"));
        Ok(())
    }

    /// Atomically replace the owning file with the edited document.
    ///
    /// Before the replacement, under the registry's locks: every file this
    /// edit registers must not resolve through a name the registry reserves
    /// (a config file, a lock, a staging name); creating the staging name
    /// must not fill a registered file or a config path; the staged bytes,
    /// composed with the other sources, must carry exactly the edited
    /// dataset table; and, with the staged file already written and synced,
    /// the config graph on disk must still be the one the registry locked.
    /// An error means nothing was replaced, and the registry may open
    /// another transaction. Once the rename lands the edit is in effect
    /// whatever follows, so a failed directory fsync is reported as
    /// [`Publication::Unconfirmed`], not as an error, and the registry is
    /// spent: it commits one edit.
    pub fn commit(self) -> Result<Committed, Error> {
        if self.changes.is_empty() {
            return Ok(Committed {
                changes: Vec::new(),
                outcome: Publication::Unchanged,
            });
        }
        let registry = self.registry;
        registry.authorize()?;
        let config: &Config = registry;
        let staged = self.doc.to_string();
        let table = crate::compose::source_table(&self.path, &staged)?;
        // Every registration the candidate adds to the dataset, whatever
        // setter history produced it, must not resolve through a reserved
        // name; registrations it already had are not new uses.
        let data_dir = config.data_dir(&self.host)?;
        let before = lookup(&config.table, &self.base)
            .map(file_values)
            .unwrap_or_default();
        for file in lookup(&table, &self.base)
            .map(file_values)
            .unwrap_or_default()
        {
            if !before.contains(&file) {
                registry.refuse_reserved(&data_dir.join(&file), "registered file")?;
            }
        }
        registry.refuse_protected(&staging_path(&self.path)?, "registry staging name")?;
        registry.refuse_replacing_config(&self.path)?;
        // Compared as rendered TOML: a NaN float never equals itself.
        let render = |value: Option<&toml::Value>| value.map(toml::Value::to_string);
        let intended = render(lookup(&table, &self.base));
        let composed = config.compose_with(self.owner, table);
        if render(lookup(&composed, &self.base)) != intended {
            return Err(shadowed(&self.path, &self.base));
        }
        let outcome = replace_file(&self.path, staged.as_bytes(), || registry.revalidate())?;
        registry.spend();
        let shown = self.path.display().to_string();
        Ok(Committed {
            changes: self
                .changes
                .into_iter()
                .map(|c| format!("{c} in {shown}"))
                .collect(),
            outcome,
        })
    }
}

/// The table view of an item [`DatasetEdit::walk`] already proved table-like.
fn table_like(item: &mut toml_edit::Item) -> Result<&mut dyn toml_edit::TableLike, Error> {
    item.as_table_like_mut()
        .ok_or_else(|| Error::message("registry edit: expected a table"))
}

/// Remove `name` with its formatted key.
fn remove_keyed(
    table: &mut dyn toml_edit::TableLike,
    name: &str,
) -> Option<(toml_edit::Key, toml_edit::Item)> {
    let key = table.key(name)?.clone();
    table.remove(name).map(|item| (key, item))
}

/// A standard table holding an inline table's entries, keeping each
/// entry's key and value formatting (comments of a multi-line inline table
/// included) and carrying a comment after or inside the braces onto the new
/// header, where `InlineTable::into_table` would reformat them all away.
/// Whitespace that only spaced the entries inside the braces is dropped.
fn expand_inline(inline: &toml_edit::InlineTable) -> toml_edit::Table {
    fn only_space(raw: Option<&toml_edit::RawString>) -> bool {
        raw.and_then(toml_edit::RawString::as_str)
            .is_none_or(|s| s.trim().is_empty())
    }
    let mut out = toml_edit::Table::new();
    let names: Vec<String> = inline.iter().map(|(name, _)| name.to_owned()).collect();
    for name in names {
        let Some((key, item)) = inline.get_key_value(&name) else {
            continue;
        };
        let mut key = key.clone();
        let mut item = item.clone();
        let decor = key.leaf_decor_mut();
        if only_space(decor.prefix()) {
            decor.set_prefix("");
        }
        if only_space(decor.suffix()) {
            decor.set_suffix(" ");
        }
        if let Some(value) = item.as_value_mut() {
            let decor = value.decor_mut();
            if only_space(decor.prefix()) {
                decor.set_prefix(" ");
            }
            if only_space(decor.suffix()) {
                decor.set_suffix("");
            }
        }
        out.insert_formatted(&key, item);
    }
    let mut prefix = String::from("\n");
    for raw in [inline.decor().suffix(), Some(inline.trailing())] {
        if let Some(text) = raw.and_then(toml_edit::RawString::as_str)
            && !text.trim().is_empty()
        {
            for line in text.lines().map(str::trim).filter(|l| !l.is_empty()) {
                prefix.push_str(line);
                prefix.push('\n');
            }
        }
    }
    out.decor_mut().set_prefix(prefix);
    out
}

/// Every string `file` under a `datasets` table, as (dataset key, file), at
/// any depth in any table or array of tables.
fn files_under(datasets: &toml::Table) -> Vec<(String, String)> {
    fn walk(value: &toml::Value, key: &str, out: &mut Vec<(String, String)>) {
        match value {
            toml::Value::Table(table) => {
                if let Some(toml::Value::String(file)) = table.get("file") {
                    out.push((key.to_owned(), file.clone()));
                }
                for child in table.values() {
                    walk(child, key, out);
                }
            }
            toml::Value::Array(items) => {
                for child in items {
                    walk(child, key, out);
                }
            }
            _ => {}
        }
    }
    let mut out = Vec::new();
    for (key, dataset) in datasets {
        walk(dataset, key, &mut out);
    }
    out
}

/// Every string `path` directly on a dataset of a `datasets` table, as
/// (dataset key, path): brokkr's plain input, read at that level only.
fn inputs_under(datasets: &toml::Table) -> Vec<(String, String)> {
    datasets
        .iter()
        .filter_map(|(key, dataset)| match dataset.get("path") {
            Some(toml::Value::String(path)) => Some((key.clone(), path.clone())),
            _ => None,
        })
        .collect()
}

fn min_table_position(item: &toml_edit::Item) -> Option<isize> {
    let table = item.as_table()?;
    let children = table
        .iter()
        .filter_map(|(_, child)| min_table_position(child))
        .min();
    match (table.position(), children) {
        (Some(a), Some(b)) => Some(a.min(b)),
        (a, b) => a.or(b),
    }
}

/// The staging sibling `replace_file` writes before renaming over `path`.
pub(crate) fn staging_path(path: &Path) -> Result<PathBuf, Error> {
    let dir = path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    let name = path
        .file_name()
        .ok_or_else(|| Error::message(format!("{}: no file name", path.display())))?;
    let mut tmp_name = std::ffi::OsString::from(".");
    tmp_name.push(name);
    tmp_name.push(".tmp");
    Ok(dir.join(tmp_name))
}

/// Replace `path` with `bytes`: write a sibling temp file, set its
/// permissions, fsync it, run `before_rename`, rename it over `path`, fsync
/// the directory. An error means `path` was not replaced (the temp is
/// removed). After the rename the new bytes are in effect, so a failed
/// directory fsync returns [`Publication::Unconfirmed`] and the staging name,
/// which may already name something new, is not touched. The temp is opened
/// create-new, so an existing entry at the temp name (a registered data file
/// that happens to carry it, a symlink, or a stale temp from a killed run)
/// is refused and left untouched rather than truncated; a stale temp must be
/// removed by hand.
pub(crate) fn replace_file(
    path: &Path,
    bytes: &[u8],
    before_rename: impl FnOnce() -> Result<(), Error>,
) -> Result<Publication, Error> {
    let at = |e: std::io::Error| Error::message(format!("{}: {e}", path.display()));
    let dir = path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    let tmp = staging_path(path)?;
    let mut file = match std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&tmp)
    {
        Ok(file) => file,
        Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {
            return Err(Error::message(format!(
                "{}: staging path {} already exists; refusing to overwrite it \
                 (remove it if it is a stale temp from an interrupted run)",
                path.display(),
                tmp.display()
            )));
        }
        Err(e) => return Err(at(e)),
    };
    let staged = (|| {
        file.write_all(bytes).map_err(at)?;
        if let Ok(meta) = std::fs::metadata(path) {
            file.set_permissions(meta.permissions()).map_err(at)?;
        }
        file.sync_all().map_err(at)?;
        drop(file);
        before_rename()?;
        std::fs::rename(&tmp, path).map_err(at)
    })();
    if let Err(e) = staged {
        std::fs::remove_file(&tmp).ok();
        return Err(e);
    }
    Ok(match std::fs::File::open(dir).and_then(|d| d.sync_all()) {
        Ok(()) => Publication::Durable,
        Err(e) => Publication::Unconfirmed(format!(
            "{}: replaced, but syncing {} failed: {e}",
            path.display(),
            dir.display()
        )),
    })
}
