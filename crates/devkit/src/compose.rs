//! Dataset-facing port of brokkr's config composition. Unrelated sections
//! remain TOML values; this crate neither validates nor executes their commands.
use std::collections::HashSet;
use std::ffi::OsStr;
use std::path::{Path, PathBuf};

use crate::Error;
use crate::keys::{self, Claim};

/// Select brokkr's user config from already-read environment values.
/// An empty override disables it. Relative XDG paths are ignored.
pub fn user_config_path(
    override_path: Option<&OsStr>,
    xdg_config_home: Option<&OsStr>,
    home: Option<&OsStr>,
) -> Option<PathBuf> {
    if let Some(path) = override_path {
        return (!path.is_empty()).then(|| PathBuf::from(path));
    }
    let base = xdg_config_home
        .filter(|path| Path::new(path).is_absolute())
        .map(PathBuf::from)
        .or_else(|| {
            home.filter(|path| !path.is_empty())
                .map(|path| PathBuf::from(path).join(".config"))
        })?;
    Some(base.join("brokkr/brokkr.toml"))
}

/// One fully composed project config. Dataset paths are relative to the
/// project root, never to an included file's parent.
#[derive(Debug)]
pub struct Config {
    pub(crate) root: PathBuf,
    pub(crate) table: toml::Table,
    /// Every project file in merge order (post-order: each include before
    /// the file including it, so the project's own file is last), with its
    /// raw text and its own parsed contents, before composition. The
    /// registry reads it to pick the file that owns a table, to lock the
    /// config graph and to check an edit's effect.
    pub(crate) sources: Vec<Source>,
    /// What the config was loaded from, so a registry lock can load it again
    /// and prove nothing moved.
    pub(crate) inputs: Inputs,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Inputs {
    pub(crate) project_file: PathBuf,
    pub(crate) user_file: Option<PathBuf>,
}

/// One project config file as written, for table provenance. Two loads of
/// one file compare by `path` and `text` (`table` may hold a NaN float,
/// which never equals itself).
#[derive(Debug, Clone)]
pub(crate) struct Source {
    /// Canonical path.
    pub(crate) path: PathBuf,
    /// The path the project file was given as, or its includer named it by
    /// (relative to the includer's canonical directory): the lookup that
    /// reaches `path`, possibly through symlinks.
    pub(crate) reached: PathBuf,
    pub(crate) text: String,
    /// `text` parsed, with `include` removed.
    pub(crate) table: toml::Table,
}

/// How config files are opened. A registry transaction reads them again
/// while it holds its locks, so it never waits on one: each is opened
/// nonblocking and must be a regular file.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Opening {
    Plain,
    Regular,
}

impl Config {
    /// Load a project and its recursive includes, above the optional user
    /// layer. A missing user file is normal; a missing project/include is not.
    /// The caller supplies the user path selected by [`user_config_path`].
    pub fn load(project_file: &Path, user_file: Option<&Path>) -> Result<Self, Error> {
        Self::load_with(project_file, user_file, Opening::Plain)
    }

    /// Load as [`Config::load`] does, for a registry transaction: every file
    /// is opened without waiting and must be a regular file, so a FIFO at a
    /// config name refuses instead of blocking.
    pub fn load_for_registry(project_file: &Path, user_file: Option<&Path>) -> Result<Self, Error> {
        Self::load_with(project_file, user_file, Opening::Regular)
    }

    /// Load this config again from the inputs it was loaded from.
    pub(crate) fn reload(&self, opening: Opening) -> Result<Self, Error> {
        Self::load_with(
            &self.inputs.project_file,
            self.inputs.user_file.as_deref(),
            opening,
        )
    }

    pub(crate) fn load_with(
        project_file: &Path,
        user_file: Option<&Path>,
        opening: Opening,
    ) -> Result<Self, Error> {
        // A symlinked config takes includes from its target, but dataset
        // paths still belong to the project directory containing the link.
        let parent = project_file
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .unwrap_or_else(|| Path::new("."));
        let root = std::fs::canonicalize(parent)
            .map_err(|e| Error::message(format!("{}: {e}", parent.display())))?;
        let mut table = toml::Table::new();
        let mut walk = Walk {
            opening,
            ..Walk::default()
        };
        // `Some` once a user layer is read: brokkr prunes only then.
        let mut user_presets: Option<Vec<String>> = None;
        if let Some(path) = user_file {
            match read(path, opening) {
                Ok(text) => {
                    let mut user = parse(path, &text)?;
                    let allowed = keys::user_keys();
                    for key in user.keys() {
                        if !allowed.iter().any(|k| k == key) {
                            return Err(Error::message(format!(
                                "{}: '{key}' is not allowed in the user-wide config",
                                path.display()
                            )));
                        }
                    }
                    // User-only settings (`results_server`) never enter
                    // project composition. brokkr requires a URL string and
                    // validates it; this crate never uses the value, so it
                    // checks the type only and discards it. Under `brokkr
                    // run` brokkr has already validated the same file; a
                    // caller handing `load` a user path itself gets the type
                    // check alone.
                    for key in keys::claimed(Claim::UserOnly) {
                        if let Some(value) = user.remove(key)
                            && !value.is_str()
                        {
                            return Err(Error::message(format!(
                                "{}: '{key}' must be a string",
                                path.display()
                            )));
                        }
                    }
                    user_presets = Some(table_names(&user));
                    walk.seen.insert(
                        std::fs::canonicalize(path).map_err(|e| Error::message(e.to_string()))?,
                    );
                    merge(&mut table, user, &mut Vec::new());
                }
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
                Err(e) => return Err(Error::message(format!("{}: {e}", path.display()))),
            }
        }
        walk.visit(project_file, false, &mut table)?;
        if let Some(user_presets) = &user_presets {
            drop_orphaned_user_presets(&mut table, user_presets, &walk.sources);
        }
        Ok(Self {
            root,
            table,
            sources: walk.sources,
            inputs: Inputs {
                project_file: project_file.to_path_buf(),
                user_file: user_file.map(Path::to_path_buf),
            },
        })
    }

    /// The effective TOML, useful for inspecting precedence without reparsing.
    pub fn composed(&self) -> &toml::Table {
        &self.table
    }

    /// The project directory used for dataset paths.
    pub fn project_root(&self) -> &Path {
        &self.root
    }
}

fn parse(path: &Path, text: &str) -> Result<toml::Table, Error> {
    toml::from_str(text).map_err(|e| Error::message(format!("{}: {e}", path.display())))
}

fn read(path: &Path, opening: Opening) -> std::io::Result<String> {
    match opening {
        Opening::Plain => std::fs::read_to_string(path),
        Opening::Regular => {
            use std::io::Read as _;
            use std::os::unix::fs::OpenOptionsExt as _;
            let mut file = std::fs::OpenOptions::new()
                .read(true)
                .custom_flags(libc::O_NONBLOCK)
                .open(path)?;
            if !file.metadata()?.is_file() {
                return Err(std::io::Error::other(
                    "a config edited under the registry lock must be a regular file",
                ));
            }
            let mut text = String::new();
            file.read_to_string(&mut text)?;
            Ok(text)
        }
    }
}

/// Compose project tables in merge order, by the same rules as `load`. The
/// user layer is left out: it may hold no host or dataset key.
pub(crate) fn compose(tables: impl IntoIterator<Item = toml::Table>) -> toml::Table {
    let mut out = toml::Table::new();
    for table in tables {
        merge(&mut out, table, &mut Vec::new());
    }
    out
}

/// Parse a source's text the way `load` does: `include` removed.
pub(crate) fn source_table(path: &Path, text: &str) -> Result<toml::Table, Error> {
    let mut table = parse(path, text)?;
    table.remove("include");
    Ok(table)
}

struct Walk {
    opening: Opening,
    stack: Vec<PathBuf>,
    seen: HashSet<PathBuf>,
    sources: Vec<Source>,
}

impl Default for Walk {
    fn default() -> Self {
        Self {
            opening: Opening::Plain,
            stack: Vec::new(),
            seen: HashSet::new(),
            sources: Vec::new(),
        }
    }
}

impl Walk {
    fn visit(
        &mut self,
        path: &Path,
        included: bool,
        merged: &mut toml::Table,
    ) -> Result<(), Error> {
        let at = |message: String| Error::message(format!("{}: {message}", path.display()));
        let canonical = std::fs::canonicalize(path).map_err(|e| at(e.to_string()))?;
        if self.stack.contains(&canonical) {
            return Err(at("include cycle".into()));
        }
        if !self.seen.insert(canonical.clone()) {
            return Err(at("included more than once".into()));
        }
        let text = read(&canonical, self.opening).map_err(|e| at(e.to_string()))?;
        let mut table = parse(path, &text)?;
        if included && table.contains_key("project") {
            return Err(at(
                "'project' belongs in the project's own brokkr.toml".into()
            ));
        }
        // Checked file by file, before merging, so a higher layer's table of
        // the same name cannot hide a lower layer's refused value. A table
        // under the name is a hostname section, not the setting.
        for key in keys::claimed(Claim::UserOnly) {
            if table.get(key).is_some_and(|v| !v.is_table()) {
                return Err(at(format!("'{key}' belongs to the user config")));
            }
        }
        let includes = match table.remove("include") {
            None => Vec::new(),
            Some(toml::Value::Array(items)) => items
                .into_iter()
                .map(|item| match item {
                    toml::Value::String(s) if !s.trim().is_empty() => Ok(s),
                    _ => Err(at("'include' entries must be non-empty path strings".into())),
                })
                .collect::<Result<Vec<_>, _>>()?,
            Some(_) => return Err(at("'include' must be an array of paths".into())),
        };
        let parent = canonical
            .parent()
            .ok_or_else(|| at("config has no parent".into()))?;
        self.stack.push(canonical.clone());
        for name in includes {
            self.visit(&parent.join(name), true, merged)?;
        }
        self.stack.pop();
        self.sources.push(Source {
            path: canonical.clone(),
            reached: path.to_path_buf(),
            text,
            table: table.clone(),
        });
        merge(merged, table, &mut Vec::new());
        Ok(())
    }
}

// Same merge rules as brokkr/config_parts/compose.rs, including the two
// atomic settings and named array shadowing.
fn merge(base: &mut toml::Table, overlay: toml::Table, path: &mut Vec<String>) {
    if matches!(path.as_slice(), [table, _] if table == "bench")
        && ["script", "script_file"]
            .iter()
            .any(|key| overlay.contains_key(*key))
    {
        base.remove("script");
        base.remove("script_file");
    }
    for (key, value) in overlay {
        path.push(key.clone());
        match (base.get_mut(&key), value) {
            (Some(toml::Value::Table(b)), toml::Value::Table(o)) if !matches!(path.as_slice(), [table, _] if table == "cargo_env") =>
            {
                merge(b, o, path);
            }
            (Some(toml::Value::Array(b)), toml::Value::Array(o))
                if table_array(b)
                    && table_array(&o)
                    && !matches!(path.as_slice(), [table, _, key] if table == "bench" && key == "changelog") =>
            {
                let names: HashSet<String> =
                    o.iter().filter_map(entry_name).map(str::to_owned).collect();
                b.retain(|item| entry_name(item).is_none_or(|name| !names.contains(name)));
                b.extend(o);
            }
            (_, value) => {
                base.insert(key, value);
            }
        }
        path.pop();
    }
}

/// The `[textlint_preset.NAME]` tables a layer defines.
fn table_names(layer: &toml::Table) -> Vec<String> {
    layer
        .get("textlint_preset")
        .and_then(toml::Value::as_table)
        .map(|presets| {
            presets
                .iter()
                .filter(|(_, v)| v.is_table())
                .map(|(name, _)| name.clone())
                .collect()
        })
        .unwrap_or_default()
}

/// brokkr's `drop_orphaned_user_presets`: remove each `[textlint_preset.*]`
/// table that only the user layer defines as a table (`user`) and that no
/// composed `[[textlint]]` rule references, by a string or an array
/// `preset`. The user file is shared by every project, so brokkr drops what
/// a project cannot fix rather than refusing it as dead config. A preset any
/// project file defines as a table stays, as does a non-table value, which
/// brokkr's parser judges later. Run whenever a user layer was read, even
/// one defining no preset: an emptied or empty `[textlint_preset]` goes too.
fn drop_orphaned_user_presets(merged: &mut toml::Table, user: &[String], sources: &[Source]) {
    let mut referenced: HashSet<&str> = HashSet::new();
    if let Some(toml::Value::Array(rules)) = merged.get("textlint") {
        for rule in rules {
            match rule.get("preset") {
                Some(toml::Value::String(name)) => {
                    referenced.insert(name);
                }
                Some(toml::Value::Array(names)) => {
                    referenced.extend(names.iter().filter_map(toml::Value::as_str));
                }
                _ => {}
            }
        }
    }
    let orphans: Vec<String> = user
        .iter()
        .filter(|name| !referenced.contains(name.as_str()))
        .filter(|name| {
            !sources
                .iter()
                .any(|source| table_names(&source.table).contains(name))
        })
        .cloned()
        .collect();
    let Some(toml::Value::Table(presets)) = merged.get_mut("textlint_preset") else {
        return;
    };
    for name in orphans {
        if presets.get(&name).is_some_and(toml::Value::is_table) {
            presets.remove(&name);
        }
    }
    if presets.is_empty() {
        merged.remove("textlint_preset");
    }
}

fn table_array(items: &[toml::Value]) -> bool {
    !items.is_empty() && items.iter().all(toml::Value::is_table)
}

fn entry_name(item: &toml::Value) -> Option<&str> {
    item.get("name").and_then(toml::Value::as_str)
}
