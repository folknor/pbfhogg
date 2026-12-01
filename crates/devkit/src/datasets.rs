use std::io::Read;
use std::path::{Path, PathBuf};

use crate::{Config, Error};

/// Exact role binding and content identity. Unpinned inputs still have an
/// observed digest; a configured pin is never substituted for observation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResolvedInput {
    pub role: String,
    pub variant: String,
    pub path: PathBuf,
    pub expected_digest: Option<String>,
    pub observed_digest: String,
}

/// Compute XXH3-128 over file bytes, printed as 32 lowercase hex digits.
/// Anything but a regular file, and unreadable inputs, are errors. No cache
/// can hide changes.
///
/// The open is nonblocking and the type is checked on the open descriptor,
/// so a FIFO at the name (directly, through a symlink, or swapped in after
/// any earlier stat) refuses instead of waiting for a writer. Symlinks are
/// followed: a registered file may be a link onto another drive. Reads of a
/// regular file ignore `O_NONBLOCK`. Opening a device can still reach its
/// driver before the check; registrations are operator-written, and only
/// an `O_PATH` reopen through procfs would close that.
pub fn file_digest(path: &Path) -> Result<String, Error> {
    let mut file = open_regular(path)?;
    Ok(digest_open(&mut file, path)?.0)
}

/// Open `path` for reading the way `file_digest` does: nonblocking, with
/// the regular-file check made on the descriptor. A caller that hashes and
/// then reads the same bytes keeps this descriptor, so nothing swapped in
/// at the name afterwards (a FIFO among them) is ever opened.
pub fn open_regular(path: &Path) -> Result<std::fs::File, Error> {
    use std::os::unix::fs::OpenOptionsExt as _;
    let at = |e| Error::message(format!("{}: {e}", path.display()));
    let file = std::fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NONBLOCK)
        .open(path)
        .map_err(at)?;
    if !file.metadata().map_err(at)?.is_file() {
        return Err(Error::message(format!(
            "{}: expected a regular file",
            path.display()
        )));
    }
    Ok(file)
}

/// Hash a descriptor from `open_regular` from its first byte, returning the
/// digest and the number of bytes hashed. The stamp checks are
/// `file_digest`'s: the descriptor must not change while it is read, and
/// `path` must still name the same unchanged file (checked by `stat`, which
/// never opens what is there).
pub fn digest_open(file: &mut std::fs::File, path: &Path) -> Result<(String, u64), Error> {
    use std::io::Seek as _;
    let at = |e| Error::message(format!("{}: {e}", path.display()));
    file.rewind().map_err(at)?;
    let before = stamp(&file.metadata().map_err(at)?);
    let mut hash = xxhash_rust::xxh3::Xxh3::new();
    let mut total = 0u64;
    let mut buffer = vec![0; crate::tunables::DIGEST_BUFFER_BYTES];
    loop {
        let count = match file.read(&mut buffer) {
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
            other => other.map_err(at)?,
        };
        if count == 0 {
            break;
        }
        hash.update(&buffer[..count]);
        total += count as u64;
    }
    let after = stamp(&file.metadata().map_err(at)?);
    let named = stamp(&std::fs::metadata(path).map_err(at)?);
    if before != after || after != named {
        return Err(Error::message(format!(
            "{}: changed while it was hashed",
            path.display()
        )));
    }
    Ok((format!("{:032x}", hash.digest128()), total))
}

impl Config {
    /// Resolve a PBF role from the selected host, dataset, snapshot and
    /// variant. None and "base" select primary data. Named snapshots never
    /// fall back to primary data. Relative file paths use the host's data
    /// directory (default "data"), itself relative to the project root.
    pub fn resolve_input(
        &self,
        host: &str,
        dataset: &str,
        snapshot: Option<&str>,
        role: &str,
        variant: &str,
    ) -> Result<ResolvedInput, Error> {
        let host_table = self.selected_host(host)?;
        let datasets = child_table(host_table, "datasets")?;
        let mut selected = child_table(datasets, dataset)?;
        if let Some(key) = snapshot.filter(|key| *key != "base") {
            if key.is_empty()
                || !key
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
            {
                return Err(Error::message(format!("invalid snapshot key '{key}'")));
            }
            selected = child_table(child_table(selected, "snapshot")?, key)?;
        }
        let entry = child_table(child_table(selected, "pbf")?, variant)?;
        self.resolve_entry(host, role, variant, entry)
    }

    pub(crate) fn resolve_entry(
        &self,
        host: &str,
        role: &str,
        variant: &str,
        entry: &toml::Table,
    ) -> Result<ResolvedInput, Error> {
        // File names are literal, as brokkr reads them: only the empty name,
        // which would name the data directory itself, is refused.
        let file = optional_string(entry, "file")?
            .filter(|file| !file.is_empty())
            .ok_or_else(|| Error::message("file entry requires a non-empty 'file'"))?;
        refuse_retired_pin(entry)?;
        let expected_digest = optional_string(entry, "xxhash")?
            .map(normalize_digest)
            .transpose()?;
        let path = self.data_dir(host)?.join(file);
        let observed_digest = file_digest(&path)?;
        if let Some(expected) = &expected_digest
            && expected != &observed_digest
        {
            return Err(Error::message(format!(
                "{}: xxhash mismatch: expected {expected}, observed {observed_digest}",
                path.display()
            )));
        }
        Ok(ResolvedInput {
            role: role.to_owned(),
            variant: variant.to_owned(),
            path,
            expected_digest,
            observed_digest,
        })
    }

    /// How `host` selects a host table of this config, by brokkr's rules.
    pub fn host_selection(&self, host: &str) -> Result<crate::HostSelection<'_>, Error> {
        crate::hosts::select(&self.table, host)
    }

    /// Host scratch path: `scratch` (default "data/scratch", independent of
    /// `data`) under the project root, joined without folding `..`. A host
    /// with no table of its own gets the default, as brokkr gives it.
    pub fn scratch_root(&self, host: &str) -> Result<PathBuf, Error> {
        self.host_path(host, "scratch", "data/scratch")
    }

    /// Host data directory: `data` (default "data") under the project root,
    /// joined without folding `..`. A host with no table of its own gets the
    /// default, as brokkr gives it; the dataset readers and the registry still
    /// refuse such a host.
    pub fn data_dir(&self, host: &str) -> Result<PathBuf, Error> {
        self.host_path(host, "data", "data")
    }

    fn host_path(&self, host: &str, key: &str, default: &str) -> Result<PathBuf, Error> {
        let value = match self.host_selection(host)? {
            crate::HostSelection::Matched { table, .. } => optional_string(table, key)?,
            crate::HostSelection::NoSections | crate::HostSelection::Unmatched { .. } => None,
        };
        Ok(self.root.join(value.unwrap_or(default)))
    }

    /// The host's own table; a host without one is refused.
    pub(crate) fn selected_host(&self, host: &str) -> Result<&toml::Table, Error> {
        crate::hosts::require(&self.table, host).map(|(_, table)| table)
    }
}

pub(crate) fn child_table<'a>(table: &'a toml::Table, key: &str) -> Result<&'a toml::Table, Error> {
    table
        .get(key)
        .and_then(toml::Value::as_table)
        .ok_or_else(|| Error::message(format!("missing or invalid table '{key}'")))
}

pub(crate) fn optional_string<'a>(
    table: &'a toml::Table,
    key: &str,
) -> Result<Option<&'a str>, Error> {
    table
        .get(key)
        .map(|value| {
            value
                .as_str()
                .ok_or_else(|| Error::message(format!("'{key}' must be a string")))
        })
        .transpose()
}

/// Every reader of a file entry (input resolution and the registry's typed
/// view for acquisition and promotion) refuses the retired `sha256` pin, so
/// an entry pinned only that way is never treated as unpinned.
pub(crate) fn refuse_retired_pin(entry: &toml::Table) -> Result<(), Error> {
    if entry.contains_key("sha256") {
        return Err(Error::message(
            "dataset pin 'sha256' is retired; configure 'xxhash' instead",
        ));
    }
    Ok(())
}

pub(crate) fn normalize_digest(value: &str) -> Result<String, Error> {
    if value.len() != 32 || !value.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err(Error::message(format!(
            "invalid XXH3-128 digest '{value}': expected 32 hex digits"
        )));
    }
    Ok(value.to_ascii_lowercase())
}

// Same stable-read check as brokkr's preflight digest path. This detects
// ordinary concurrent writes and replacements; it is not a file lock.
fn stamp(metadata: &std::fs::Metadata) -> (u64, u64, u64, i64, i64, i64, i64) {
    use std::os::unix::fs::MetadataExt;
    (
        metadata.dev(),
        metadata.ino(),
        metadata.len(),
        metadata.mtime(),
        metadata.mtime_nsec(),
        metadata.ctime(),
        metadata.ctime_nsec(),
    )
}
