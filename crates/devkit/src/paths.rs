//! Whether resolving a path looks up a given directory entry.
//!
//! The question every writer of a name next to registered files asks before
//! it creates, fills, replaces or unlinks that name: would resolving some
//! protected path (a registration, a config file, an operation input) look up
//! the very directory entry the operation changes? Not whether the two paths
//! end at the same file: a registration can traverse the name as a symlinked
//! directory or reach it through a dangling symlink, and an unused symlink at
//! the name that points at a registered file is harmless to replace.
//! Directories are compared by device and inode, so a bind-mounted alias is
//! seen through. Names compare bytewise, so the guarantee holds on
//! case-sensitive directories only; `..` is popped lexically, which can
//! over-refuse but never under-refuse.

use std::collections::VecDeque;
use std::ffi::OsString;
use std::os::unix::fs::MetadataExt as _;
use std::path::{Component, Path, PathBuf};

use crate::Error;

/// One directory entry: its parent directory's (device, inode), the
/// (device, inode) of every directory on that parent's canonical ancestry
/// (the parent first, `/` last), and its name.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DirEntry {
    parent: (u64, u64),
    ancestry: Vec<(u64, u64)>,
    name: OsString,
}

impl DirEntry {
    /// The entry `path` names. Its parent directory must exist.
    pub fn of(path: &Path) -> Result<Self, Error> {
        let parent = path
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .unwrap_or_else(|| Path::new("."));
        let at = |e: std::io::Error, p: &Path| Error::message(format!("{}: {e}", p.display()));
        // The kernel resolves `link/..` after following `link`, and so does
        // canonicalize; the parent's identity comes from the same path.
        let canonical = std::fs::canonicalize(parent).map_err(|e| at(e, parent))?;
        let mut ancestry = Vec::new();
        for dir in canonical.ancestors() {
            let meta = std::fs::metadata(dir).map_err(|e| at(e, dir))?;
            ancestry.push((meta.dev(), meta.ino()));
        }
        let parent = ancestry.first().copied().ok_or_else(|| {
            Error::message(format!("{}: no parent directory", canonical.display()))
        })?;
        Ok(Self {
            parent,
            ancestry,
            name: path.file_name().unwrap_or_default().to_owned(),
        })
    }

    /// Whether the directory with identity `dir` is the entry's parent or
    /// one of its ancestors.
    pub(crate) fn within(&self, dir: (u64, u64)) -> bool {
        self.ancestry.contains(&dir)
    }
}

/// Whether `path`, when it resolves to a directory, contains `entry`: that
/// directory is the entry's parent or one of its ancestors. A registered
/// input that may be a directory tree owns every entry inside it, so
/// creating, filling, replacing or unlinking one changes that input. An
/// absent path, or one that resolves to a non-directory, contains nothing.
/// Containment is decided by directory identity along the entry's canonical
/// ancestry, so a symlinked or bind-mounted alias of the tree root is seen
/// through; an alias that enters the tree below its root (a bind mount of an
/// interior directory exposed elsewhere) is not.
pub(crate) fn contains(path: &Path, entry: &DirEntry) -> Result<bool, Error> {
    match std::fs::metadata(path) {
        Ok(m) if m.is_dir() => Ok(entry.within((m.dev(), m.ino()))),
        Ok(_) => Ok(false),
        Err(e) if ends_lookup(&e) => Ok(false),
        Err(e) => Err(Error::message(format!("{}: {e}", path.display()))),
    }
}

/// A lookup error that means the path names nothing, so it can use no entry
/// beyond the point the lookup stopped.
fn ends_lookup(e: &std::io::Error) -> bool {
    matches!(
        e.kind(),
        std::io::ErrorKind::NotFound | std::io::ErrorKind::NotADirectory
    )
}

/// Whether resolving `path` looks up `entry`. Symlinks are expanded in
/// place, as the kernel would.
pub fn resolves_through(path: &Path, entry: &DirEntry) -> Result<bool, Error> {
    let at = |e: &dyn std::fmt::Display, p: &Path| Error::message(format!("{}: {e}", p.display()));
    let absolute = std::path::absolute(path).map_err(|e| at(&e, path))?;
    let mut pending: VecDeque<OsString> = components(&absolute);
    let mut cur = PathBuf::from("/");
    let mut hops = 0;
    while let Some(comp) = pending.pop_front() {
        if comp == "/" {
            cur = PathBuf::from("/");
            continue;
        }
        if comp == "." {
            continue;
        }
        if comp == ".." {
            cur.pop();
            continue;
        }
        if comp == entry.name
            && std::fs::metadata(&cur).is_ok_and(|m| (m.dev(), m.ino()) == entry.parent)
        {
            return Ok(true);
        }
        let candidate = cur.join(&comp);
        match std::fs::symlink_metadata(&candidate) {
            Ok(m) if m.file_type().is_symlink() => {
                hops += 1;
                if hops > SYMLINK_HOPS {
                    return Err(Error::message(format!(
                        "{}: too many levels of symbolic links",
                        path.display()
                    )));
                }
                let target = std::fs::read_link(&candidate).map_err(|e| at(&e, &candidate))?;
                for c in components(&target).into_iter().rev() {
                    pending.push_front(c);
                }
            }
            Ok(_) => cur = candidate,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => cur = candidate,
            // A component that is not a directory ends the kernel's lookup:
            // nothing past it is looked up.
            Err(e) if ends_lookup(&e) => return Ok(false),
            Err(e) => return Err(at(&e, &candidate)),
        }
    }
    Ok(false)
}

/// Linux's limit on symlinks followed in one resolution (`MAXSYMLINKS`).
const SYMLINK_HOPS: usize = 40;

fn components(path: &Path) -> VecDeque<OsString> {
    path.components()
        .map(|c| match c {
            Component::RootDir | Component::Prefix(_) => OsString::from("/"),
            Component::CurDir => OsString::from("."),
            Component::ParentDir => OsString::from(".."),
            Component::Normal(n) => n.to_owned(),
        })
        .collect()
}
