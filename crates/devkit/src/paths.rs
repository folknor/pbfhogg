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

/// One directory entry: its parent directory's (device, inode) and its name.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DirEntry {
    parent: (u64, u64),
    name: OsString,
}

impl DirEntry {
    /// The entry `path` names. Its parent directory must exist.
    pub fn of(path: &Path) -> Result<Self, Error> {
        let parent = path
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .unwrap_or_else(|| Path::new("."));
        let meta = std::fs::metadata(parent)
            .map_err(|e| Error::message(format!("{}: {e}", parent.display())))?;
        Ok(Self {
            parent: (meta.dev(), meta.ino()),
            name: path.file_name().unwrap_or_default().to_owned(),
        })
    }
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
