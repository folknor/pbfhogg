//! File names of downloaded and generated inputs, and their publication.
//!
//! A file only ever appears at its final name by a rename of a staged
//! sibling after its writer exited successfully, followed by a directory
//! fsync. Under that discipline a file present at a final name is complete.

use std::path::{Path, PathBuf};

use pbfhogg_devkit::{DirEntry, Registry, resolves_through};

pub(crate) fn osc_filename(key: &str, seq: u64) -> String {
    format!("{key}-seq{seq}.osc.gz")
}

pub(crate) fn raw_pbf_filename(key: &str, date_or_snapshot: &str) -> String {
    format!("{key}-{date_or_snapshot}.osm.pbf")
}

pub(crate) fn indexed_pbf_filename(key: &str, date_or_snapshot: &str) -> String {
    format!("{key}-{date_or_snapshot}-with-indexdata.osm.pbf")
}

/// The staged sibling a writer for dataset `key` fills before publication.
/// It keeps the final name's suffix (pbfhogg reads the output format from
/// it) and is hidden. The key is delimited by `.`, which a dataset key never
/// contains, so two datasets - two different dataset locks - never share a
/// staging name even where their final names would coincide (`foo-bar`
/// snapshot `baz` and `foo` snapshot `bar-baz`).
pub(crate) fn partial(key: &str, dest: &Path) -> PathBuf {
    let mut name = std::ffi::OsString::from(format!(".partial.{key}."));
    name.push(dest.file_name().unwrap_or_default());
    dest.with_file_name(name)
}

/// Refuse when creating, replacing, filling or unlinking the directory entry
/// `target` would break a name the locked dataset registry reserves (its
/// config files, their locks and staging names), any path in `protect`, or
/// a registration of any host of the config (devkit's
/// `Registry::refuse_registered`, which also sees a dataset-level input tree
/// containing the entry); `role` names the entry in the refusal. The
/// resolution test is devkit's `resolves_through`.
fn veto(config: &Registry, target: &Path, role: &str, protect: &[&Path]) -> Result<(), String> {
    let entry = DirEntry::of(target).map_err(|e| e.to_string())?;
    let resolution_uses =
        |path: &Path, entry: &DirEntry| resolves_through(path, entry).map_err(|e| e.to_string());
    for path in config.reserved_paths().map_err(|e| e.to_string())? {
        if resolution_uses(&path, &entry)? {
            return Err(format!(
                "{} is the {role}, but resolving {} passes through it; the dataset \
                 registry reserves that name",
                target.display(),
                path.display()
            ));
        }
    }
    for path in protect {
        if resolution_uses(path, &entry)? {
            return Err(format!(
                "{} is the {role}, but resolving {} passes through it; move it elsewhere first",
                target.display(),
                path.display()
            ));
        }
    }
    config
        .refuse_registered(target, role)
        .map_err(|e| e.to_string())
}

/// Refuse to write, replace or adopt the final name `dest` when any
/// registration resolves through or contains that directory entry (see
/// `veto`). Every producer asks this before touching a final name.
pub(crate) fn claim(config: &Registry, dest: &Path) -> Result<(), String> {
    veto(config, dest, "publication name", &[])
}

/// Refuse to create or open the dataset lock at `lock` when any
/// registration, or any path in `protect`, resolves through or contains that
/// directory entry (see `veto`): its creation would fill an absent
/// registered name or change a registered tree.
pub(crate) fn reserve_lock(
    config: &Registry,
    lock: &Path,
    protect: &[&Path],
) -> Result<(), String> {
    veto(config, lock, "dataset lock name", protect)
}

/// Prepare the staged sibling of `dest` for a writer of dataset `key` of
/// `host`: refuse when the registry edit that will record it would refuse
/// whatever its entries (devkit's `Registry::preflight_edit`), or when
/// unlinking it would break a registration or any path in `protect` (see
/// `veto`), else remove whatever stale file is there. Every new file the
/// tool publishes is staged here first, so a refusal the registry would
/// make comes before anything is transferred or published, and a run that
/// publishes nothing new never asks.
pub(crate) fn stage(
    config: &Registry,
    host: &str,
    key: &str,
    dest: &Path,
    protect: &[&Path],
) -> Result<PathBuf, String> {
    config
        .preflight_edit(host, key)
        .map_err(|e| e.to_string())?;
    let staged = partial(key, dest);
    veto(config, &staged, "staging name", protect)?;
    clear(&staged)?;
    Ok(staged)
}

/// The private staging directory a pbfhogg child writing an output for
/// dataset `key` in `dir` gets as `--staging-dir`, so the child's own
/// `.pbfhogg-tmp-*` entry, a name only the child chooses, lands inside a
/// directory this tool vetoed and created. Keyed by the dataset alone (its
/// lock serializes every writer of the key in the directory) and ending in
/// `.work`, which no generated file name does.
pub(crate) fn child_staging_dir(key: &str, dir: &Path) -> PathBuf {
    dir.join(format!(".child.{key}.work"))
}

/// Veto and exclusively create the child staging directory of `key` in
/// `dir` (see `child_staging_dir`). Anything already at that name is
/// refused, never removed, even an empty directory: a root veto cannot see a
/// registration reaching it or its contents through a bind mount of it, so
/// only the run that created it may remove it.
pub(crate) fn make_child_staging(
    config: &Registry,
    key: &str,
    dir: &Path,
    protect: &[&Path],
) -> Result<PathBuf, String> {
    use std::os::unix::fs::DirBuilderExt;
    let work = child_staging_dir(key, dir);
    veto(config, &work, "child staging directory", protect)?;
    match std::fs::DirBuilder::new().mode(0o700).create(&work) {
        Ok(()) => Ok(work),
        Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => Err(format!(
            "{} already exists, perhaps left by a killed run; it is never removed \
             automatically: inspect and remove it, then retry",
            work.display()
        )),
        Err(e) => Err(format!("{}: {e}", work.display())),
    }
}

/// Remove the child staging directory once the child has exited. It must be
/// empty: a child that succeeded leaves nothing in it, and anything left is
/// reported rather than deleted.
pub(crate) fn remove_child_staging(work: &Path) -> Result<(), String> {
    std::fs::remove_dir(work).map_err(|e| {
        format!(
            "cannot remove the child staging directory {}: {e}; inspect and remove it",
            work.display()
        )
    })
}

/// Make a file found complete at its final name durable before it is
/// registered: a run that died between rename and directory fsync left a
/// name a power failure could still lose.
pub(crate) fn make_durable(path: &Path) -> Result<(), String> {
    std::fs::File::open(path)
        .and_then(|f| f.sync_all())
        .map_err(|e| format!("{}: {e}", path.display()))?;
    sync_parent(path)
}

/// fsync the directory containing `path`.
pub(crate) fn sync_parent(path: &Path) -> Result<(), String> {
    let dir = path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    std::fs::File::open(dir)
        .and_then(|d| d.sync_all())
        .map_err(|e| format!("{}: {e}", dir.display()))
}

/// Publish a finished staged file: fsync it, rename it to `dest`, fsync the
/// directory, so a registry entry committed afterwards never names a file a
/// crash could lose.
pub(crate) fn publish(staged: &Path, dest: &Path) -> Result<(), String> {
    std::fs::File::open(staged)
        .and_then(|f| f.sync_all())
        .and_then(|()| std::fs::rename(staged, dest))
        .map_err(|e| format!("{} -> {}: {e}", staged.display(), dest.display()))?;
    sync_parent(dest)
}

/// Remove a stale staged file. Only called under the dataset lock, when no
/// writer of it can be alive: the staging name carries the dataset key, and
/// every writer of it holds that key's lock.
fn clear(staged: &Path) -> Result<(), String> {
    match std::fs::remove_file(staged) {
        Err(e) if e.kind() != std::io::ErrorKind::NotFound => {
            Err(format!("{}: {e}", staged.display()))
        }
        _ => Ok(()),
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]
    use super::*;

    #[test]
    fn names_follow_the_registry_conventions() {
        assert_eq!(
            raw_pbf_filename("denmark", "20260411"),
            "denmark-20260411.osm.pbf"
        );
        assert_eq!(
            indexed_pbf_filename("denmark", "20260411"),
            "denmark-20260411-with-indexdata.osm.pbf"
        );
        assert_eq!(
            partial("d", Path::new("data/d-1.osm.pbf")),
            Path::new("data/.partial.d.d-1.osm.pbf")
        );
    }

    #[test]
    fn resolution_sees_the_staging_entry_through_symlinks_and_mount_spellings() {
        use std::os::unix::fs::symlink;
        let scratch = pbfhogg_test_scratch::scratch();
        let root = std::fs::canonicalize(scratch.path()).unwrap();
        let data = root.join("data");
        std::fs::create_dir_all(data.join("store")).unwrap();
        std::fs::write(data.join("store/raw.osm.pbf"), b"x").unwrap();
        let staged = data.join(".partial.d.new.osm.pbf");
        let entry = DirEntry::of(&staged).unwrap();
        let uses = |path: &Path, entry: &DirEntry| resolves_through(path, entry).unwrap();

        // A registration that traverses the staging name as a directory.
        symlink(data.join("store"), &staged).unwrap();
        let through = data.join(".partial.d.new.osm.pbf/raw.osm.pbf");
        assert!(uses(&through, &entry));
        // The same, reached through a symlinked alias of the data directory
        // and a relative link target.
        symlink(&data, root.join("alias")).unwrap();
        symlink(".partial.d.new.osm.pbf/raw.osm.pbf", data.join("indirect")).unwrap();
        assert!(uses(&root.join("alias/indirect"), &entry));
        assert!(uses(
            &root.join("alias/store/../.partial.d.new.osm.pbf"),
            &entry
        ));
        // A registration of the target file itself does not use the entry.
        assert!(!uses(&data.join("store/raw.osm.pbf"), &entry));
        assert!(!uses(&data.join("absent/x"), &entry));
        // A dangling alias of an absent final name is a use of that entry.
        let fresh = data.join("fresh.osm.pbf");
        let fresh_entry = DirEntry::of(&fresh).unwrap();
        symlink(&fresh, root.join("dangling")).unwrap();
        assert!(uses(&root.join("dangling"), &fresh_entry));
    }
}
