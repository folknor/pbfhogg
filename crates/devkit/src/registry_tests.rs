#![allow(clippy::unwrap_used, clippy::expect_used)]
use std::path::{Path, PathBuf};

use crate::registry::Kind;
use crate::{Config, FileEntry};

fn root_with(files: &[(&str, &str)]) -> (pbfhogg_test_scratch::TestScratch, PathBuf) {
    let scratch = pbfhogg_test_scratch::scratch();
    let root = std::fs::canonicalize(scratch.path()).unwrap();
    for (name, text) in files {
        let path = root.join(name);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, text).unwrap();
    }
    (scratch, root)
}

fn entry(file: &str, xxhash: &str) -> FileEntry {
    FileEntry {
        file: file.into(),
        xxhash: Some(xxhash.into()),
        seq: None,
    }
}

const HASH: &str = "0123456789abcdef0123456789abcdef";

/// `root/brokkr.toml`, loaded and locked for a registry edit.
fn locked(root: &Path) -> crate::Registry {
    Config::load(&root.join("brokkr.toml"), None)
        .unwrap()
        .lock_registry()
        .unwrap()
}

fn read(root: &Path, name: &str) -> String {
    std::fs::read_to_string(root.join(name)).unwrap()
}

#[test]
fn rotation_moves_primary_tables_under_the_snapshot() {
    let before = "\
project = \"pbfhogg\"

[h.datasets.planet]
origin = \"planet.openstreetmap.org\"
download_date = \"2026-02-23\"

[h.datasets.planet.pbf.raw]
file = \"planet-20260223.osm.pbf\"
seq = 4912

[h.datasets.planet.osc.4913]
file = \"planet-seq4913.osc.gz\"
xxhash = \"0123456789ABCDEF0123456789abcdef\"
";
    let (_s, root) = root_with(&[("brokkr.toml", before)]);
    let config = locked(&root);
    let mut edit = config.edit_dataset("h", "planet").unwrap();
    edit.rotate_primary_to_snapshot("20260223", "2026-02-23", "2026-04-11")
        .unwrap();
    edit.commit().unwrap();
    let after = read(&root, "brokkr.toml");
    let config = Config::load(&root.join("brokkr.toml"), None).unwrap();
    let view = config.dataset("h", "planet").unwrap().unwrap();
    assert!(view.primary.pbf.is_empty(), "{after}");
    assert!(view.primary.osc.is_empty(), "{after}");
    assert_eq!(view.primary.download_date.as_deref(), Some("2026-04-11"));
    let snap = &view.snapshots["20260223"];
    assert_eq!(snap.download_date.as_deref(), Some("2026-02-23"));
    assert_eq!(snap.pbf["raw"].seq, Some(4912));
    assert!(snap.osc.contains_key(&4913));
    let header = after.find("[h.datasets.planet.snapshot.20260223]").unwrap();
    let sub = after
        .find("[h.datasets.planet.snapshot.20260223.pbf.raw]")
        .unwrap();
    assert!(header < sub, "{after}");
}

#[test]
fn typed_view_refuses_ambiguous_osc_keys_and_retired_pins() {
    let refused = |body: &str| {
        let text = format!("[h.datasets.d]\n{body}");
        let (_s, root) = root_with(&[("brokkr.toml", &text)]);
        let config = Config::load(&root.join("brokkr.toml"), None).unwrap();
        config.dataset("h", "d").unwrap_err().to_string()
    };
    // Two spellings of one sequence never collapse onto one entry.
    let both = "[h.datasets.d.osc.11]\nfile = 'a'\n[h.datasets.d.osc.011]\nfile = 'b'\n";
    assert!(refused(both).contains("canonical"));
    for key in ["011", "'+11'", "''", "99999999999999999999"] {
        let body = format!("[h.datasets.d.osc.{key}]\nfile = 'a'\n");
        assert!(refused(&body).contains("canonical"), "{key}");
    }
    for table in ["osc.10", "pbf.raw", "snapshot.s.osc.10"] {
        let body = format!("[h.datasets.d.{table}]\nfile = 'a'\nsha256 = 'x'\n");
        assert!(refused(&body).contains("retired"), "{table}");
    }
    let (_s, root) = root_with(&[(
        "brokkr.toml",
        "[h.datasets.d.osc.0]\nfile = 'a'\n[h.datasets.d.osc.10]\nfile = 'b'\n",
    )]);
    let config = Config::load(&root.join("brokkr.toml"), None).unwrap();
    let view = config.dataset("h", "d").unwrap().unwrap();
    assert_eq!(
        view.primary.osc.keys().copied().collect::<Vec<_>>(),
        [0, 10]
    );
}

/// The benches judge the OSC keys they select in Lua. Both judge the same
/// cases, which are JSON inside the Lua test.
#[test]
fn osc_keys_match_the_benches() {
    let lua = include_str!("../../../benches/tests/osc-keys.lua");
    let (_, rest) = lua.split_once("json.decode('").expect("cases begin");
    let (json, rest) = rest.split_once("')").expect("cases end");
    assert!(!rest.contains("json.decode("), "one list of cases");
    let cases: serde_json::Value = serde_json::from_str(json).unwrap();
    let keys = |list: &str| -> Vec<&str> {
        let keys = cases[list].as_array().unwrap();
        assert!(!keys.is_empty(), "{list}");
        keys.iter().map(|key| key.as_str().unwrap()).collect()
    };
    for key in keys("valid") {
        let sequence = crate::registry::osc_sequence(key).unwrap();
        assert_eq!(sequence.to_string(), key);
    }
    for key in keys("invalid") {
        pbfhogg_test_scratch::refused(
            crate::registry::osc_sequence(key),
            "(unsigned 64-bit decimal, no leading zero)",
        );
    }
}

#[test]
fn edits_preserve_comments_and_escape_names() {
    let before =
        "# top\nproject = \"pbfhogg\"\n\n# kept\n[h.datasets.d]\norigin = \"x\" # trailing\n";
    let (_s, root) = root_with(&[("brokkr.toml", before)]);
    let config = locked(&root);
    let mut edit = config.edit_dataset("h", "d").unwrap();
    edit.set_pbf("raw", &entry("odd \"name\\.osm.pbf", HASH))
        .unwrap();
    edit.set_osc(4705, &entry("d-seq4705.osc.gz", HASH))
        .unwrap();
    edit.commit().unwrap();
    let after = read(&root, "brokkr.toml");
    assert!(after.starts_with(before), "{after}");
    let config = Config::load(&root.join("brokkr.toml"), None).unwrap();
    let view = config.dataset("h", "d").unwrap().unwrap();
    assert_eq!(view.primary.pbf["raw"].file, "odd \"name\\.osm.pbf");
    assert_eq!(view.primary.osc[&4705].xxhash.as_deref(), Some(HASH));
}

#[test]
fn uncommitted_edits_write_nothing() {
    let before = "project = \"pbfhogg\"\n[h]\ndata = \"data\"\n";
    let (_s, root) = root_with(&[("brokkr.toml", before)]);
    let config = locked(&root);
    let mut edit = config.edit_dataset("h", "d").unwrap();
    edit.set_pbf("raw", &entry("r.osm.pbf", HASH)).unwrap();
    drop(edit);
    assert_eq!(read(&root, "brokkr.toml"), before);
}

#[test]
fn the_included_file_holding_the_dataset_is_edited() {
    let root_text = "project = \"pbfhogg\"\ninclude = [\"hosts/h.toml\"]\n";
    let (_s, root) = root_with(&[
        ("brokkr.toml", root_text),
        ("hosts/h.toml", "[h.datasets.d]\norigin = \"x\"\n"),
    ]);
    let config = locked(&root);
    let mut edit = config.edit_dataset("h", "d").unwrap();
    edit.set_pbf("raw", &entry("r.osm.pbf", HASH)).unwrap();
    edit.commit().unwrap();
    assert_eq!(read(&root, "brokkr.toml"), root_text);
    assert!(read(&root, "hosts/h.toml").contains("[h.datasets.d.pbf.raw]"));
}

#[test]
fn a_new_dataset_goes_to_the_file_holding_the_host_datasets() {
    let root_text = "project = \"pbfhogg\"\ninclude = [\"hosts/h.toml\"]\n";
    let (_s, root) = root_with(&[
        ("brokkr.toml", root_text),
        ("hosts/h.toml", "[h.datasets.other]\norigin = \"x\"\n"),
    ]);
    let config = locked(&root);
    let mut edit = config.edit_dataset("h", "new").unwrap();
    edit.set_origin("planet.openstreetmap.org").unwrap();
    edit.commit().unwrap();
    assert_eq!(read(&root, "brokkr.toml"), root_text);
    let config = Config::load(&root.join("brokkr.toml"), None).unwrap();
    assert_eq!(
        config
            .dataset("h", "new")
            .unwrap()
            .unwrap()
            .origin
            .as_deref(),
        Some("planet.openstreetmap.org")
    );
}

#[test]
fn a_split_dataset_and_a_doubly_spelled_host_are_refused() {
    let (_s, root) = root_with(&[
        (
            "brokkr.toml",
            "project = \"p\"\ninclude = [\"a.toml\"]\n[h.datasets.d.pbf.raw]\nfile = \"r\"\n",
        ),
        ("a.toml", "[h.datasets.d]\norigin = \"x\"\n"),
    ]);
    let config = locked(&root);
    pbfhogg_test_scratch::refused(
        config.edit_dataset("h", "d"),
        "dataset 'd' of host 'h' is split across",
    );

    // The host inventory is checked whole, so the lock itself refuses.
    let (_s, root) = root_with(&[(
        "brokkr.toml",
        "project = \"p\"\n[h]\ndata = \"x\"\n[host.h]\ndata = \"y\"\n",
    )]);
    pbfhogg_test_scratch::refused(
        Config::load(&root.join("brokkr.toml"), None)
            .unwrap()
            .lock_registry(),
        "host 'h' is configured both as [h] and [host.h]",
    );
}

#[test]
fn both_host_namespaces_are_kept() {
    for (text, explicit) in [
        (
            "project = \"p\"\n[host.h.datasets.d]\norigin = \"x\"\n",
            true,
        ),
        ("project = \"p\"\n[h.datasets.d]\norigin = \"x\"\n", false),
    ] {
        let (_s, root) = root_with(&[("brokkr.toml", text)]);
        let config = locked(&root);
        let mut edit = config.edit_dataset("h", "d").unwrap();
        edit.set_pbf("raw", &entry("r.osm.pbf", HASH)).unwrap();
        edit.commit().unwrap();
        let parsed: toml::Table = toml::from_str(&read(&root, "brokkr.toml")).unwrap();
        assert_eq!(parsed.contains_key("host"), explicit);
        assert_eq!(parsed.contains_key("h"), !explicit);
    }
}

#[test]
fn sequence_insert_preserves_entry_and_refuses_replacement() {
    let (_s, root) = root_with(&[(
        "brokkr.toml",
        "[h.datasets.d.pbf.raw]\nfile = \"raw\" # keep\n",
    )]);
    let config = locked(&root);
    let mut edit = config.edit_dataset("h", "d").unwrap();
    pbfhogg_test_scratch::refused(
        edit.set_pbf_seq("absent", 10),
        "[h.datasets.d.pbf.absent] does not exist",
    );
    pbfhogg_test_scratch::refused(
        edit.set_pbf_seq("raw", u64::MAX),
        "sequence does not fit a TOML integer",
    );
    edit.set_pbf_seq("raw", 10).unwrap();
    pbfhogg_test_scratch::refused(
        edit.set_pbf_seq("raw", 11),
        "[h.datasets.d.pbf.raw] already has seq",
    );
    edit.commit().unwrap();
    assert!(read(&root, "brokkr.toml").contains("# keep"));
    let config = Config::load(&root.join("brokkr.toml"), None).unwrap();
    assert_eq!(
        config.dataset("h", "d").unwrap().unwrap().primary.pbf["raw"].seq,
        Some(10)
    );
}

/// The writer edits a registration in any spelling brokkr reads: a learned
/// seq and the entries batched with it land on standard, inline, inline
/// ancestor and dotted-key spellings alike, and the result reads back as
/// exactly the expected dataset.
#[test]
fn every_table_spelling_takes_a_learned_seq_and_new_entries() {
    let primary = [
        "[h.datasets.d.pbf.raw]\nfile = \"raw\"\n",
        "[h.datasets.d.pbf]\nraw = { file = \"raw\" } # keep\n",
        "[h.datasets]\nd = { pbf = { raw = { file = \"raw\" } } } # keep\n",
        "[h.datasets.d]\npbf.raw.file = \"raw\" # keep\n",
        "[h.datasets.d]\npbf = { raw.file = \"raw\" } # keep\n",
    ];
    for text in primary {
        let (_s, root) = root_with(&[("brokkr.toml", text)]);
        let config = locked(&root);
        let mut edit = config.edit_dataset("h", "d").unwrap();
        edit.set_pbf_seq("raw", 10).unwrap();
        pbfhogg_test_scratch::refused(
            edit.set_pbf_seq("raw", 11),
            "[h.datasets.d.pbf.raw] already has seq",
        );
        edit.set_pbf("indexed", &entry("i", HASH)).unwrap();
        edit.set_osc(11, &entry("o", HASH)).unwrap();
        edit.set_download_date("2026-12-02").unwrap();
        edit.commit().unwrap();
        let after = read(&root, "brokkr.toml");
        if text.contains("# keep") {
            assert!(after.contains("# keep"), "{after}");
        }
        let config = Config::load(&root.join("brokkr.toml"), None).unwrap();
        let view = config.dataset("h", "d").unwrap().unwrap();
        let mut expected = crate::Generation {
            download_date: Some("2026-12-02".into()),
            ..Default::default()
        };
        expected.pbf.insert(
            "raw".into(),
            FileEntry {
                file: "raw".into(),
                xxhash: None,
                seq: Some(10),
            },
        );
        expected.pbf.insert("indexed".into(), entry("i", HASH));
        expected.osc.insert(11, entry("o", HASH));
        assert_eq!(view.primary, expected, "{text}\n->\n{after}");
        assert!(view.snapshots.is_empty(), "{after}");
    }

    let (_s, root) = root_with(&[(
        "brokkr.toml",
        "[h.datasets.d]\nsnapshot = { s = { pbf = { raw = { file = \"raw\" } } } }\n",
    )]);
    let config = locked(&root);
    let mut edit = config.edit_dataset("h", "d").unwrap();
    edit.set_snapshot_pbf_seq("s", "raw", 10).unwrap();
    edit.set_snapshot_osc("s", 11, &entry("o", HASH)).unwrap();
    edit.commit().unwrap();
    let config = Config::load(&root.join("brokkr.toml"), None).unwrap();
    let snap = &config.dataset("h", "d").unwrap().unwrap().snapshots["s"];
    assert_eq!(snap.pbf["raw"].seq, Some(10));
    assert_eq!(snap.osc[&11], entry("o", HASH));
}

#[test]
fn a_scalar_on_the_edited_path_refuses_and_absence_creates_nothing() {
    let (_s, root) = root_with(&[("brokkr.toml", "[h.datasets.d.pbf]\nraw = \"x\"\n")]);
    let config = locked(&root);
    let mut edit = config.edit_dataset("h", "d").unwrap();
    pbfhogg_test_scratch::refused(
        edit.set_pbf_seq("raw", 10),
        "[h.datasets.d.pbf.raw] is not a table",
    );
    pbfhogg_test_scratch::refused(
        edit.set_snapshot_pbf_seq("s", "raw", 10),
        "[h.datasets.d.snapshot.s.pbf.raw] does not exist",
    );
    edit.remove_snapshot("s").unwrap();
    assert!(matches!(
        edit.commit().unwrap().outcome,
        crate::Publication::Unchanged
    ));
    assert_eq!(
        read(&root, "brokkr.toml"),
        "[h.datasets.d.pbf]\nraw = \"x\"\n"
    );
}

/// Rotating a standard primary beside an inline snapshot namespace expands
/// the namespace, so the moved tables keep their comments; an existing
/// archive key refuses before anything moves.
#[test]
fn rotation_handles_inline_namespaces_and_refuses_an_existing_archive() {
    let before = "\
[h.datasets.d]
download_date = \"2026-02-01\"
snapshot = { earlier = { download_date = \"2026-01-01\" } } # existing archives

# Keep this comment with the archived raw.
[h.datasets.d.pbf.raw]
file = \"old\"
seq = 10
";
    let (_s, root) = root_with(&[("brokkr.toml", before)]);
    let config = locked(&root);
    let mut edit = config.edit_dataset("h", "d").unwrap();
    pbfhogg_test_scratch::refused(
        edit.rotate_primary_to_snapshot("earlier", "2026-02-01", "2026-03-01"),
        "[h.datasets.d.snapshot.earlier] already exists",
    );
    edit.rotate_primary_to_snapshot("feb", "2026-02-01", "2026-03-01")
        .unwrap();
    edit.commit().unwrap();
    let after = read(&root, "brokkr.toml");
    assert!(after.contains("# Keep this comment"), "{after}");
    assert!(after.contains("# existing archives"), "{after}");
    let config = Config::load(&root.join("brokkr.toml"), None).unwrap();
    let view = config.dataset("h", "d").unwrap().unwrap();
    assert!(view.primary.pbf.is_empty(), "{after}");
    assert_eq!(view.primary.download_date.as_deref(), Some("2026-03-01"));
    assert_eq!(
        view.snapshots["earlier"].download_date.as_deref(),
        Some("2026-01-01")
    );
    let feb = &view.snapshots["feb"];
    assert_eq!(feb.download_date.as_deref(), Some("2026-02-01"));
    assert_eq!(feb.pbf["raw"].seq, Some(10));
    assert_eq!(feb.pbf["raw"].file, "old");

    // A wholly inline dataset rotates as values, a comment on its primary
    // key moving with it.
    let (_s, root) = root_with(&[(
        "brokkr.toml",
        "[h.datasets]\nd = {\n  # the primary capture\n  pbf = { raw = { file = \"old\", seq = 10 } },\n}\n",
    )]);
    let config = locked(&root);
    let mut edit = config.edit_dataset("h", "d").unwrap();
    edit.rotate_primary_to_snapshot("feb", "2026-02-01", "2026-03-01")
        .unwrap();
    edit.commit().unwrap();
    let after = read(&root, "brokkr.toml");
    assert!(after.contains("# the primary capture"), "{after}");
    let config = Config::load(&root.join("brokkr.toml"), None).unwrap();
    let view = config.dataset("h", "d").unwrap().unwrap();
    assert!(view.primary.pbf.is_empty());
    assert_eq!(view.snapshots["feb"].pbf["raw"].seq, Some(10));
}

#[test]
fn inventory_covers_every_host_composed_datasets_file_kinds_and_inputs() {
    let (_scratch, root) = root_with(&[
        (
            "brokkr.toml",
            "include = [\"host.toml\"]\n[host.h.datasets.a.pbf.raw]\nfile = \"a\"\n[host.empty]\ndata = \"data\"\n[host.o]\ndata = \"other\"\n[host.o.datasets.c]\npath = \"pinned/tree\"\n[host.o.datasets.c.pbf.raw]\nfile = \"c\"\npath = \"not-an-input\"\n",
        ),
        (
            "host.toml",
            "[host.h.datasets.b.snapshot.s.osc.12]\nfile = \"b\"\n[host.h.datasets.b.polygon.p]\nfile = \"p.json\"\n[host.h.datasets.b.pmtiles.t]\nfile = \"t.pmtiles\"\n[[host.h.datasets.b.future]]\nfile = \"f\"\n",
        ),
    ]);
    let config = Config::load(&root.join("brokkr.toml"), None).unwrap();
    let h = config.data_dir("h").unwrap();
    let o = config.data_dir("o").unwrap();
    let mut regs: Vec<(String, std::path::PathBuf, Kind)> = config
        .registrations()
        .unwrap()
        .into_iter()
        .inspect(|r| assert!(!r.best_effort))
        .map(|r| (r.owner, r.path, r.kind))
        .collect();
    regs.sort_by(|a, b| a.1.cmp(&b.1));
    let host = |key: &str, name: &str| format!("'{key}' of host '{name}'");
    let mut want = vec![
        (host("a", "h"), h.join("a"), Kind::File),
        (host("b", "h"), h.join("b"), Kind::File),
        (host("b", "h"), h.join("f"), Kind::File),
        (host("b", "h"), h.join("p.json"), Kind::File),
        (host("b", "h"), h.join("t.pmtiles"), Kind::File),
        (host("c", "o"), o.join("c"), Kind::File),
        // A dataset-level path resolves against the project root, never a
        // host's data directory; `path` deeper in a dataset is not read.
        (host("c", "o"), config.root.join("pinned/tree"), Kind::Input),
    ];
    want.sort_by(|a, b| a.1.cmp(&b.1));
    assert_eq!(regs, want);
}

#[test]
fn snapshot_sequence_insert_never_replaces_or_creates_a_pbf() {
    let (_scratch, root) = root_with(&[(
        "brokkr.toml",
        "[h.datasets.d.snapshot.s.pbf.raw]\nfile = \"raw\" # keep\n",
    )]);
    let config = locked(&root);
    let mut edit = config.edit_dataset("h", "d").unwrap();
    pbfhogg_test_scratch::refused(
        edit.set_snapshot_pbf_seq("s", "absent", 10),
        "[h.datasets.d.snapshot.s.pbf.absent] does not exist",
    );
    pbfhogg_test_scratch::refused(
        edit.set_snapshot_pbf_seq("s", "raw", u64::MAX),
        "sequence does not fit a TOML integer",
    );
    edit.set_snapshot_pbf_seq("s", "raw", 10).unwrap();
    pbfhogg_test_scratch::refused(
        edit.set_snapshot_pbf_seq("s", "raw", 11),
        "[h.datasets.d.snapshot.s.pbf.raw] already has seq",
    );
    edit.commit().unwrap();
    assert!(read(&root, "brokkr.toml").contains("# keep"));
    let config = Config::load(&root.join("brokkr.toml"), None).unwrap();
    assert_eq!(
        config.dataset("h", "d").unwrap().unwrap().snapshots["s"].pbf["raw"].seq,
        Some(10)
    );
}

#[test]
fn replace_file_refuses_an_existing_staging_path_without_touching_it() {
    let scratch = pbfhogg_test_scratch::scratch();
    let root = std::fs::canonicalize(scratch.path()).unwrap();
    let target = root.join("brokkr.toml");
    std::fs::write(&target, "old").unwrap();
    let registered = root.join("data.bin");
    std::fs::write(&registered, "registered bytes").unwrap();
    let staging = root.join(".brokkr.toml.tmp");
    std::fs::write(&staging, "stale or registered").unwrap();
    let replace = |hook: &dyn Fn() -> Result<(), crate::Error>| {
        crate::registry::replace_file(&target, b"new", hook)
    };
    pbfhogg_test_scratch::refused(
        replace(&|| Ok(())),
        "already exists; refusing to overwrite it",
    );
    assert_eq!(std::fs::read(&staging).unwrap(), b"stale or registered");
    std::fs::remove_file(&staging).unwrap();
    std::os::unix::fs::symlink(&registered, &staging).unwrap();
    pbfhogg_test_scratch::refused(
        replace(&|| Ok(())),
        "already exists; refusing to overwrite it",
    );
    assert_eq!(std::fs::read(&registered).unwrap(), b"registered bytes");
    assert_eq!(std::fs::read(&target).unwrap(), b"old");
    std::fs::remove_file(&staging).unwrap();
    // A refusal just before the rename leaves the target and removes the
    // staged file.
    pbfhogg_test_scratch::refused(
        replace(&|| Err(crate::Error::message("late refusal"))),
        "late refusal",
    );
    assert_eq!(std::fs::read(&target).unwrap(), b"old");
    assert!(!staging.exists());
    assert_eq!(replace(&|| Ok(())).unwrap(), crate::Publication::Durable);
    assert_eq!(std::fs::read(&target).unwrap(), b"new");
    assert!(!staging.exists());
}
