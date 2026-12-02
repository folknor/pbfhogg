//! Import a completed producer output. Immutable, digest-qualified names
//! keep replacement crash-safe: the old registry always names old bytes.
//! Neither the caller's file nor displaced snapshot files are deleted.
use std::path::Path;

use pbfhogg_devkit::{FileEntry, Registry, digest_open, file_digest, open_regular};

use crate::{date::CivilDate, layout, lock::DatasetLock, output};

#[derive(Clone, Copy, Debug, PartialEq, Eq, clap::ValueEnum)]
pub(crate) enum Producer {
    Cat,
    Repack,
    Degrade,
}

pub(crate) struct Request<'a> {
    pub(crate) config: &'a Registry,
    pub(crate) host: &'a str,
    pub(crate) dataset: &'a str,
    pub(crate) file: &'a Path,
    pub(crate) snapshot: &'a str,
    pub(crate) replace: bool,
    pub(crate) producer: Producer,
    pub(crate) strip_indexdata: bool,
}

fn key(value: &str) -> bool {
    !value.is_empty()
        && value
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
}

pub(crate) fn run(req: &Request<'_>) -> Result<(), String> {
    if !key(req.dataset) || !key(req.snapshot) || req.snapshot == "base" {
        return Err(
            "dataset and snapshot keys must match [A-Za-z0-9_-]+; snapshot 'base' is reserved"
                .into(),
        );
    }
    if req.strip_indexdata && req.producer != Producer::Degrade {
        return Err("--strip-indexdata is only valid with --producer degrade".into());
    }
    // The registry is locked, so this view holds for the whole run; it is
    // read before anything is created, so an unknown host refuses first.
    let view = req
        .config
        .dataset(req.host, req.dataset)
        .map_err(|e| e.to_string())?
        .ok_or_else(|| format!("dataset '{}' is not registered", req.dataset))?;
    let dir = req.config.data_dir(req.host).map_err(|e| e.to_string())?;
    let _lock = DatasetLock::acquire(req.config, &dir, req.dataset, &[req.file])?;
    if view.snapshots.contains_key(req.snapshot) && !req.replace {
        return Err(format!(
            "snapshot '{}' is already registered; use --replace-snapshot",
            req.snapshot
        ));
    }
    // Resolve the owner and prepare the entire transaction before publishing.
    let mut edit = req
        .config
        .edit_dataset(req.host, req.dataset)
        .map_err(|e| e.to_string())?;
    if req.replace {
        edit.remove_snapshot(req.snapshot)
            .map_err(|e| e.to_string())?;
    }
    let variant = if req.strip_indexdata {
        "raw"
    } else {
        "indexed"
    };
    // One descriptor serves the digest, the copy and the re-check, so a file
    // swapped in at the name afterwards (a FIFO would hang a by-name copy
    // under brokkr's machine lock) is never opened. Nonemptiness is counted
    // in the hashed bytes, not stat'ed beside them.
    let mut input = open_regular(req.file).map_err(|e| e.to_string())?;
    let (digest, bytes) = digest_open(&mut input, req.file).map_err(|e| e.to_string())?;
    if bytes == 0 {
        return Err("promotion requires a nonempty regular output file".into());
    }
    let name = format!(
        "{}-{}-{variant}-{digest}.osm.pbf",
        req.dataset, req.snapshot
    );
    let dest = dir.join(&name);
    publish_output(req, &mut input, &dest, &digest)?;
    let date = CivilDate::parse_yyyymmdd(req.snapshot).unwrap_or_else(CivilDate::today);
    edit.set_snapshot_header(req.snapshot, &date.iso())
        .map_err(|e| e.to_string())?;
    edit.set_snapshot_pbf(
        req.snapshot,
        variant,
        &FileEntry {
            file: name,
            xxhash: Some(digest),
            seq: None,
        },
    )
    .map_err(|e| e.to_string())?;
    output::committed(&edit.commit().map_err(|e| e.to_string())?, "");
    Ok(())
}

fn publish_output(
    req: &Request<'_>,
    input: &mut std::fs::File,
    dest: &Path,
    digest: &str,
) -> Result<(), String> {
    // An existing final file is reusable only if its bytes match. Never
    // follow or overwrite a pre-existing symlink, including dangling ones.
    match std::fs::symlink_metadata(dest) {
        Ok(meta) => {
            if !meta.is_file() || file_digest(dest).map_err(|e| e.to_string())? != digest {
                return Err(format!(
                    "{} already exists with different bytes or type",
                    dest.display()
                ));
            }
            // A retry reuses what an earlier run may not have made durable.
            layout::make_durable(dest)?;
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            // Recovery must not fill an absent destination any registration
            // resolves through, dangling aliases included.
            layout::claim(req.config, dest)?;
            // Even an unusual manually configured staging name belongs to
            // the registry, and the output must survive its staging.
            let staged = layout::stage(req.config, req.host, req.dataset, dest, &[req.file])?;
            copy_staged(input, &staged).map_err(|e| format!("copy output: {e}"))?;
            // Hash the staged copy and the input descriptor again after
            // copying: concurrent input changes must never turn the
            // registered pin into a claim about other bytes.
            if file_digest(&staged).map_err(|e| e.to_string())? != digest
                || digest_open(input, req.file).map_err(|e| e.to_string())?.0 != digest
            {
                return Err("output changed during promotion".into());
            }
            layout::publish(&staged, dest)?;
        }
        Err(e) => return Err(format!("{}: {e}", dest.display())),
    }
    Ok(())
}

/// Copy the hashed input descriptor into the freshly cleared staging name.
/// `create_new` refuses anything planted there since, a symlink included;
/// the input's permissions carry over as `std::fs::copy` carried them.
fn copy_staged(input: &mut std::fs::File, staged: &Path) -> std::io::Result<()> {
    use std::io::Seek as _;
    input.rewind()?;
    let mut out = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(staged)?;
    std::io::copy(input, &mut out)?;
    out.set_permissions(input.metadata()?.permissions())
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]
    use super::*;

    /// The config at `path`, loaded and locked as the tool locks it. A
    /// registry holds its locks until dropped, so a test that locks the
    /// config again drops the earlier one first.
    fn registry(path: &Path) -> Registry {
        pbfhogg_devkit::Config::load(path, None)
            .unwrap()
            .lock_registry()
            .unwrap()
    }

    /// The config at `path`, unlocked, for reading what a run registered.
    fn reread(path: &Path) -> pbfhogg_devkit::Config {
        pbfhogg_devkit::Config::load(path, None).unwrap()
    }

    /// A first `cat` promotion of `file` as snapshot `snapshot` of dataset
    /// `tiny` on host `h`; tests override the fields they exercise.
    fn request<'a>(config: &'a Registry, file: &'a Path, snapshot: &'a str) -> Request<'a> {
        Request {
            config,
            host: "h",
            dataset: "tiny",
            file,
            snapshot,
            replace: false,
            producer: Producer::Cat,
            strip_indexdata: false,
        }
    }

    #[test]
    fn promotion_replaces_whole_snapshot_without_destroying_shared_files() {
        let scratch = pbfhogg_test_scratch::scratch();
        let root = scratch.path();
        let path = root.join("brokkr.toml");
        std::fs::write(
            &path,
            "[h]\ndata = 'data'\n[h.datasets.tiny.pbf.raw]\nfile = 'base'\n",
        )
        .unwrap();
        let input = root.join("output.osm.pbf");
        std::fs::write(&input, b"locally generated producer output").unwrap();
        let config = registry(&path);
        run(&request(&config, &input, "20261113")).unwrap();
        drop(config);
        let old_config = std::fs::read(&path).unwrap();
        let config = registry(&path);
        assert!(
            run(&request(&config, &input, "20261113"))
                .unwrap_err()
                .contains("already registered")
        );
        assert_eq!(old_config, std::fs::read(&path).unwrap());
        let before = config.dataset("h", "tiny").unwrap().unwrap();
        let old = &before.snapshots["20261113"].pbf["indexed"];
        assert_eq!(
            before.snapshots["20261113"].download_date.as_deref(),
            Some("2026-11-13")
        );
        assert_eq!(old.xxhash.as_ref().unwrap(), &file_digest(&input).unwrap());
        let mut edit = config.edit_dataset("h", "tiny").unwrap();
        edit.set_snapshot_osc("20261113", 4, old).unwrap();
        edit.commit().unwrap();
        drop(config);
        for (producer, strip_indexdata) in [(Producer::Repack, false), (Producer::Degrade, true)] {
            let config = registry(&path);
            run(&Request {
                replace: true,
                producer,
                strip_indexdata,
                ..request(&config, &input, "20261113")
            })
            .unwrap();
        }
        let after = reread(&path).dataset("h", "tiny").unwrap().unwrap();
        let snap = &after.snapshots["20261113"];
        assert!(snap.osc.is_empty());
        assert_eq!(
            snap.pbf.keys().map(String::as_str).collect::<Vec<_>>(),
            ["raw"]
        );
        assert!(root.join("data").join(&old.file).exists());
        assert_eq!(
            std::fs::read(&input).unwrap(),
            b"locally generated producer output"
        );
        assert_eq!(before.primary, after.primary);
    }

    #[test]
    fn failed_registry_commit_keeps_old_bytes_and_retry_reuses_publication() {
        let scratch = pbfhogg_test_scratch::scratch();
        let root = scratch.path();
        let path = root.join("brokkr.toml");
        std::fs::write(&path, "[h]\ndata = 'data'\n[h.datasets.tiny]\n").unwrap();
        let input = root.join("output.osm.pbf");
        std::fs::write(&input, b"first output").unwrap();
        let config = registry(&path);
        run(&Request {
            producer: Producer::Repack,
            ..request(&config, &input, "named")
        })
        .unwrap();
        drop(config);
        fn replace<'a>(config: &'a Registry, input: &'a Path) -> Request<'a> {
            Request {
                replace: true,
                producer: Producer::Repack,
                ..request(config, input, "named")
            }
        }
        let config = registry(&path);
        let old =
            config.dataset("h", "tiny").unwrap().unwrap().snapshots["named"].pbf["indexed"].clone();
        let before = std::fs::read(&path).unwrap();
        std::fs::write(&input, b"second output").unwrap();
        // Force the writer's staging open to fail after PBF publication.
        let blocked = root.join(".brokkr.toml.tmp");
        std::fs::create_dir(&blocked).unwrap();
        pbfhogg_test_scratch::refused(
            run(&replace(&config, &input)),
            "already exists; refusing to overwrite it",
        );
        drop(config);
        assert_eq!(std::fs::read(&path).unwrap(), before);
        assert_eq!(
            file_digest(&root.join("data").join(&old.file)).unwrap(),
            old.xxhash.unwrap()
        );
        let published = root.join("data").join(format!(
            "tiny-named-indexed-{}.osm.pbf",
            file_digest(&input).unwrap()
        ));
        assert!(published.exists());
        std::fs::remove_dir(blocked).unwrap();
        run(&replace(&registry(&path), &input)).unwrap();
        let after = reread(&path).dataset("h", "tiny").unwrap().unwrap();
        assert_eq!(
            after.snapshots["named"].pbf["indexed"]
                .xxhash
                .as_ref()
                .unwrap(),
            &file_digest(&input).unwrap()
        );
    }

    #[test]
    fn staging_recovery_protects_input_and_registered_aliases() {
        let scratch = pbfhogg_test_scratch::scratch();
        let root = scratch.path();
        let dir = root.join("data");
        std::fs::create_dir(&dir).unwrap();
        let path = root.join("brokkr.toml");
        std::fs::write(&path, "[h]\ndata = 'data'\n[h.datasets.tiny]\n").unwrap();
        let input = root.join("output.osm.pbf");
        std::fs::write(&input, b"generated").unwrap();
        let digest = file_digest(&input).unwrap();
        let dest = dir.join(format!("tiny-named-indexed-{digest}.osm.pbf"));
        let staged = layout::partial("tiny", &dest);
        std::fs::rename(&input, &staged).unwrap();
        let config = registry(&path);
        assert!(
            run(&Request {
                producer: Producer::Degrade,
                ..request(&config, &staged, "named")
            })
            .unwrap_err()
            .contains("staging name")
        );
        assert_eq!(std::fs::read(&staged).unwrap(), b"generated");
        std::fs::rename(&staged, &input).unwrap();
        // A separate dataset references staging through a symlink alias.
        std::os::unix::fs::symlink(&staged, dir.join("alias")).unwrap();
        let mut edit = config.edit_dataset("h", "other").unwrap();
        edit.set_pbf(
            "raw",
            &FileEntry {
                file: "alias".into(),
                xxhash: None,
                seq: None,
            },
        )
        .unwrap();
        edit.commit().unwrap();
        drop(config);
        let config = registry(&path);
        let req = Request {
            producer: Producer::Degrade,
            ..request(&config, &input, "named")
        };
        // Resolving the alias looks up the staging entry, so the staging
        // name is protected whether or not a file sits there yet.
        assert!(run(&req).unwrap_err().contains("already registered"));
        std::fs::write(&staged, b"registered bytes").unwrap();
        assert!(run(&req).unwrap_err().contains("already registered"));
        assert_eq!(std::fs::read(&staged).unwrap(), b"registered bytes");
        assert!(!dest.exists());
    }

    #[test]
    fn polygons_and_dangling_aliases_of_the_final_name_are_protected() {
        let scratch = pbfhogg_test_scratch::scratch();
        let root = scratch.path();
        let dir = root.join("data");
        std::fs::create_dir(&dir).unwrap();
        let input = root.join("output.osm.pbf");
        std::fs::write(&input, b"generated").unwrap();
        let digest = file_digest(&input).unwrap();
        let dest = dir.join(format!("tiny-named-indexed-{digest}.osm.pbf"));
        let staged = layout::partial("tiny", &dest);
        let path = root.join("brokkr.toml");
        // A polygon registered at the staging name is never unlinked.
        std::fs::write(&staged, b"polygon").unwrap();
        let text = format!(
            "[h]\ndata = 'data'\n[h.datasets.tiny]\n[h.datasets.other.polygon.p]\nfile = {:?}\n",
            staged.file_name().unwrap().to_str().unwrap()
        );
        std::fs::write(&path, &text).unwrap();
        let config = registry(&path);
        assert!(
            run(&request(&config, &input, "named"))
                .unwrap_err()
                .contains("staging name")
        );
        drop(config);
        assert_eq!(std::fs::read(&staged).unwrap(), b"polygon");
        std::fs::remove_file(&staged).unwrap();
        // A registration through a dangling alias of the absent final name
        // is never filled.
        std::os::unix::fs::symlink(&dest, dir.join("alias")).unwrap();
        let text =
            "[h]\ndata = 'data'\n[h.datasets.tiny]\n[h.datasets.other.pmtiles.t]\nfile = 'alias'\n";
        std::fs::write(&path, text).unwrap();
        let config = registry(&path);
        let err = run(&request(&config, &input, "named")).unwrap_err();
        assert!(err.contains("publication name"), "{err}");
        pbfhogg_test_scratch::refused(dest.symlink_metadata(), "No such file or directory");
        assert_eq!(std::fs::read_to_string(&path).unwrap(), text);
    }

    /// The lock name is never filled for a registration or the promoted
    /// input, and a symlink, FIFO or hard link at it is not a lock.
    #[test]
    fn the_lock_name_refuses_what_it_does_not_own() {
        use std::os::unix::fs::symlink;
        let scratch = pbfhogg_test_scratch::scratch();
        let root = scratch.path();
        let dir = root.join("data");
        std::fs::create_dir_all(&dir).unwrap();
        let path = root.join("brokkr.toml");
        let lock = dir.join(".tiny.download.lock");
        let elsewhere = root.join("elsewhere");
        let base = "[h]\ndata = 'data'\n[h.datasets.tiny]\norigin = 'local'\n";
        let load = |text: &str| {
            std::fs::write(&path, text).unwrap();
            registry(&path)
        };

        // A registration naming the lock, directly or through a dangling
        // symlink, or a promotion input that does: nothing is created.
        let direct = load(&format!(
            "{base}[h.datasets.other.pmtiles.t]\nfile = '.tiny.download.lock'\n"
        ));
        let err = DatasetLock::acquire(&direct, &dir, "tiny", &[])
            .err()
            .unwrap();
        assert!(err.contains("dataset lock name"), "{err}");
        drop(direct);
        symlink(&lock, dir.join("alias")).unwrap();
        let aliased = load(&format!(
            "{base}[h.datasets.other.pmtiles.t]\nfile = 'alias'\n"
        ));
        pbfhogg_test_scratch::refused(
            DatasetLock::acquire(&aliased, &dir, "tiny", &[]),
            "passes through it; it is already registered",
        );
        drop(aliased);
        let plain = load(base);
        pbfhogg_test_scratch::refused(
            DatasetLock::acquire(&plain, &dir, "tiny", &[&dir.join("alias")]),
            "passes through it; move it elsewhere first",
        );
        pbfhogg_test_scratch::refused(lock.symlink_metadata(), "No such file or directory");

        // A symlink at the lock name, live or dangling, is not followed.
        symlink(&elsewhere, &lock).unwrap();
        let err = DatasetLock::acquire(&plain, &dir, "tiny", &[])
            .err()
            .unwrap();
        assert!(err.contains("symlink"), "{err}");
        pbfhogg_test_scratch::refused(elsewhere.symlink_metadata(), "No such file or directory");
        std::fs::write(&elsewhere, b"x").unwrap();
        pbfhogg_test_scratch::refused(
            DatasetLock::acquire(&plain, &dir, "tiny", &[]),
            "is a symlink, not a lock file",
        );
        std::fs::remove_file(&lock).unwrap();

        // A hard link shares another file's inode.
        std::fs::hard_link(&elsewhere, &lock).unwrap();
        let err = DatasetLock::acquire(&plain, &dir, "tiny", &[])
            .err()
            .unwrap();
        assert!(err.contains("single link"), "{err}");
        std::fs::remove_file(&lock).unwrap();

        // A FIFO with no writer refuses at once.
        let c_path = std::ffi::CString::new(lock.as_os_str().as_encoded_bytes()).unwrap();
        // SAFETY: a valid NUL-terminated path and a scalar mode.
        assert_eq!(unsafe { libc::mkfifo(c_path.as_ptr(), 0o600) }, 0);
        let err = DatasetLock::acquire(&plain, &dir, "tiny", &[])
            .err()
            .unwrap();
        assert!(err.contains("regular file"), "{err}");
        std::fs::remove_file(&lock).unwrap();

        // An ordinary lock is created, then reused in place.
        drop(DatasetLock::acquire(&plain, &dir, "tiny", &[]).unwrap());
        assert!(DatasetLock::acquire(&plain, &dir, "tiny", &[]).is_ok());
        assert_eq!(std::fs::read(&elsewhere).unwrap(), b"x");
    }

    /// The veto sees every registration of the config, not only the
    /// selected host's: another host's file, a reserved `[program]` table's
    /// candidate, and a dataset-level `path` input, which as a directory owns
    /// every entry of its tree; a directory the run would create is vetoed
    /// before it exists.
    #[test]
    fn every_host_and_every_input_tree_is_protected() {
        let scratch = pbfhogg_test_scratch::scratch();
        let root = std::fs::canonicalize(scratch.path()).unwrap();
        let dir = root.join("data");
        std::fs::create_dir_all(&dir).unwrap();
        let path = root.join("brokkr.toml");
        let lock = dir.join(".tiny.download.lock");
        let base = "[h]\ndata = 'data'\n[h.datasets.tiny]\norigin = 'local'\n";
        let load = |extra: &str| {
            std::fs::write(&path, format!("{base}{extra}")).unwrap();
            registry(&path)
        };
        let shown = lock.display();

        let other = load(&format!(
            "[g]\ndata = 'gdata'\n[g.datasets.x.pbf.raw]\nfile = '{shown}'\n"
        ));
        pbfhogg_test_scratch::refused(
            DatasetLock::acquire(&other, &dir, "tiny", &[]),
            "registered by 'x' of host 'g' passes through it",
        );
        drop(other);
        let legacy = load(&format!("[program.datasets.x.pbf.raw]\nfile = '{shown}'\n"));
        pbfhogg_test_scratch::refused(
            DatasetLock::acquire(&legacy, &dir, "tiny", &[]),
            "reserved top-level [program] table",
        );
        drop(legacy);
        let tree = load("[g]\ndata = 'gdata'\n[g.datasets.t]\npath = 'data'\n");
        pbfhogg_test_scratch::refused(
            DatasetLock::acquire(&tree, &dir, "tiny", &[]),
            "registered by 't' of host 'g' is a directory containing it",
        );
        pbfhogg_test_scratch::refused(lock.symlink_metadata(), "No such file or directory");
        drop(tree);

        // The selected host's own dataset-level input counts as well, and a
        // missing directory the run would create inside or at it is vetoed
        // before it is made.
        let deep = dir.join("new/sub");
        let absent = load("[h.datasets.p]\npath = 'data/new'\n");
        pbfhogg_test_scratch::refused(
            DatasetLock::acquire(&absent, &deep, "tiny", &[]),
            "is a directory this run would create, but the input",
        );
        pbfhogg_test_scratch::refused(
            dir.join("new").symlink_metadata(),
            "No such file or directory",
        );
        drop(absent);

        // A file input outside the run's names leaves it alone.
        let clear = load("[g]\ndata = 'gdata'\n[g.datasets.t]\npath = 'pin.txt'\n");
        drop(DatasetLock::acquire(&clear, &deep, "tiny", &[]).unwrap());
        assert!(deep.join(".tiny.download.lock").is_file());
    }

    #[test]
    fn refusals_preserve_registry_and_input() {
        let scratch = pbfhogg_test_scratch::scratch();
        let root = scratch.path();
        let path = root.join("brokkr.toml");
        let text = "[h]\ndata = 'data'\n[h.datasets.tiny]\norigin = 'local'\n";
        std::fs::write(&path, text).unwrap();
        let config = registry(&path);
        let input = root.join("output.osm.pbf");
        std::fs::write(&input, b"generated").unwrap();
        let mut req = Request {
            config: &config,
            host: "h",
            dataset: "tiny",
            file: &input,
            snapshot: "base",
            replace: false,
            producer: Producer::Cat,
            strip_indexdata: false,
        };
        for snap in ["base", "../escape", "", "bad.key"] {
            req.snapshot = snap;
            pbfhogg_test_scratch::refused(run(&req), "snapshot 'base' is reserved");
        }
        req.snapshot = "ok";
        req.strip_indexdata = true;
        pbfhogg_test_scratch::refused(
            run(&req),
            "--strip-indexdata is only valid with --producer degrade",
        );
        req.strip_indexdata = false;
        req.dataset = "missing";
        pbfhogg_test_scratch::refused(run(&req), "dataset 'missing' is not registered");
        req.dataset = "tiny";
        let dir = root.join("data");
        // The refusals above came before the data directory was created.
        assert!(!dir.exists());
        std::fs::create_dir(&dir).unwrap();
        let lock = DatasetLock::acquire(&config, &dir, "tiny", &[]).unwrap();
        assert!(run(&req).unwrap_err().contains("held"));
        drop(lock);
        let digest = file_digest(&input).unwrap();
        let dest = dir.join(format!("tiny-ok-indexed-{digest}.osm.pbf"));
        std::os::unix::fs::symlink(&input, &dest).unwrap();
        pbfhogg_test_scratch::refused(run(&req), "already exists with different bytes or type");
        std::fs::remove_file(&dest).unwrap();
        std::fs::write(&dest, b"wrong bytes").unwrap();
        pbfhogg_test_scratch::refused(run(&req), "already exists with different bytes or type");
        std::fs::remove_file(&dest).unwrap();
        std::fs::write(&input, b"").unwrap();
        pbfhogg_test_scratch::refused(
            run(&req),
            "promotion requires a nonempty regular output file",
        );
        assert_eq!(std::fs::read_to_string(path).unwrap(), text);
    }

    #[test]
    fn a_fifo_swapped_in_after_hashing_refuses_without_opening_it() {
        let scratch = pbfhogg_test_scratch::scratch();
        let root = scratch.path();
        let path = root.join("brokkr.toml");
        std::fs::write(
            &path,
            "[h]\ndata = 'data'\n[h.datasets.tiny]\norigin = 'local'\n",
        )
        .unwrap();
        let config = registry(&path);
        let dir = root.join("data");
        std::fs::create_dir_all(&dir).unwrap();
        let input = root.join("output.osm.pbf");
        std::fs::write(&input, b"generated").unwrap();
        let req = Request {
            config: &config,
            host: "h",
            dataset: "tiny",
            file: &input,
            snapshot: "ok",
            replace: false,
            producer: Producer::Cat,
            strip_indexdata: false,
        };
        let mut held = open_regular(&input).unwrap();
        let (digest, _) = digest_open(&mut held, &input).unwrap();
        // Replace the name with a FIFO that has no writer: a by-name open
        // of it would block forever.
        let fifo = root.join("fifo");
        let c_path = std::ffi::CString::new(fifo.as_os_str().as_encoded_bytes()).unwrap();
        // SAFETY: a valid NUL-terminated path and a scalar mode.
        assert_eq!(unsafe { libc::mkfifo(c_path.as_ptr(), 0o600) }, 0);
        std::fs::rename(&fifo, &input).unwrap();
        let dest = dir.join(format!("tiny-ok-indexed-{digest}.osm.pbf"));
        let err = publish_output(&req, &mut held, &dest, &digest).unwrap_err();
        assert!(err.contains("changed while it was hashed"), "{err}");
        assert!(!dest.exists());
    }
}
