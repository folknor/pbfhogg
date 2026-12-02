//! Host selection, composition and the registry lock.
//!
//! The conformance tests run brokkr's own host-selection, data-path and
//! composition fixtures, vendored verbatim with their README under
//! `crates/devkit/fixtures/brokkr-host/` from the host fixtures directory of
//! brokkr's source tree; refresh the whole folder when brokkr changes it.
//! The same folder's `top-level-keys.toml` is read by production code
//! (`keys.rs`), not only by tests. Each selection case's `config` is written
//! to a fresh project directory and its `hostname` handed to the resolver.
//! This crate has no `output` path, so that column is not checked.
#![allow(clippy::unwrap_used, clippy::expect_used)]
use std::path::{Path, PathBuf};

use crate::{Config, FileEntry, HostSelection};

fn project(text: &str) -> (pbfhogg_test_scratch::TestScratch, PathBuf) {
    let scratch = pbfhogg_test_scratch::scratch();
    let root = std::fs::canonicalize(scratch.path()).unwrap();
    std::fs::write(root.join("brokkr.toml"), text).unwrap();
    (scratch, root)
}

fn load(root: &Path) -> Config {
    Config::load(&root.join("brokkr.toml"), None).unwrap()
}

fn cases(text: &str) -> Vec<toml::Table> {
    let table: toml::Table = toml::from_str(text).unwrap();
    table["case"]
        .as_array()
        .unwrap()
        .iter()
        .map(|case| case.as_table().unwrap().clone())
        .collect()
}

fn string<'a>(table: &'a toml::Table, key: &str) -> &'a str {
    table[key].as_str().unwrap()
}

fn strings(table: &toml::Table, key: &str) -> Vec<String> {
    table[key]
        .as_array()
        .unwrap()
        .iter()
        .map(|v| v.as_str().unwrap().to_owned())
        .collect()
}

#[test]
fn brokkr_host_selection_conformance() {
    for case in cases(include_str!("../fixtures/brokkr-host/selection.toml")) {
        let name = string(&case, "name");
        let hostname = string(&case, "hostname");
        let (_s, root) = project(string(&case, "config"));
        let config = load(&root);
        let expected = case["expected"].as_table().unwrap();
        let selection = config.host_selection(hostname);
        match string(expected, "selection") {
            "duplicate" => {
                let err = selection.unwrap_err().to_string();
                assert!(err.contains("keep one spelling"), "{name}: {err}");
                continue;
            }
            "matched" => {
                let HostSelection::Matched { segments, table } = selection.unwrap() else {
                    panic!("{name}: not matched");
                };
                assert_eq!(segments, strings(expected, "section"), "{name}");
                assert_eq!(
                    table["data"].as_str(),
                    Some(string(expected, "data")),
                    "{name}"
                );
                assert_eq!(
                    config.data_dir(hostname).unwrap().as_os_str(),
                    root.join(string(expected, "data")).as_os_str(),
                    "{name}"
                );
                continue;
            }
            "no_sections" => {
                assert_eq!(selection.unwrap(), HostSelection::NoSections, "{name}");
            }
            "unmatched" => {
                assert_eq!(
                    selection.unwrap(),
                    HostSelection::Unmatched {
                        configured: strings(expected, "configured")
                    },
                    "{name}"
                );
            }
            other => panic!("{name}: unknown selection {other}"),
        }
        // Both outcomes without a table take the path defaults.
        assert_eq!(
            config.data_dir(hostname).unwrap(),
            root.join("data"),
            "{name}"
        );
        assert_eq!(
            config.scratch_root(hostname).unwrap(),
            root.join("data/scratch"),
            "{name}"
        );
    }
}

#[test]
fn brokkr_data_paths_conformance() {
    for case in cases(include_str!("../fixtures/brokkr-host/data-paths.toml")) {
        let name = string(&case, "name");
        let hostname = string(&case, "hostname");
        let (_s, root) = project(string(&case, "config"));
        let filesystem = case.get("filesystem").and_then(toml::Value::as_table);
        if let Some(fs) = filesystem {
            for dir in strings(fs, "directories") {
                std::fs::create_dir_all(root.join(dir)).unwrap();
            }
            std::os::unix::fs::symlink(string(fs, "target"), root.join(string(fs, "link")))
                .unwrap();
        }
        let config = load(&root);
        let paths = case["paths"].as_table().unwrap();
        let got = [
            ("data", config.data_dir(hostname).unwrap()),
            ("scratch", config.scratch_root(hostname).unwrap()),
        ];
        for (key, path) in &got {
            // Full spelling: `..` is not folded and nothing is canonicalized.
            assert_eq!(
                path.as_os_str(),
                root.join(string(paths, key)).as_os_str(),
                "{name}: {key}"
            );
        }
        if let Some(fs) = filesystem {
            let physical = fs["physical"].as_table().unwrap();
            for (key, path) in &got {
                assert_eq!(
                    std::fs::canonicalize(path).unwrap(),
                    root.join(string(physical, key)),
                    "{name}: physical {key}"
                );
            }
        }
    }
}

/// brokkr's composition fixture: each case's files are written under a fresh
/// directory, the optional user layer beside them (outside the
/// composition), and the composed table compared by value. Refusal wording
/// is not part of the fixture, so each refusal tag maps to this crate's own.
#[test]
fn brokkr_composition_conformance() {
    for case in cases(include_str!("../fixtures/brokkr-host/composition.toml")) {
        let name = string(&case, "name");
        let scratch = pbfhogg_test_scratch::scratch();
        let dir = std::fs::canonicalize(scratch.path()).unwrap();
        let tree = dir.join("tree");
        for (rel, text) in case["files"].as_table().unwrap() {
            let path = tree.join(rel);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, text.as_str().unwrap()).unwrap();
        }
        let user = case.get("user").map(|text| {
            let path = dir.join("user.toml");
            std::fs::write(&path, text.as_str().unwrap()).unwrap();
            path
        });
        let root = tree.join(
            case.get("root")
                .and_then(toml::Value::as_str)
                .unwrap_or("brokkr.toml"),
        );
        let loaded = Config::load(&root, user.as_deref());
        let expected = case["expected"].as_table().unwrap();
        match string(expected, "outcome") {
            "composed" => {
                let want: toml::Table = toml::from_str(string(expected, "composed")).unwrap();
                assert_eq!(loaded.unwrap().composed(), &want, "{name}");
            }
            "refused" => {
                let needle = match string(expected, "refusal") {
                    "cycle" => "include cycle",
                    "included_twice" => "included more than once",
                    "project_in_include" => "'project' belongs in the project's own",
                    "missing" => "No such file or directory",
                    "include_shape" => "'include'",
                    "results_server_in_project" => "'results_server' belongs to the user config",
                    "user_key" => "is not allowed in the user-wide config",
                    other => panic!("{name}: unknown refusal {other}"),
                };
                let err = loaded.unwrap_err().to_string();
                assert!(err.contains(needle), "{name}: {err}");
            }
            other => panic!("{name}: unknown outcome {other}"),
        }
    }
}

/// The vendored claim table loads, and a refreshed copy that would let the
/// user layer reach host or dataset tables, or that claims something this
/// crate cannot read, refuses instead of loading wrong.
#[test]
fn the_vendored_key_claims_load_and_guard_the_user_layer() {
    crate::keys::parse(include_str!("../fixtures/brokkr-host/top-level-keys.toml")).unwrap();
    for (text, needle) in [
        (
            "user_keys = ['host']\n[[key]]\nname = 'host'\nclaim = 'always'\n",
            "user key 'host'",
        ),
        (
            "user_keys = ['x']\n[[key]]\nname = 'x'\nclaim = 'value'\n",
            "user key 'x'",
        ),
        ("user_keys = ['x']\n", "no [[key]] entries"),
        (
            "user_keys = ['stray']\n[[key]]\nname = 'x'\nclaim = 'always'\n",
            "user key 'stray'",
        ),
        (
            "user_keys = []\n[[key]]\nname = 'x'\nclaim = 'new'\n",
            "unknown claim 'new'",
        ),
        (
            "user_keys = []\n[[key]]\nname = 'x'\nclaim = 'always'\n[[key]]\nname = 'x'\nclaim = 'value'\n",
            "claimed twice",
        ),
        (
            "user_keys = []\n[[key]]\nname = 'program'\nclaim = 'host_shaped'\n\
             [[key]]\nname = 'x'\nclaim = 'host_shaped'\n\
             [[key]]\nname = 'results_server'\nclaim = 'user_only'\n",
            "the HostShaped keys are [\"program\", \"x\"]",
        ),
        (
            "user_keys = []\n[[key]]\nname = 'program'\nclaim = 'host_shaped'\n",
            "the UserOnly keys are []",
        ),
    ] {
        let err = crate::keys::parse(text).unwrap_err();
        assert!(err.contains(needle), "{err}");
    }
}

/// As brokkr does, a read user layer prunes an empty `[textlint_preset]`
/// even when it defines no preset itself; without a user layer it stays.
#[test]
fn an_empty_preset_table_goes_only_under_a_user_layer() {
    let (_s, root) = project("[textlint_preset]\n");
    std::fs::write(
        root.join("user.toml"),
        "results_server = 'https://r.example'\n",
    )
    .unwrap();
    let with = Config::load(&root.join("brokkr.toml"), Some(&root.join("user.toml"))).unwrap();
    assert!(!with.composed().contains_key("textlint_preset"));
    assert!(load(&root).composed().contains_key("textlint_preset"));
}

/// A `[results_server]` table is a hostname section (only a non-table value
/// is the user setting): it is in the inventory, owns its datasets in the
/// file that declares them, and its registrations are protected while the
/// registry works on another host.
#[test]
fn a_results_server_table_is_a_host_the_registry_sees() {
    let (_s, root) = project("include = ['site.toml']\n[h]\ndata = 'data'\n");
    std::fs::write(
        root.join("site.toml"),
        "[results_server]\ndata = '.'\n[results_server.datasets.d]\norigin = 'x'\n",
    )
    .unwrap();
    std::fs::write(
        root.join("user.toml"),
        "results_server = 'https://r.example'\n",
    )
    .unwrap();
    let user = root.join("user.toml");
    let load_user = || Config::load(&root.join("brokkr.toml"), Some(&user)).unwrap();
    assert_eq!(
        load_user().data_dir("results_server").unwrap(),
        root.join(".")
    );
    let registry = load_user().lock_registry().unwrap();
    let mut edit = registry.edit_dataset("results_server", "d").unwrap();
    edit.set_pbf("raw", &entry()).unwrap();
    edit.commit().unwrap();
    drop(registry);
    assert!(
        std::fs::read_to_string(root.join("site.toml"))
            .unwrap()
            .contains(ENTRY)
    );

    std::fs::write(
        root.join("site.toml"),
        "[results_server]\ndata = '.'\n[results_server.datasets.d.pbf.raw]\n\
         file = '.brokkr.toml.registry.lock'\n",
    )
    .unwrap();
    pbfhogg_test_scratch::refused(
        load_user().lock_registry(),
        "registered by 'd' of host 'results_server'",
    );

    // A non-string user value refuses; a project-layer value refuses.
    std::fs::write(&user, "[results_server]\ndata = 'd'\n").unwrap();
    pbfhogg_test_scratch::refused(
        Config::load(&root.join("brokkr.toml"), Some(&user)),
        "'results_server' must be a string",
    );
}

/// `program` is reserved here (brokkr decides it by deserializing a host
/// config, which this crate does not port): a host of that name is spelled
/// `[host.program]`, and asking for it beside a top-level `program` table
/// refuses rather than defaulting.
#[test]
fn program_is_reserved_and_never_silently_defaulted() {
    let (_s, root) = project("[program.worker]\nbin = 'worker'\n");
    let config = load(&root);
    assert_eq!(
        config.host_selection("other").unwrap(),
        HostSelection::NoSections
    );
    pbfhogg_test_scratch::refused(
        config.scratch_root("program"),
        "select a host named 'program' as [host.program]",
    );

    let (_s, root) = project("[program.worker]\nbin = 'worker'\n[host.program]\ndata = 'p'\n");
    let config = load(&root);
    assert_eq!(config.data_dir("program").unwrap(), root.join("p"));

    // A brokkr legacy host spelled [program] is not read as one here.
    let (_s, root) = project("[program]\ndata = 'p'\n");
    let config = load(&root);
    assert_eq!(
        config.host_selection("other").unwrap(),
        HostSelection::NoSections
    );
    pbfhogg_test_scratch::refused(config.dataset("program", "d"), "[host.program]");
}

/// A top-level `[program]` table is never a host here, but brokkr may read
/// it as a legacy one, so the files it would register are still protected
/// from the registry's lock and staging names, whatever else is configured.
#[test]
fn a_reserved_program_table_still_protects_its_registrations() {
    const LOCK: &str = ".brokkr.toml.registry.lock";
    let lock_absent = |root: &Path| {
        assert!(!root.join(LOCK).exists(), "the lock file was created");
    };
    for extra in ["", "[host.program]\ndata = 'p'\n"] {
        let (_s, root) = project(&format!(
            "[h]\ndata = 'data'\n{extra}[program]\ndata = '.'\n\
             [program.datasets.d.pbf.raw]\nfile = '{LOCK}'\n"
        ));
        pbfhogg_test_scratch::refused(
            load(&root).lock_registry(),
            "registered by 'd' of the reserved top-level [program] table",
        );
        lock_absent(&root);
    }

    // A non-string `data` is no brokkr host: only an absolute file counts.
    let (_s, root) = project("[h]\ndata = 'data'\n");
    let absolute = root.join(LOCK);
    std::fs::write(
        root.join("brokkr.toml"),
        format!(
            "[h]\ndata = 'data'\n[program]\ndata = 3\n\
             [program.datasets.d.pbf.raw]\nfile = '{}'\n",
            absolute.display()
        ),
    )
    .unwrap();
    pbfhogg_test_scratch::refused(load(&root).lock_registry(), "[program] table");
    lock_absent(&root);
    let (_s, root) = project(&format!(
        "[h]\ndata = 'data'\n[program]\ndata = 3\n\
         [program.datasets.d.pbf.raw]\nfile = '{LOCK}'\n"
    ));
    drop(load(&root).lock_registry().unwrap());

    // The registry's staging name takes the same check.
    let (_s, root) = project(
        "[h]\ndata = 'data'\n[program]\ndata = '.'\n\
         [program.datasets.d.pbf.raw]\nfile = '.brokkr.toml.tmp'\n",
    );
    let registry = load(&root).lock_registry().unwrap();
    let mut edit = registry.edit_dataset("h", "d").unwrap();
    edit.set_pbf("raw", &entry()).unwrap();
    pbfhogg_test_scratch::refused(edit.commit(), "reserved top-level [program] table");
    assert!(!root.join(".brokkr.toml.tmp").exists());

    // A named-program registry like this project's own is untouched.
    let (_s, root) = project(
        "[h]\ndata = 'data'\n[program.datasets]\nbin = 'datasets'\n\
         [program.datasets.command.download]\nwith = ['pbfhogg']\n",
    );
    drop(load(&root).lock_registry().unwrap());
}

#[test]
fn the_inventory_is_checked_whole() {
    for (text, needle) in [
        (
            "[a]\ndata = 'x'\n[host.a]\ndata = 'y'\n[b]\ndata = 'z'\n",
            "host 'a' is configured both",
        ),
        ("[host]\n", "[host] is empty"),
        ("host = 1\n", "[host] must be a table"),
        ("[host]\nb = 1\n", "[host.b] must be a host table"),
        ("stray = 1\n", "unknown top-level key 'stray'"),
        ("[b]\n", "[b] is an empty host section"),
    ] {
        let (_s, root) = project(text);
        // The requested host is a different one: the whole inventory counts.
        pbfhogg_test_scratch::refused(load(&root).data_dir("b"), needle);
    }
}

const ENTRY: &str = "denmark-20260411.osm.pbf";

fn entry() -> FileEntry {
    FileEntry {
        file: ENTRY.into(),
        xxhash: None,
        seq: None,
    }
}

#[test]
fn a_held_lock_refuses_a_sibling_and_a_stale_view_refuses_to_lock() {
    let (_s, root) = project("[h]\ndata = 'data'\n[h.datasets.d]\norigin = 'x'\n");
    // Two invocations load the same config before either locks.
    let first = load(&root);
    let second = load(&root);
    let registry = first.lock_registry().unwrap();
    pbfhogg_test_scratch::refused(
        load(&root).lock_registry(),
        "another dataset tool is editing this config's registry",
    );
    let mut edit = registry.edit_dataset("h", "d").unwrap();
    edit.set_snapshot_header("s", "2026-04-11").unwrap();
    edit.set_snapshot_pbf("s", "raw", &entry()).unwrap();
    let committed = edit.commit().unwrap();
    assert_ne!(committed.outcome, crate::Publication::Unchanged);
    // The registry commits once.
    pbfhogg_test_scratch::refused(registry.edit_dataset("h", "d"), "already committed");
    drop(registry);
    // The second invocation decided nothing yet, but its view predates the
    // first one's publication: it refuses to lock rather than act on it.
    pbfhogg_test_scratch::refused(
        second.lock_registry(),
        "the config changed since it was loaded",
    );
    // A fresh load sees the snapshot.
    assert!(
        load(&root)
            .dataset("h", "d")
            .unwrap()
            .unwrap()
            .snapshots
            .contains_key("s")
    );
}

#[test]
fn a_hand_edit_or_a_retargeted_include_refuses_the_commit() {
    let (_s, root) = project("include = ['site.toml']\n[h]\ndata = 'data'\n");
    std::fs::write(root.join("a.toml"), "[h.datasets.d]\norigin = 'x'\n").unwrap();
    std::fs::write(root.join("b.toml"), "[h.datasets.d]\norigin = 'x'\n").unwrap();
    std::os::unix::fs::symlink("a.toml", root.join("site.toml")).unwrap();

    let registry = load(&root).lock_registry().unwrap();
    let mut edit = registry.edit_dataset("h", "d").unwrap();
    edit.set_pbf("raw", &entry()).unwrap();
    // The include now names another file with identical bytes.
    std::fs::remove_file(root.join("site.toml")).unwrap();
    std::os::unix::fs::symlink("b.toml", root.join("site.toml")).unwrap();
    pbfhogg_test_scratch::refused(edit.commit(), "the config changed since it was loaded");
    assert_eq!(
        std::fs::read_to_string(root.join("a.toml")).unwrap(),
        "[h.datasets.d]\norigin = 'x'\n"
    );
    drop(registry);

    let registry = load(&root).lock_registry().unwrap();
    let mut edit = registry.edit_dataset("h", "d").unwrap();
    edit.set_pbf("raw", &entry()).unwrap();
    std::fs::write(root.join("b.toml"), "[h.datasets.d]\norigin = 'y'\n").unwrap();
    pbfhogg_test_scratch::refused(edit.commit(), "the config changed since it was loaded");
    assert_eq!(
        std::fs::read_to_string(root.join("b.toml")).unwrap(),
        "[h.datasets.d]\norigin = 'y'\n"
    );
}

#[test]
fn an_edit_a_later_file_would_shadow_refuses_before_publication() {
    // `a.toml` declares d, `b.toml` (merged after it) replaces the host's
    // datasets with a scalar, and the root declares e: the composed
    // registry has e only.
    let (_s, root) = project("include = ['a.toml', 'b.toml']\n[h.datasets.e]\norigin = 'x'\n");
    std::fs::write(
        root.join("a.toml"),
        "[h.datasets.d]\norigin = 'x'\n[h]\ndata = 'data'\n",
    )
    .unwrap();
    std::fs::write(root.join("b.toml"), "[h]\ndatasets = false\n").unwrap();
    let registry = load(&root).lock_registry().unwrap();
    pbfhogg_test_scratch::refused(registry.edit_dataset("h", "d"), "would not take effect");
}

#[test]
fn a_registration_through_a_reserved_name_refuses() {
    let (_s, root) = project("[h]\ndata = '.'\n[h.datasets.d]\norigin = 'x'\n");
    let registry = load(&root).lock_registry().unwrap();
    let mut edit = registry.edit_dataset("h", "d").unwrap();
    edit.set_pbf(
        "raw",
        &FileEntry {
            file: ".brokkr.toml.registry.lock".into(),
            xxhash: None,
            seq: None,
        },
    )
    .unwrap();
    let before = std::fs::read_to_string(root.join("brokkr.toml")).unwrap();
    pbfhogg_test_scratch::refused(edit.commit(), "which the dataset registry reserves");
    assert_eq!(
        std::fs::read_to_string(root.join("brokkr.toml")).unwrap(),
        before
    );
    // The check reads the candidate, not the setter history.
    let mut edit = registry.edit_dataset("h", "d").unwrap();
    edit.set_pbf(
        "raw",
        &FileEntry {
            file: ".brokkr.toml.registry.lock".into(),
            xxhash: None,
            seq: None,
        },
    )
    .unwrap();
    edit.set_pbf("raw", &entry()).unwrap();
    edit.commit().unwrap();
}

#[test]
fn the_lock_name_is_never_a_registered_file() {
    let (_s, root) =
        project("[h]\ndata = '.'\n[h.datasets.d.pbf.raw]\nfile = '.brokkr.toml.registry.lock'\n");
    pbfhogg_test_scratch::refused(load(&root).lock_registry(), "registered by 'd' of host 'h'");
    pbfhogg_test_scratch::refused(
        root.join(".brokkr.toml.registry.lock").symlink_metadata(),
        "No such file or directory",
    );
}

#[test]
fn a_registry_config_must_be_a_regular_file() {
    let (_s, root) = project("include = ['fifo.toml']\n[h]\ndata = 'data'\n");
    std::fs::write(root.join("fifo.toml"), "").unwrap();
    let config = load(&root);
    std::fs::remove_file(root.join("fifo.toml")).unwrap();
    let c_path =
        std::ffi::CString::new(root.join("fifo.toml").as_os_str().as_encoded_bytes()).unwrap();
    // SAFETY: a valid NUL-terminated path and a scalar mode.
    assert_eq!(unsafe { libc::mkfifo(c_path.as_ptr(), 0o600) }, 0);
    pbfhogg_test_scratch::refused(config.lock_registry(), "must be a regular file");
    // A FIFO there from the start refuses the registry load without waiting
    // for a writer.
    pbfhogg_test_scratch::refused(
        Config::load_for_registry(&root.join("brokkr.toml"), None),
        "must be a regular file",
    );
}

#[test]
fn preflight_refuses_what_the_commit_would_whatever_the_entries() {
    // A registration at the absent registry staging name.
    let (_s, root) =
        project("[h]\ndata = '.'\n[h.datasets.d.pbf.raw]\nfile = '.brokkr.toml.tmp'\n");
    let registry = load(&root).lock_registry().unwrap();
    pbfhogg_test_scratch::refused(registry.preflight_edit("h", "d"), "registry staging name");

    // Nothing to refuse: the preflight writes nothing.
    let (_s, root) = project("[h]\ndata = 'data'\n[h.datasets.d]\norigin = 'x'\n");
    let before = std::fs::read_to_string(root.join("brokkr.toml")).unwrap();
    let registry = load(&root).lock_registry().unwrap();
    registry.preflight_edit("h", "d").unwrap();
    assert_eq!(
        std::fs::read_to_string(root.join("brokkr.toml")).unwrap(),
        before
    );
}

#[test]
fn a_registration_of_the_config_file_itself_refuses_the_edit() {
    // Another host registers the config the edit would replace.
    let (_s, root) = project(
        "[h]\ndata = 'data'\n[h.datasets.d]\norigin = 'x'\n[g]\ndata = '.'\n[g.datasets.c.pbf.raw]\nfile = 'brokkr.toml'\n",
    );
    let registry = load(&root).lock_registry().unwrap();
    pbfhogg_test_scratch::refused(
        registry.preflight_edit("h", "d"),
        "is the registry config file, but resolving",
    );
}

#[test]
fn a_planned_directory_refuses_only_where_a_lookup_would_end() {
    let (_s, root) = project("[h]\ndata = 'data'\n[h.datasets.d.pbf.raw]\nfile = 'base'\n");
    // Every registration of the host traverses the absent data directory;
    // creating it fills none of them.
    let registry = load(&root).lock_registry().unwrap();
    registry.create_dirs(&root.join("data"), &[]).unwrap();
    assert!(root.join("data").is_dir());
    drop(registry);

    // A registration whose lookup ends at a planned directory only once the
    // whole plan exists (`new/sub/..` is `new`) refuses before any mkdir.
    let (_s, root) = project("[h]\ndata = 'data'\n[h.datasets.d]\npath = 'data/new/sub/..'\n");
    std::fs::create_dir(root.join("data")).unwrap();
    let registry = load(&root).lock_registry().unwrap();
    pbfhogg_test_scratch::refused(
        registry.create_dirs(&root.join("data/new/sub"), &[]),
        "is a directory this run would create, but the input",
    );
    pbfhogg_test_scratch::refused(
        root.join("data/new").symlink_metadata(),
        "No such file or directory",
    );
    drop(registry);

    // A tree that only resolves once the plan exists (`new/..` is `data`)
    // contains the new directory.
    let (_s, root) = project("[h]\ndata = 'data'\n[h.datasets.d]\npath = 'data/new/..'\n");
    std::fs::create_dir(root.join("data")).unwrap();
    let registry = load(&root).lock_registry().unwrap();
    pbfhogg_test_scratch::refused(
        registry.create_dirs(&root.join("data/new"), &[]),
        "is a directory containing it",
    );
    drop(registry);

    // A dangling symlink on the way is never repaired.
    let (_s, root) = project("[h]\ndata = 'data'\n");
    std::os::unix::fs::symlink(root.join("elsewhere/missing"), root.join("data")).unwrap();
    let registry = load(&root).lock_registry().unwrap();
    pbfhogg_test_scratch::refused(
        registry.create_dirs(&root.join("data/sub"), &[]),
        "never created through the link",
    );
    assert!(!root.join("elsewhere").exists());
    drop(registry);

    // A lookup through a name neither present nor planned stops there.
    let (_s, root) = project("[h]\ndata = 'data'\n[h.datasets.d.pbf.raw]\nfile = 'never/../new'\n");
    std::fs::create_dir(root.join("data")).unwrap();
    let registry = load(&root).lock_registry().unwrap();
    registry.create_dirs(&root.join("data/new"), &[]).unwrap();
    drop(registry);

    // A symlink reached only through a planned directory is followed: the
    // new directory lands in a registered tree.
    let (_s, root) = project("[h]\ndata = 'data'\n[h.datasets.t]\npath = 'tree'\n");
    std::fs::create_dir_all(root.join("data")).unwrap();
    std::fs::create_dir(root.join("tree")).unwrap();
    std::os::unix::fs::symlink(root.join("tree"), root.join("data/alias")).unwrap();
    let registry = load(&root).lock_registry().unwrap();
    pbfhogg_test_scratch::refused(
        registry.create_dirs(&root.join("data/new/../alias/sub"), &[]),
        "is a directory containing it",
    );
    pbfhogg_test_scratch::refused(
        root.join("tree/sub").symlink_metadata(),
        "No such file or directory",
    );
}

#[test]
fn a_user_config_and_a_protected_input_are_reserved() {
    let (_s, root) = project("[h]\ndata = 'data'\n");
    std::fs::write(root.join("user.toml"), "").unwrap();
    let registry = Config::load(&root.join("brokkr.toml"), Some(&root.join("user.toml")))
        .unwrap()
        .lock_registry()
        .unwrap();
    pbfhogg_test_scratch::refused(
        registry.refuse_reserved(&root.join("user.toml"), "staging name"),
        "which the dataset registry reserves",
    );
    drop(registry);
    // A promotion input reached through the absent lock name: the lock is
    // not created.
    std::os::unix::fs::symlink(root.join(".brokkr.toml.registry.lock"), root.join("input"))
        .unwrap();
    let input = root.join("input");
    pbfhogg_test_scratch::refused(
        load(&root).lock_registry_protecting(&[&input]),
        "registry lock name",
    );
}

#[test]
fn an_unchanged_config_holding_nan_revalidates() {
    let (_s, root) =
        project("[h]\ndata = 'data'\n[h.tilegen]\nthreshold = nan\n[h.datasets.d]\norigin = 'x'\n");
    let registry = load(&root).lock_registry().unwrap();
    let mut edit = registry.edit_dataset("h", "d").unwrap();
    edit.set_pbf("raw", &entry()).unwrap();
    edit.commit().unwrap();
}

#[test]
fn an_include_reached_through_a_symlink_is_reserved_by_that_name_too() {
    let (_s, root) = project("include = ['data/alias.toml']\n[h]\ndata = 'data'\n");
    std::fs::write(root.join("site.toml"), "[h.datasets.d]\norigin = 'x'\n").unwrap();
    std::fs::create_dir(root.join("data")).unwrap();
    std::os::unix::fs::symlink(root.join("site.toml"), root.join("data/alias.toml")).unwrap();
    let registry = load(&root).lock_registry().unwrap();
    pbfhogg_test_scratch::refused(
        registry.refuse_reserved(&root.join("data/alias.toml"), "staging name"),
        "which the dataset registry reserves",
    );
    // A failed commit before the rename leaves the registry usable.
    let mut edit = registry.edit_dataset("h", "d").unwrap();
    edit.set_pbf(
        "raw",
        &FileEntry {
            file: "alias.toml".into(),
            xxhash: None,
            seq: None,
        },
    )
    .unwrap();
    pbfhogg_test_scratch::refused(edit.commit(), "which the dataset registry reserves");
    let mut edit = registry.edit_dataset("h", "d").unwrap();
    edit.set_pbf("raw", &entry()).unwrap();
    edit.commit().unwrap();
}
