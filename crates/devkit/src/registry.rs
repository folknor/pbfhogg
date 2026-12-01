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

impl Config {
    /// Every file registered on one host, as (dataset key, `file` value), for
    /// publication collision checks. Kind-agnostic: any table, or table in
    /// an array, anywhere under a dataset that carries a string `file` is a
    /// registration (PBF, OSC, polygon, PMTiles, or a kind this crate does
    /// not read), so `file` is a reserved field in dataset tables.
    pub fn registered_files(&self, host: &str) -> Result<Vec<(String, String)>, Error> {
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
        let table = self.selected_host(host)?;
        let Some(datasets) = table.get("datasets") else {
            return Ok(Vec::new());
        };
        let datasets = datasets
            .as_table()
            .ok_or_else(|| Error::message("datasets must be a table"))?;
        let mut out = Vec::new();
        for (key, dataset) in datasets {
            walk(dataset, key, &mut out);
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
        self.refuse_protected(&staging_path(&edit.path)?, "registry staging name")
    }
}

/// Every string `file` under `value`, at any depth: the registrations of a
/// dataset table, whatever their kind (see `Config::registered_files`).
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

fn osc_sequence(key: &str) -> Result<u64, Error> {
    let canonical = !key.is_empty()
        && key.bytes().all(|b| b.is_ascii_digit())
        && (key == "0" || !key.starts_with('0'));
    canonical
        .then(|| key.parse::<u64>().ok())
        .flatten()
        .ok_or_else(|| {
            Error::message(format!(
                "osc key '{key}' is not a canonical sequence (decimal digits, no sign, \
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

    /// The table at `base.rest...`, creating missing levels as implicit
    /// tables (no header of their own).
    fn table_mut(&mut self, rest: &[&str]) -> Result<&mut toml_edit::Table, Error> {
        let mut path = self.base.clone();
        path.extend(rest.iter().map(|p| (*p).to_owned()));
        let shown = self.path.display().to_string();
        let mut table = self.doc.as_table_mut();
        for (depth, key) in path.iter().enumerate() {
            if !table.contains_key(key) {
                let mut fresh = toml_edit::Table::new();
                fresh.set_implicit(true);
                table.insert(key, toml_edit::Item::Table(fresh));
            }
            table = table
                .get_mut(key)
                .and_then(toml_edit::Item::as_table_mut)
                .ok_or_else(|| {
                    Error::message(format!(
                        "{shown}: [{}] is not a table (inline tables and dotted keys are \
                         not supported here)",
                        path[..=depth].join(".")
                    ))
                })?;
        }
        Ok(table)
    }

    /// Make the dataset table explicit and set its `origin`.
    pub fn set_origin(&mut self, origin: &str) -> Result<(), Error> {
        let label = self.label(&[]);
        let ds = self.table_mut(&[])?;
        ds.set_implicit(false);
        ds.insert("origin", toml_edit::value(origin));
        self.changes.push(format!("set origin of {label}"));
        Ok(())
    }

    /// Set the primary data's `download_date` (`YYYY-MM-DD`).
    pub fn set_download_date(&mut self, date: &str) -> Result<(), Error> {
        let label = self.label(&[]);
        let ds = self.table_mut(&[])?;
        ds.set_implicit(false);
        ds.insert("download_date", toml_edit::value(date));
        self.changes.push(format!("set download_date of {label}"));
        Ok(())
    }

    fn set_file_entry(&mut self, rest: &[&str], key: &str, entry: &FileEntry) -> Result<(), Error> {
        let mut full = rest.to_vec();
        full.push(key);
        let label = self.label(&full);
        if entry.file.is_empty() {
            return Err(Error::message(format!(
                "{label}: a file entry requires a non-empty 'file'"
            )));
        }
        let parent = self.table_mut(rest)?;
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
        parent.insert(key, toml_edit::Item::Table(table));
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

    fn set_seq(&mut self, rest: &[&str], variant: &str, seq: u64) -> Result<(), Error> {
        let label = self.label(&[rest, &[variant]].concat());
        let seq = i64::try_from(seq)
            .map_err(|_| Error::message("sequence does not fit a TOML integer"))?;
        let parent = self.table_mut(rest)?;
        let table = parent
            .get_mut(variant)
            .and_then(toml_edit::Item::as_table_mut)
            .ok_or_else(|| Error::message(format!("{label} does not exist")))?;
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
        let table = self.table_mut(&["snapshot", snap])?;
        table.set_implicit(false);
        table.insert("download_date", toml_edit::value(date));
        if table.decor().prefix().is_none() {
            table.decor_mut().set_prefix("\n");
        }
        self.changes.push(format!("added {label}"));
        Ok(())
    }

    /// Remove an entire snapshot, including OSCs and extension tables.
    /// The caller must explicitly authorize replacement before calling this.
    pub fn remove_snapshot(&mut self, snap: &str) -> Result<(), Error> {
        let label = self.label(&["snapshot", snap]);
        self.table_mut(&["snapshot"])?.remove(snap);
        self.changes.push(format!("removed {label}"));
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
    pub fn rotate_primary_to_snapshot(
        &mut self,
        snap: &str,
        old_date: &str,
        new_date: &str,
    ) -> Result<(), Error> {
        let label = self.label(&[]);
        let ds = self.table_mut(&[])?;
        let pbf = ds.remove("pbf");
        let osc = ds.remove("osc");
        ds.set_implicit(false);
        ds.insert("download_date", toml_edit::value(new_date));
        let first = [pbf.as_ref(), osc.as_ref()]
            .into_iter()
            .flatten()
            .filter_map(min_table_position)
            .min();
        self.set_snapshot_header(snap, old_date)?;
        let table = self.table_mut(&["snapshot", snap])?;
        if let Some(pos) = first {
            table.set_position(Some(pos));
        }
        if let Some(item) = pbf {
            table.insert("pbf", item);
        }
        if let Some(item) = osc {
            table.insert("osc", item);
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
