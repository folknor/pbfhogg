//! The registry lock: the config graph a registry edit decides from is the
//! graph it writes.
//!
//! [`Config::lock_registry`] turns a loaded config into a [`Registry`]. It
//! takes an exclusive, nonblocking `flock` on a sibling lock file beside
//! every source of the composed config (`.NAME.registry.lock`; the project's
//! own file and each include), in path order, then loads the config again
//! from the same inputs and refuses unless the project root and every
//! source (canonical path and bytes) are what was loaded. From then on the
//! caller's decisions rest on a config no cooperating writer can change:
//! every sibling invocation of the tool needs the same locks and fails fast
//! on them. Projects that share an include contend on its lock. A hand
//! edit does not take the lock; it is caught by the revalidation each
//! transaction and each commit repeats (the commit's comes after its staged
//! bytes are synced, just before the rename), except in the moment between
//! that last check and the rename, which no lock an editor ignores closes.
//!
//! Lock files are never renamed, unlinked or written. Each is opened without
//! following a symlink and without waiting, must be a regular file with a
//! single link, and is refused when its creation would fill or break a name
//! the registry protects: a registration of any host of the config (a file,
//! or a dataset-level input with every entry of its tree), or another source. Its directory must be writable, even for an include the
//! transaction never edits. A lock directory moved aside and replaced is
//! seen: each revalidation checks every held lock against its live name.
//! The user config layer is neither locked nor written; it may hold no host
//! or dataset key.

use std::fs::File;
use std::os::fd::AsRawFd as _;
use std::os::unix::fs::{MetadataExt as _, OpenOptionsExt as _};
use std::path::{Path, PathBuf};

use crate::compose::Opening;
use crate::paths::{DirEntry, contains, resolves_through};
use crate::registry::{Kind, Registration};
use crate::{Config, Error};

/// A config whose registry is locked for writing. Reads go through
/// `Deref<Target = Config>`; [`Registry::edit_dataset`] opens the one
/// transaction it may commit.
#[derive(Debug)]
pub struct Registry {
    config: Config,
    locks: Vec<Held>,
    /// Operation inputs no sidecar of the registry may fill or break.
    protect: Vec<PathBuf>,
    committed: std::cell::Cell<bool>,
}

#[derive(Debug)]
struct Held {
    file: File,
    path: PathBuf,
}

impl std::ops::Deref for Registry {
    type Target = Config;
    fn deref(&self) -> &Config {
        &self.config
    }
}

impl Config {
    /// Lock this config's registry. Refuses when another invocation holds
    /// any of the locks, or when the config on disk is no longer the one
    /// loaded.
    pub fn lock_registry(self) -> Result<Registry, Error> {
        self.lock_registry_protecting(&[])
    }

    /// [`Config::lock_registry`], also protecting the paths in `protect` (an
    /// operation's input) for as long as the registry lives: no registry
    /// lock or staging name is created where resolving one of them passes.
    pub fn lock_registry_protecting(self, protect: &[&Path]) -> Result<Registry, Error> {
        let mut paths: Vec<PathBuf> = self
            .sources
            .iter()
            .map(|s| lock_path(&s.path))
            .collect::<Result<_, _>>()?;
        paths.sort();
        let mut registry = Registry {
            config: self,
            locks: Vec::new(),
            protect: protect.iter().map(|p| p.to_path_buf()).collect(),
            committed: std::cell::Cell::new(false),
        };
        for path in paths {
            registry.refuse_protected(&path, "registry lock name")?;
            let file = open_lock(&path)?;
            registry.locks.push(Held { file, path });
        }
        registry.revalidate()?;
        Ok(registry)
    }
}

impl Registry {
    /// Every name this registry reserves: its sources (canonical, and as
    /// they were reached, which may pass through symlinks), their lock files,
    /// the staging names their replacement would use, and the user config
    /// layer's path (read, never locked or written). A writer of dataset
    /// files refuses to create, fill or unlink any of them.
    pub fn reserved_paths(&self) -> Result<Vec<PathBuf>, Error> {
        let mut out = Vec::new();
        for source in &self.config.sources {
            out.push(source.path.clone());
            out.push(source.reached.clone());
            out.push(lock_path(&source.path)?);
            out.push(crate::registry::staging_path(&source.path)?);
        }
        out.extend(self.config.inputs.user_file.clone());
        Ok(out)
    }

    /// Refuse when resolving `path` would pass through a name this registry
    /// reserves (`role` names `path` in the refusal).
    pub fn refuse_reserved(&self, path: &Path, role: &str) -> Result<(), Error> {
        for reserved in self.reserved_paths()? {
            let Ok(entry) = DirEntry::of(&reserved) else {
                continue;
            };
            if resolves_through(path, &entry)? {
                return Err(Error::message(format!(
                    "{} is a {role}, but resolving it passes through {}, which the \
                     dataset registry reserves",
                    path.display(),
                    reserved.display()
                )));
            }
        }
        Ok(())
    }

    /// Refuse when creating `target` would fill or break a file registered
    /// by any host of the config, a config file (canonical or as reached),
    /// the user config, or a protected input.
    pub(crate) fn refuse_protected(&self, target: &Path, role: &str) -> Result<(), Error> {
        let entry = DirEntry::of(target)?;
        let sources = self
            .config
            .sources
            .iter()
            .flat_map(|s| [s.path.as_path(), s.reached.as_path()]);
        let others = self
            .config
            .inputs
            .user_file
            .iter()
            .chain(&self.protect)
            .map(PathBuf::as_path);
        for path in sources.chain(others) {
            if resolves_through(path, &entry)? {
                return Err(Error::message(format!(
                    "{} is the {role}, but resolving {} passes through it",
                    target.display(),
                    path.display()
                )));
            }
        }
        self.refuse_registered(target, role)
    }

    /// Refuse when creating, filling, replacing or unlinking the directory
    /// entry `target` would change a registration of any host of the config
    /// or a candidate of a reserved top-level table (see
    /// `Config::registrations`): resolving the registration looks the entry
    /// up, whether it names it, traverses it as a symlinked directory or
    /// reaches it through a symlink, dangling or not; or the registration is
    /// a dataset-level `path` resolving to a directory that contains the
    /// entry. `role` names the entry in the refusal.
    pub fn refuse_registered(&self, target: &Path, role: &str) -> Result<(), Error> {
        let entry = DirEntry::of(target)?;
        for reg in self.config.registrations()? {
            let hit = |reg: &Registration| -> Result<Option<&str>, Error> {
                Ok(if resolves_through(&reg.path, &entry)? {
                    Some("passes through it")
                } else if reg.kind == Kind::Input && contains(&reg.path, &entry)? {
                    Some("is a directory containing it")
                } else {
                    None
                })
            };
            let used = match hit(&reg) {
                Ok(used) => used,
                // An inferred candidate that cannot be resolved counts as no
                // match rather than failing an unrelated operation.
                Err(_) if reg.best_effort => None,
                Err(e) => {
                    return Err(Error::message(format!(
                        "resolving {} registered by {}: {e}",
                        reg.path.display(),
                        reg.owner
                    )));
                }
            };
            if let Some(how) = used {
                let what = match reg.kind {
                    Kind::File => "resolving",
                    Kind::Input => "the input",
                };
                return Err(Error::message(format!(
                    "{} is the {role}, but {what} {} registered by {} {how}; it is already \
                     registered",
                    target.display(),
                    reg.path.display(),
                    reg.owner
                )));
            }
        }
        Ok(())
    }

    /// Refuse to replace the config file `path` with an edited copy when a
    /// registration or a protected input resolves through it. Its own
    /// sources are the registry's to rewrite, so they are not checked here.
    pub(crate) fn refuse_replacing_config(&self, path: &Path) -> Result<(), Error> {
        let entry = DirEntry::of(path)?;
        for input in &self.protect {
            if resolves_through(input, &entry)? {
                return Err(Error::message(format!(
                    "{} is the registry config file, but resolving {} passes through it",
                    path.display(),
                    input.display()
                )));
            }
        }
        self.refuse_registered(path, "registry config file")
    }

    /// Prove the locks are still the live names and the config on disk is
    /// still the one locked.
    pub(crate) fn revalidate(&self) -> Result<(), Error> {
        for held in &self.locks {
            // The names are already there; this sees a link made since.
            self.refuse_protected(&held.path, "registry lock name")?;
            let at = |e: std::io::Error| Error::message(format!("{}: {e}", held.path.display()));
            let mine = held.file.metadata().map_err(at)?;
            let live = std::fs::symlink_metadata(&held.path).map_err(at)?;
            if (mine.dev(), mine.ino()) != (live.dev(), live.ino()) {
                return Err(Error::message(format!(
                    "{}: the registry lock was replaced while held; rerun",
                    held.path.display()
                )));
            }
        }
        let fresh = self.config.reload(Opening::Regular)?;
        let same = |a: &crate::compose::Source, b: &crate::compose::Source| {
            a.path == b.path && a.reached == b.reached && a.text == b.text
        };
        if fresh.root != self.config.root
            || fresh.sources.len() != self.config.sources.len()
            || !fresh
                .sources
                .iter()
                .zip(&self.config.sources)
                .all(|(a, b)| same(a, b))
        {
            return Err(Error::message(
                "the config changed since it was loaded; rerun the command",
            ));
        }
        Ok(())
    }

    /// Revalidate before a transaction opens or commits. A registry commits
    /// one edit: after it the config this handle reads is no longer the one
    /// on disk, so no further transaction opens.
    pub(crate) fn authorize(&self) -> Result<(), Error> {
        if self.committed.get() {
            return Err(Error::message(
                "this registry lock has already committed an edit; lock it again",
            ));
        }
        self.revalidate()
    }

    /// Record that a commit replaced a config file.
    pub(crate) fn spend(&self) {
        self.committed.set(true);
    }
}

fn lock_path(source: &Path) -> Result<PathBuf, Error> {
    let name = source
        .file_name()
        .ok_or_else(|| Error::message(format!("{}: no file name", source.display())))?;
    let mut lock = std::ffi::OsString::from(".");
    lock.push(name);
    lock.push(".registry.lock");
    Ok(source.with_file_name(lock))
}

fn open_lock(path: &Path) -> Result<File, Error> {
    let at = |e: std::io::Error| Error::message(format!("{}: {e}", path.display()));
    let file = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(path)
        .map_err(|e| match e.raw_os_error() {
            Some(libc::ELOOP) => Error::message(format!(
                "{} is a symlink, not a registry lock; remove it once no dataset tool \
                 runs on this config, and retry",
                path.display()
            )),
            _ => at(e),
        })?;
    let meta = file.metadata().map_err(at)?;
    if !meta.is_file() || meta.nlink() != 1 {
        return Err(Error::message(format!(
            "{} is not a regular file with a single link, so it cannot be a registry \
             lock; remove it once no dataset tool runs on this config, and retry",
            path.display()
        )));
    }
    // SAFETY: flock on a live descriptor this function owns, scalar flags.
    if unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) } == -1 {
        let e = std::io::Error::last_os_error();
        if e.raw_os_error() == Some(libc::EWOULDBLOCK) {
            return Err(Error::message(format!(
                "{} is held: another dataset tool is editing this config's registry",
                path.display()
            )));
        }
        return Err(at(e));
    }
    Ok(file)
}
