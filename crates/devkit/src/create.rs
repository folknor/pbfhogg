//! Creating a directory and its missing ancestors without filling a name the
//! registry protects.
//!
//! Creating a directory changes nothing an existing resolution looks up: a
//! lookup that passed through the absent name failed there before and may
//! now continue. What it can break is a protected path whose resolution, once
//! every planned directory exists, ends at one of them (a registered name
//! filled with a directory), and a registered input tree the new entry lands
//! in. Both are decided before the first `mkdir`, over the whole plan: the
//! plan and the protected resolutions are walked against the real
//! filesystem with the planned directories overlaid, so a `..` or a symlink
//! that only reaches somewhere once an earlier directory exists is seen as
//! the kernel will see it, and a component neither present nor planned stops
//! a lookup as it would.

use std::collections::VecDeque;
use std::ffi::OsString;
use std::os::unix::fs::MetadataExt as _;
use std::path::{Component, Path, PathBuf};

use crate::paths::DirEntry;
use crate::registry::Kind;
use crate::{Error, Registry};

/// A directory in the overlaid view: an existing one, or a planned one by
/// its index in the plan.
#[derive(Debug, Clone)]
enum Node {
    Real { id: (u64, u64), path: PathBuf },
    Planned(usize),
}

/// Where a lookup in the overlaid view ends: at a directory, or anywhere
/// else (a file, or a failed lookup), which no planned directory can be.
enum End {
    Dir(Node),
    Elsewhere,
}

/// Linux's limit on symlinks followed in one resolution (`MAXSYMLINKS`).
const SYMLINK_HOPS: usize = 40;

#[derive(Default)]
struct Overlay {
    /// Planned directories in creation order: (parent, name).
    planned: Vec<(Node, OsString)>,
}

fn at(e: &dyn std::fmt::Display, p: &Path) -> Error {
    Error::message(format!("{}: {e}", p.display()))
}

fn real(path: PathBuf) -> Result<Node, Error> {
    let meta = std::fs::metadata(&path).map_err(|e| at(&e, &path))?;
    Ok(Node::Real {
        id: (meta.dev(), meta.ino()),
        path,
    })
}

fn same(a: &Node, b: &Node) -> bool {
    match (a, b) {
        (Node::Real { id: x, .. }, Node::Real { id: y, .. }) => x == y,
        (Node::Planned(x), Node::Planned(y)) => x == y,
        _ => false,
    }
}

fn components(path: &Path) -> VecDeque<Component<'_>> {
    path.components().collect()
}

impl Overlay {
    fn path_of(&self, node: &Node) -> PathBuf {
        match node {
            Node::Real { path, .. } => path.clone(),
            Node::Planned(i) => {
                let (parent, name) = &self.planned[*i];
                self.path_of(parent).join(name)
            }
        }
    }

    fn planned_child(&self, parent: &Node, name: &OsString) -> Option<usize> {
        self.planned
            .iter()
            .position(|(p, n)| n == name && same(p, parent))
    }

    /// Walk `path` in the overlaid view. With `plan`, every absent name of
    /// `path` itself met in a directory is planned as a new directory and
    /// the walk continues into it; a non-directory on the way, or an absent
    /// name inside a symlink's target (a dangling symlink, which is never
    /// repaired), is an error. Without, the walk reports where the lookup
    /// would end once the plan exists.
    ///
    /// The walk keeps the route of directories it looked up, so `..` returns
    /// to the directory the current one was reached from, mount spelling
    /// included, as the kernel's does: a planned directory reached through a
    /// bind alias of its parent leaves through that alias.
    fn walk(&mut self, path: &Path, plan: bool) -> Result<End, Error> {
        let absolute = std::path::absolute(path).map_err(|e| at(&e, path))?;
        // (component, whether it came from a symlink's target)
        let mut pending: VecDeque<(OsString, bool)> = components(&absolute)
            .into_iter()
            .map(|c| (c.as_os_str().to_owned(), false))
            .collect();
        let root = real(PathBuf::from("/"))?;
        let mut route = vec![root.clone()];
        let mut hops = 0;
        while let Some((comp, from_link)) = pending.pop_front() {
            match Path::new(&comp).components().next() {
                Some(Component::RootDir | Component::Prefix(_)) => {
                    route = vec![root.clone()];
                    continue;
                }
                Some(Component::CurDir) | None => continue,
                Some(Component::ParentDir) => {
                    if route.len() > 1 {
                        route.pop();
                    }
                    continue;
                }
                Some(Component::Normal(_)) => {}
            }
            let cur = route.last().cloned().unwrap_or_else(|| root.clone());
            let absent = match &cur {
                Node::Planned(_) => true,
                Node::Real { path: dir, .. } => {
                    let candidate = dir.join(&comp);
                    match std::fs::symlink_metadata(&candidate) {
                        Ok(m) if m.file_type().is_symlink() => {
                            hops += 1;
                            if hops > SYMLINK_HOPS {
                                return Err(Error::message(format!(
                                    "{}: too many levels of symbolic links",
                                    path.display()
                                )));
                            }
                            let target =
                                std::fs::read_link(&candidate).map_err(|e| at(&e, &candidate))?;
                            for c in components(&target).into_iter().rev() {
                                pending.push_front((c.as_os_str().to_owned(), true));
                            }
                            continue;
                        }
                        Ok(m) if m.is_dir() => {
                            route.push(real(candidate)?);
                            continue;
                        }
                        Ok(_) if plan => {
                            return Err(Error::message(format!(
                                "{}: not a directory",
                                candidate.display()
                            )));
                        }
                        Ok(_) => return Ok(End::Elsewhere),
                        Err(e) if e.kind() == std::io::ErrorKind::NotFound => true,
                        Err(e) if !plan && e.kind() == std::io::ErrorKind::NotADirectory => {
                            return Ok(End::Elsewhere);
                        }
                        Err(e) => return Err(at(&e, &candidate)),
                    }
                }
            };
            if absent {
                if let Some(i) = self.planned_child(&cur, &comp) {
                    route.push(Node::Planned(i));
                } else if plan && from_link {
                    return Err(Error::message(format!(
                        "{}: a symlink on the way names a missing directory; it is never \
                         created through the link",
                        path.display()
                    )));
                } else if plan {
                    self.planned.push((cur, comp));
                    route.push(Node::Planned(self.planned.len() - 1));
                } else {
                    return Ok(End::Elsewhere);
                }
            }
        }
        Ok(End::Dir(route.pop().unwrap_or(root)))
    }
}

impl Registry {
    /// Create the directory `dir` and every missing ancestor, refusing
    /// before the first `mkdir` when, once they all exist, resolving a name
    /// the registry reserves, a path in `protect` or a registration of any
    /// host (`Config::registrations`) would end at one of them, or a
    /// dataset-level input tree would contain one. `..` and symlinks are
    /// followed as the kernel would after each earlier directory exists. An
    /// existing component must be a directory.
    pub fn create_dirs(&self, dir: &Path, protect: &[&Path]) -> Result<(), Error> {
        let mut overlay = Overlay::default();
        overlay.walk(dir, true)?;
        if overlay.planned.is_empty() {
            return Ok(());
        }
        let refuse = |planned: usize, what: String| {
            Error::message(format!(
                "{} is a directory this run would create, but {what}",
                overlay.path_of(&Node::Planned(planned)).display()
            ))
        };
        let mut view = Overlay {
            planned: overlay.planned.clone(),
        };
        // Entries the plan adds directly to an existing directory; any
        // deeper one lies inside one of them.
        let mut rooted = Vec::new();
        for (i, (parent, name)) in overlay.planned.iter().enumerate() {
            if let Node::Real { path, .. } = parent {
                rooted.push((i, DirEntry::of(&path.join(name))?));
            }
        }
        // Where `path` ends once the plan exists: at a planned directory, or
        // (for a tree) at an existing directory one of the plan's entries
        // lands in.
        let mut ends_planned = |path: &Path, tree: bool| -> Result<Option<(usize, &str)>, Error> {
            Ok(match view.walk(path, false)? {
                End::Dir(Node::Planned(i)) => Some((i, "ends at it")),
                End::Dir(Node::Real { id, .. }) if tree => rooted
                    .iter()
                    .find(|(_, entry)| entry.within(id))
                    .map(|(i, _)| (*i, "is a directory containing it")),
                _ => None,
            })
        };
        for path in self.reserved_paths()? {
            if let Some((i, _)) = ends_planned(&path, false)? {
                return Err(refuse(
                    i,
                    format!(
                        "resolving {} ends at it; the dataset registry reserves that name",
                        path.display()
                    ),
                ));
            }
        }
        for path in protect {
            if let Some((i, _)) = ends_planned(path, false)? {
                return Err(refuse(
                    i,
                    format!(
                        "resolving {} ends at it; move it elsewhere first",
                        path.display()
                    ),
                ));
            }
        }
        for reg in self.registrations()? {
            let found = match ends_planned(&reg.path, reg.kind == Kind::Input) {
                Ok(found) => found,
                Err(_) if reg.best_effort => None,
                Err(e) => {
                    return Err(Error::message(format!(
                        "resolving {} registered by {}: {e}",
                        reg.path.display(),
                        reg.owner
                    )));
                }
            };
            if let Some((i, how)) = found {
                let what = match reg.kind {
                    Kind::File => "resolving",
                    Kind::Input => "the input",
                };
                return Err(refuse(
                    i,
                    format!(
                        "{what} {} registered by {} {how}; it is already registered",
                        reg.path.display(),
                        reg.owner
                    ),
                ));
            }
        }
        overlay.make()
    }
}

impl Overlay {
    /// Create the planned directories, parents first.
    fn make(&self) -> Result<(), Error> {
        for i in 0..self.planned.len() {
            let path = self.path_of(&Node::Planned(i));
            match std::fs::create_dir(&path) {
                Err(e) if e.kind() != std::io::ErrorKind::AlreadyExists => {
                    return Err(at(&e, &path));
                }
                _ => {}
            }
            if !std::fs::metadata(&path).is_ok_and(|m| m.is_dir()) {
                return Err(Error::message(format!(
                    "{}: not a directory",
                    path.display()
                )));
            }
        }
        Ok(())
    }
}
