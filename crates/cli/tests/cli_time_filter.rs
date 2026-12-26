//! CLI-driven integration tests for `pbfhogg time-filter`.
//!
//! Replaces the removed library-API `time_filter.rs` test. Fixture PBFs
//! are built with the stable-allowlist writer helpers; the
//! `time-filter` command runs via the compiled `pbfhogg` binary
//! through `CliInvoker`; output is verified by reading the
//! resulting PBF with the stable-allowlist reader helpers, with
//! the stats summary inspected through stderr, where the CLI's
//! diagnostics go. No imports from `pbfhogg::subset` -
//! a rewrite of `crates/lib/src/commands/time_filter/` cannot break these
//! tests by type changes alone.

#![allow(clippy::unwrap_used)]

use std::path::Path;

use crate::common::read_header;
use crate::invoker::CliInvoker;
use pbfhogg::write::{BlockBuilder, HeaderBuilder, MemberData, Metadata, PbfWriter};
use pbfhogg::{Compression, MemberId};

#[derive(Debug, Clone, PartialEq, Eq)]
struct NodeSnapshot {
    id: i64,
    version: i32,
    milli_timestamp: i64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct WaySnapshot {
    id: i64,
    version: i32,
    refs: Vec<i64>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct RelationSnapshot {
    id: i64,
    version: i32,
    member_count: usize,
}

/// Invoke `pbfhogg time-filter <input> -o <output> <cutoff>` and
/// assert success. Returns the captured stderr (which carries the
/// stats summary line) so the caller can pin counter values.
fn run_time_filter(input: &Path, output: &Path, cutoff: i64) -> String {
    let invocation_scratch = pbfhogg_test_scratch::scratch();
    let out = CliInvoker::new(&invocation_scratch)
        .arg("time-filter")
        .arg(input)
        .arg("-o")
        .arg(output)
        .arg(cutoff.to_string())
        .assert_success();
    out.stderr_str()
}

#[test]
fn snapshot_keeps_latest_version_at_cutoff() {
    let dir = crate::common::test_scratch();
    let input = dir.path().join("history.osm.pbf");
    let output = dir.path().join("snapshot.osm.pbf");

    write_history_input(&input);
    run_time_filter(&input, &output, 250);

    let nodes = read_nodes_with_metadata(&output);
    assert_eq!(
        nodes,
        vec![
            NodeSnapshot {
                id: 1,
                version: 2,
                milli_timestamp: 200_000
            },
            NodeSnapshot {
                id: 3,
                version: 1,
                milli_timestamp: 50_000
            },
        ]
    );
}

/// Seconds before 1970 are an argument like any other, not a flag, and name
/// the same second as its date does.
#[test]
fn a_cutoff_before_1970_is_taken_in_either_spelling() {
    let dir = crate::common::test_scratch();
    let input = dir.path().join("history.osm.pbf");
    let mut bb = BlockBuilder::new();
    for (version, second) in [(1, -2), (2, -1), (3, 0)] {
        bb.add_node(
            1,
            100_000_000,
            200_000_000,
            std::iter::empty::<(&str, &str)>(),
            Some(&Metadata {
                version,
                timestamp: second,
                changeset: 1,
                uid: 1,
                user: "u",
                visible: true,
            }),
        );
    }
    let mut writer = PbfWriter::new(std::fs::File::create(&input).unwrap(), Compression::None);
    let header = HeaderBuilder::new()
        .sorted()
        .historical()
        .replication_timestamp(100)
        .replication_sequence_number(7)
        .build()
        .unwrap();
    writer.write_header(&header).unwrap();
    writer
        .write_primitive_block(bb.take().unwrap().unwrap())
        .unwrap();
    writer.flush().unwrap();

    for (name, cutoff) in [("seconds", "-1"), ("date", "1969-12-31T23:59:59Z")] {
        let output = dir.path().join(format!("{name}.osm.pbf"));
        let invocation_scratch = pbfhogg_test_scratch::scratch();
        CliInvoker::new(&invocation_scratch)
            .arg("time-filter")
            .arg(&input)
            .arg("-o")
            .arg(&output)
            .arg(cutoff)
            .assert_success();
        assert_eq!(
            read_nodes_with_metadata(&output),
            vec![NodeSnapshot {
                id: 1,
                version: 2,
                milli_timestamp: -1000
            }],
            "{cutoff}"
        );
        let header = read_header(&output);
        assert_eq!(header.osmosis_replication_timestamp(), Some(-1), "{cutoff}");
        assert_eq!(
            header.osmosis_replication_sequence_number(),
            None,
            "{cutoff}"
        );
    }
}

#[test]
fn snapshot_omits_objects_deleted_at_cutoff() {
    let dir = crate::common::test_scratch();
    let input = dir.path().join("history.osm.pbf");
    let output = dir.path().join("snapshot.osm.pbf");

    write_history_input(&input);
    run_time_filter(&input, &output, 350);

    let nodes = read_nodes_with_metadata(&output);
    assert_eq!(
        nodes,
        vec![NodeSnapshot {
            id: 3,
            version: 1,
            milli_timestamp: 50_000
        }]
    );
}

#[test]
fn output_header_replication_timestamp_is_cutoff() {
    let dir = crate::common::test_scratch();
    let input = dir.path().join("history.osm.pbf");
    let output = dir.path().join("snapshot.osm.pbf");

    write_history_input(&input);
    run_time_filter(&input, &output, 123);

    let header = read_header(&output);
    assert_eq!(header.osmosis_replication_timestamp(), Some(123));
    assert!(header.is_sorted(), "sorted flag should be preserved");
}

/// apply-changes refuses a history base (it would replace every version of a
/// changed object), and time-filter is the way to a base it takes: its output
/// is a snapshot and does not declare `HistoricalInformation`. On that
/// snapshot a hidden `<modify>` removes its object, and the hidden node needs
/// no coordinates.
#[test]
fn a_time_filter_snapshot_of_a_history_file_is_an_apply_changes_base() {
    let invocation_scratch = pbfhogg_test_scratch::scratch();
    let dir = crate::common::test_scratch();
    let history = dir.path().join("history.osm.pbf");
    let snapshot = dir.path().join("snapshot.osm.pbf");
    let osc = dir.path().join("hide.osc");
    let output = dir.path().join("applied.osm.pbf");
    write_history_input(&history);
    std::fs::write(
        &osc,
        r#"<?xml version="1.0" encoding="UTF-8"?>
<osmChange version="0.6">
  <modify>
    <node id="3" version="2" visible="false"><tag k="a" v="b"/></node>
  </modify>
</osmChange>"#,
    )
    .expect("write osc");
    let apply = |base: &Path, osc: &Path| {
        CliInvoker::new(&invocation_scratch)
            .arg("apply-changes")
            .arg(base)
            .arg(osc)
            .arg("-o")
            .arg(&output)
            .run()
    };

    let refused = apply(&history, &osc);
    assert_eq!(refused.status.code(), Some(2), "{}", refused.stderr_str());
    assert!(
        refused.stderr_str().contains("HistoricalInformation"),
        "{}",
        refused.stderr_str()
    );
    assert!(
        refused.stderr_str().contains("pbfhogg time-filter"),
        "the advice is the snapshot; {}",
        refused.stderr_str()
    );
    assert!(!output.exists(), "a refused apply-changes published output");
    CliInvoker::new(&invocation_scratch)
        .args(["tags-filter", "-o"])
        .arg(&output)
        .arg(&history)
        .arg("a=b")
        .assert_refused("HistoricalInformation")
        .assert_stderr_contains("pass --omit-referenced (-R)");

    run_time_filter(&history, &snapshot, 250);
    assert!(!read_header(&snapshot).has_historical_information());

    let expected = vec![NodeSnapshot {
        id: 1,
        version: 2,
        milli_timestamp: 200_000,
    }];
    let applied = apply(&snapshot, &osc);
    assert!(applied.status.success(), "{}", applied.stderr_str());
    assert_eq!(read_nodes_with_metadata(&output), expected);

    // The same coordinate-less hidden change, re-emitted by merge-changes
    // (streaming and simplify) and by OSC tags-filter first, applies to the
    // same answer.
    for (name, args) in [
        ("merge", vec!["merge-changes"]),
        ("simplify", vec!["merge-changes", "--simplify"]),
        ("filter", vec!["tags-filter", "--input-kind", "osc", "a=b"]),
    ] {
        let re_emitted = dir.path().join(format!("{name}.osc.gz"));
        let (command, rest) = args.split_first().expect("a command");
        let mut cli = CliInvoker::new(&invocation_scratch).arg(command);
        if *command == "tags-filter" {
            cli = cli.arg(&osc).args(rest);
        } else {
            cli = cli.args(rest).arg(&osc);
        }
        cli.arg("-o").arg(&re_emitted).assert_success();
        std::fs::remove_file(&output).expect("remove the previous output");
        let applied = apply(&snapshot, &re_emitted);
        assert!(applied.status.success(), "{name}: {}", applied.stderr_str());
        assert_eq!(read_nodes_with_metadata(&output), expected, "{name}");
    }
}

#[test]
fn snapshot_path_filters_non_history_input() {
    let dir = crate::common::test_scratch();
    let input = dir.path().join("snapshot_input.osm.pbf");
    let output = dir.path().join("snapshot_output.osm.pbf");

    write_snapshot_input(&input);
    let stderr = run_time_filter(&input, &output, 250);

    // The CLI emits the TimeFilterStats summary on stderr via
    // `write_summary`. Pin the substrings for the five counters
    // the library test pinned by direct field access.
    assert!(
        stderr.contains("8 versions scanned"),
        "stats line missing 'versions_seen=8'; stderr =\n{stderr}",
    );
    assert!(
        stderr.contains("6 <= cutoff"),
        "stats line missing 'versions_before_cutoff=6'; stderr =\n{stderr}",
    );
    assert!(
        stderr.contains("4 elements written"),
        "stats line missing 'elements_written=4'; stderr =\n{stderr}",
    );
    assert!(
        stderr.contains("2 deleted at cutoff"),
        "stats line missing 'dropped_deleted=2'; stderr =\n{stderr}",
    );
    assert!(
        stderr.contains("2 without version <= cutoff"),
        "stats line missing 'dropped_no_snapshot_version=2'; stderr =\n{stderr}",
    );

    let nodes = read_nodes_with_metadata(&output);
    assert_eq!(
        nodes,
        vec![
            NodeSnapshot {
                id: 1,
                version: 1,
                milli_timestamp: 100_000,
            },
            NodeSnapshot {
                id: 4,
                version: 2,
                milli_timestamp: 250_000,
            },
        ]
    );

    let (ways, relations) = read_ways_and_relations(&output);
    assert_eq!(
        ways,
        vec![WaySnapshot {
            id: 10,
            version: 3,
            refs: vec![1, 4],
        }]
    );
    assert_eq!(
        relations,
        vec![RelationSnapshot {
            id: 100,
            version: 2,
            member_count: 1,
        }]
    );

    let header = read_header(&output);
    assert_eq!(header.osmosis_replication_timestamp(), Some(250));
    assert!(header.is_sorted(), "sorted flag should be preserved");
    assert!(
        !header.has_historical_information(),
        "snapshot-path output must stay non-historical"
    );
}

#[test]
fn snapshot_ways_and_relations() {
    let dir = crate::common::test_scratch();
    let input = dir.path().join("history.osm.pbf");
    let output = dir.path().join("snapshot.osm.pbf");

    write_history_with_ways_and_relations(&input);
    run_time_filter(&input, &output, 250);

    let (ways, relations) = read_ways_and_relations(&output);
    assert_eq!(
        ways,
        vec![WaySnapshot {
            id: 10,
            version: 2,
            refs: vec![1, 2, 3],
        }]
    );
    assert_eq!(
        relations,
        vec![RelationSnapshot {
            id: 100,
            version: 1,
            member_count: 1,
        }]
    );
}

// ---------------------------------------------------------------------------
// Fixture builders (allowlist-only)
// ---------------------------------------------------------------------------

pub(crate) fn write_history_input(path: &Path) {
    let file = std::fs::File::create(path).expect("create file");
    let buf = std::io::BufWriter::with_capacity(256 * 1024, file);
    let mut writer = PbfWriter::new(buf, Compression::default());
    let header = HeaderBuilder::new()
        .sorted()
        .historical()
        .replication_timestamp(9_999)
        .build()
        .expect("build header");
    writer.write_header(&header).expect("write header");

    let mut bb = BlockBuilder::new();
    let m1 = Metadata {
        version: 1,
        timestamp: 100,
        changeset: 10,
        uid: 1,
        user: "u",
        visible: true,
    };
    let m2 = Metadata {
        version: 2,
        timestamp: 200,
        changeset: 11,
        uid: 1,
        user: "u",
        visible: true,
    };
    let m3 = Metadata {
        version: 3,
        timestamp: 300,
        changeset: 12,
        uid: 1,
        user: "u",
        visible: false,
    };
    let m4 = Metadata {
        version: 1,
        timestamp: 50,
        changeset: 20,
        uid: 2,
        user: "v",
        visible: true,
    };

    bb.add_node(1, 10, 10, std::iter::empty::<(&str, &str)>(), Some(&m1));
    bb.add_node(1, 11, 11, std::iter::empty::<(&str, &str)>(), Some(&m2));
    bb.add_node(1, 12, 12, std::iter::empty::<(&str, &str)>(), Some(&m3));
    bb.add_node(3, 33, 33, std::iter::empty::<(&str, &str)>(), Some(&m4));

    if let Some(bytes) = bb.take().expect("take") {
        writer.write_primitive_block(bytes).expect("write block");
    }
    writer.flush().expect("flush");
}

// ---------------------------------------------------------------------------
// Metadata-stripped input
// ---------------------------------------------------------------------------

/// Write a sorted snapshot PBF whose elements carry NO metadata at all -
/// what `osmium --drop-metadata` and several pbfhogg write paths
/// produce.
fn write_metadata_stripped_input(path: &Path) {
    let file = std::fs::File::create(path).expect("create file");
    let buf = std::io::BufWriter::with_capacity(256 * 1024, file);
    let mut writer = PbfWriter::new(buf, Compression::default());
    let header = HeaderBuilder::new().sorted().build().expect("build header");
    writer.write_header(&header).expect("write header");

    let mut bb = BlockBuilder::new();
    bb.add_node(1, 10, 10, [("name", "a")], None);
    bb.add_node(2, 20, 20, [("name", "b")], None);
    if let Some(bytes) = bb.take().expect("take") {
        writer.write_primitive_block(bytes).expect("write block");
    }
    writer.flush().expect("flush");
}

/// `time-filter` must refuse an input whose elements carry no
/// timestamps rather than silently filtering nothing.
///
/// Every timestamp accessor used to end in `unwrap_or(0)`. Zero is at or
/// below every plausible cutoff, so `snapshot_gate` kept every element
/// and counted it in `versions_before_cutoff` - and the command printed
/// "N versions scanned, N <= cutoff, N elements written" having applied
/// no filtering whatsoever. Success plus a full copy of the input is the
/// worst possible failure mode here, because nothing downstream can tell
/// it apart from a cutoff that genuinely kept everything.
#[test]
fn time_filter_refuses_metadata_stripped_input() {
    let invocation_scratch = pbfhogg_test_scratch::scratch();
    let dir = crate::common::test_scratch();
    let input = dir.path().join("stripped.osm.pbf");
    let output = dir.path().join("out.osm.pbf");
    write_metadata_stripped_input(&input);

    let out = CliInvoker::new(&invocation_scratch)
        .arg("time-filter")
        .arg(&input)
        .arg("-o")
        .arg(&output)
        .arg("250")
        .assert_failed();
    let stderr = out.stderr_str();
    assert!(
        stderr.contains("carries no timestamp"),
        "error must name the missing timestamp; stderr:\n{stderr}"
    );
    // Naming the element is what makes the error actionable.
    assert!(
        stderr.contains("node 1"),
        "error must name the offending element; stderr:\n{stderr}"
    );
}

/// A dense node added without metadata to a block whose other nodes carry
/// it is stored as an all-zero slot: no version, timestamp 0. The group
/// has a timestamp column, but this node claims no timestamp, and it is
/// refused like a stripped input rather than kept as the epoch - on the
/// snapshot and the history path alike.
#[test]
fn time_filter_refuses_a_dense_padding_slot() {
    let dir = crate::common::test_scratch();
    for history in [false, true] {
        let input = dir.path().join(format!("padding-{history}.osm.pbf"));
        let file = std::fs::File::create(&input).expect("create file");
        let mut writer = PbfWriter::new(std::io::BufWriter::new(file), Compression::default());
        let mut header = HeaderBuilder::new().sorted();
        if history {
            header = header.historical();
        }
        writer
            .write_header(&header.build().expect("build header"))
            .expect("write header");
        let mut bb = BlockBuilder::new();
        bb.add_node(1, 10, 10, [], Some(&snapshot_meta(1, 100, true)));
        bb.add_node(2, 20, 20, [], None);
        let bytes = bb.take().expect("take").expect("block");
        writer.write_primitive_block(bytes).expect("write block");
        writer.flush().expect("flush");
        let output = dir.path().join(format!("padding-{history}.out.osm.pbf"));
        let invocation_scratch = pbfhogg_test_scratch::scratch();
        let out = CliInvoker::new(&invocation_scratch)
            .arg("time-filter")
            .arg(&input)
            .arg("-o")
            .arg(&output)
            .arg("250")
            .assert_failed();
        let stderr = out.stderr_str();
        assert!(
            stderr.contains("node 2 carries no timestamp"),
            "the refusal names the padding node; stderr:\n{stderr}"
        );
        assert!(!output.exists(), "a refused run publishes nothing");
    }
}

/// The padding rule refuses only the zero of a versionless slot: a
/// versioned node at the epoch and a versionless node with a non-zero
/// timestamp both claim their timestamps and are kept below the cutoff.
#[test]
fn dense_timestamps_claimed_by_value_or_version_are_kept() {
    let dir = crate::common::test_scratch();
    for history in [false, true] {
        let input = dir.path().join(format!("claimed-{history}.osm.pbf"));
        let output = dir.path().join(format!("claimed-{history}.out.osm.pbf"));
        write_node_blocks(&input, history, true, &[&[(1, 1, 0), (2, 0, 100)]]);
        run_time_filter(&input, &output, 250);
        let kept: Vec<(i64, Option<i64>)> = crate::common::read_in_file_order(&output)
            .into_iter()
            .filter_map(|e| match e {
                crate::common::NormalizedElement::Node(n) => {
                    Some((n.id, n.meta.as_ref().and_then(|m| m.milli_timestamp)))
                }
                _ => None,
            })
            .collect();
        assert_eq!(
            kept,
            vec![(1, Some(0)), (2, Some(100_000))],
            "history={history}"
        );
    }
}

/// A timestamp whose scaling to milliseconds overflows `i64` is refused,
/// naming the node. Wrapped, 2^61 + 1 seconds at the default granularity is
/// 1000 ms and was kept below the cutoff; 2^61 alone wraps to 0, which on a
/// versionless slot read as padding and was refused as a missing timestamp.
#[test]
fn time_filter_refuses_a_timestamp_whose_scaling_overflows() {
    let dir = crate::common::test_scratch();
    for history in [false, true] {
        for (version, timestamp) in [(1, (1_i64 << 61) + 1), (0, 1_i64 << 61)] {
            let input = dir
                .path()
                .join(format!("overflow-{history}-{version}.osm.pbf"));
            let output = dir
                .path()
                .join(format!("overflow-{history}-{version}.out.osm.pbf"));
            write_node_blocks(
                &input,
                history,
                true,
                &[&[(1, 1, 100), (2, version, timestamp)]],
            );
            let invocation_scratch = pbfhogg_test_scratch::scratch();
            let out = CliInvoker::new(&invocation_scratch)
                .arg("time-filter")
                .arg(&input)
                .arg("-o")
                .arg(&output)
                .arg("250")
                .assert_failed();
            let stderr = out.stderr_str();
            assert!(
                stderr.contains("node 2") && stderr.contains("overflows i64 milliseconds"),
                "history={history} version={version}; stderr:\n{stderr}"
            );
            assert!(!output.exists(), "a refused run publishes nothing");
        }
    }
}

fn snapshot_meta(version: i32, timestamp: i64, visible: bool) -> Metadata<'static> {
    Metadata {
        version,
        timestamp,
        changeset: 10_000 + i64::from(version),
        uid: 7,
        user: "snapshot",
        visible,
    }
}

pub(crate) fn write_snapshot_input(path: &Path) {
    let file = std::fs::File::create(path).expect("create file");
    let buf = std::io::BufWriter::with_capacity(256 * 1024, file);
    let mut writer = PbfWriter::new(buf, Compression::default());
    let header = HeaderBuilder::new()
        .sorted()
        .replication_timestamp(9_999)
        .build()
        .expect("build header");
    writer.write_header(&header).expect("write header");

    let mut bb = BlockBuilder::new();

    bb.add_node(
        1,
        10,
        10,
        [("name", "keep")],
        Some(&snapshot_meta(1, 100, true)),
    );
    bb.add_node(
        2,
        20,
        20,
        [("name", "too-new")],
        Some(&snapshot_meta(1, 260, true)),
    );
    if let Some(bytes) = bb.take().expect("take") {
        writer.write_primitive_block(bytes).expect("write block");
    }

    bb.add_node(
        3,
        30,
        30,
        [("name", "deleted")],
        Some(&snapshot_meta(1, 200, false)),
    );
    bb.add_node(
        4,
        40,
        40,
        [("name", "edge")],
        Some(&snapshot_meta(2, 250, true)),
    );
    if let Some(bytes) = bb.take().expect("take") {
        writer.write_primitive_block(bytes).expect("write block");
    }

    bb.add_way(
        10,
        [("highway", "service")],
        &[1, 4],
        Some(&snapshot_meta(3, 200, true)),
    );
    bb.add_way(
        11,
        [("highway", "residential")],
        &[2, 4],
        Some(&snapshot_meta(1, 300, true)),
    );
    if let Some(bytes) = bb.take().expect("take") {
        writer.write_primitive_block(bytes).expect("write block");
    }

    bb.add_relation(
        100,
        [("type", "multipolygon")],
        &[MemberData {
            id: MemberId::Way(10),
            role: "outer",
        }],
        Some(&snapshot_meta(2, 225, true)),
    );
    bb.add_relation(
        101,
        [("type", "site")],
        &[MemberData {
            id: MemberId::Node(3),
            role: "label",
        }],
        Some(&snapshot_meta(1, 240, false)),
    );
    if let Some(bytes) = bb.take().expect("take") {
        writer.write_primitive_block(bytes).expect("write block");
    }

    writer.flush().expect("flush");
}

fn write_history_with_ways_and_relations(path: &Path) {
    let file = std::fs::File::create(path).expect("create file");
    let buf = std::io::BufWriter::with_capacity(256 * 1024, file);
    let mut writer = PbfWriter::new(buf, Compression::default());
    let header = HeaderBuilder::new()
        .sorted()
        .historical()
        .build()
        .expect("build header");
    writer.write_header(&header).expect("write header");

    let mut bb = BlockBuilder::new();

    // Way 10: v1 at t=100, v2 at t=200, v3 (deleted) at t=300
    let w1 = Metadata {
        version: 1,
        timestamp: 100,
        changeset: 10,
        uid: 1,
        user: "u",
        visible: true,
    };
    let w2 = Metadata {
        version: 2,
        timestamp: 200,
        changeset: 11,
        uid: 1,
        user: "u",
        visible: true,
    };
    let w3 = Metadata {
        version: 3,
        timestamp: 300,
        changeset: 12,
        uid: 1,
        user: "u",
        visible: false,
    };
    bb.add_way(10, std::iter::empty::<(&str, &str)>(), &[1, 2], Some(&w1));
    if let Some(bytes) = bb.take().expect("take") {
        writer.write_primitive_block(bytes).expect("write block");
    }
    bb.add_way(
        10,
        std::iter::empty::<(&str, &str)>(),
        &[1, 2, 3],
        Some(&w2),
    );
    if let Some(bytes) = bb.take().expect("take") {
        writer.write_primitive_block(bytes).expect("write block");
    }
    bb.add_way(10, std::iter::empty::<(&str, &str)>(), &[], Some(&w3));
    if let Some(bytes) = bb.take().expect("take") {
        writer.write_primitive_block(bytes).expect("write block");
    }

    // Relation 100: v1 at t=150
    let r1 = Metadata {
        version: 1,
        timestamp: 150,
        changeset: 30,
        uid: 2,
        user: "v",
        visible: true,
    };
    bb.add_relation(
        100,
        [("type", "multipolygon")],
        &[MemberData {
            id: MemberId::Way(10),
            role: "outer",
        }],
        Some(&r1),
    );
    if let Some(bytes) = bb.take().expect("take") {
        writer.write_primitive_block(bytes).expect("write block");
    }
    writer.flush().expect("flush");
}

// ---------------------------------------------------------------------------
// Allowlist readers
// ---------------------------------------------------------------------------

/// The claimed version of an element that must claim one.
fn claimed_version(meta: Option<&crate::common::NormalizedMeta>, what: &str) -> i32 {
    meta.and_then(|m| m.version)
        .unwrap_or_else(|| panic!("{what} claims no version"))
}

/// Every node in file order, through the shared oracle, with the version
/// and timestamp the cutoff decides on. Narrower than the element on
/// purpose: these tests are about which versions survive; element fidelity
/// through a rewrite is the other commands' oracle tests' subject.
fn read_nodes_with_metadata(path: &Path) -> Vec<NodeSnapshot> {
    use crate::common::NormalizedElement;
    crate::common::read_in_file_order(path)
        .into_iter()
        .filter_map(|e| match e {
            NormalizedElement::Node(n) => {
                let what = format!("node {}", n.id);
                Some(NodeSnapshot {
                    id: n.id,
                    version: claimed_version(n.meta.as_ref(), &what),
                    milli_timestamp: n
                        .meta
                        .as_ref()
                        .and_then(|m| m.milli_timestamp)
                        .unwrap_or_else(|| panic!("{what} claims no timestamp")),
                })
            }
            _ => None,
        })
        .collect()
}

/// Every way and relation in file order, through the shared oracle.
fn read_ways_and_relations(path: &Path) -> (Vec<WaySnapshot>, Vec<RelationSnapshot>) {
    use crate::common::NormalizedElement;
    let mut ways = Vec::new();
    let mut relations = Vec::new();
    for e in crate::common::read_in_file_order(path) {
        match e {
            NormalizedElement::Way(w) => ways.push(WaySnapshot {
                id: w.id,
                version: claimed_version(w.meta.as_ref(), &format!("way {}", w.id)),
                refs: w.refs,
            }),
            NormalizedElement::Relation(r) => relations.push(RelationSnapshot {
                id: r.id,
                version: claimed_version(r.meta.as_ref(), &format!("relation {}", r.id)),
                member_count: r.members.len(),
            }),
            NormalizedElement::Node(_) => {}
        }
    }
    (ways, relations)
}

// ---------------------------------------------------------------------------
// The sorted claim, checked while reading
// ---------------------------------------------------------------------------

/// A file declaring `Sort.Type_then_ID` (and `HistoricalInformation` when
/// `history`) whose node blobs hold `blocks` in order, each node
/// `(id, version, timestamp)`, with or without indexdata.
fn write_node_blocks(path: &Path, history: bool, indexed: bool, blocks: &[&[(i64, i32, i64)]]) {
    let file = std::fs::File::create(path).expect("create file");
    let mut writer = PbfWriter::new(std::io::BufWriter::new(file), Compression::default());
    let mut header = HeaderBuilder::new().sorted();
    if history {
        header = header.historical();
    }
    writer
        .write_header(&header.build().expect("build header"))
        .expect("write header");
    let mut bb = BlockBuilder::new();
    for block in blocks {
        for &(id, version, timestamp) in *block {
            bb.add_node(
                id,
                10,
                10,
                [],
                Some(&snapshot_meta(version, timestamp, true)),
            );
        }
        let bytes = bb.take().expect("take").expect("block");
        if indexed {
            writer.write_primitive_block(bytes).expect("write block");
        } else {
            writer
                .write_primitive_block_no_indexdata(bytes)
                .expect("write block");
        }
    }
    writer.flush().expect("flush");
}

fn assert_time_filter_refuses(input: &Path, needle: &str) -> String {
    let invocation_scratch = pbfhogg_test_scratch::scratch();
    let output = input.with_extension("out.pbf");
    let out = CliInvoker::new(&invocation_scratch)
        .arg("time-filter")
        .arg(input)
        .arg("-o")
        .arg(&output)
        .arg("1000")
        .assert_failed();
    let stderr = out.stderr_str();
    assert!(
        stderr.contains(needle),
        "wanted {needle:?}; stderr:\n{stderr}"
    );
    assert!(
        stderr.contains(&input.display().to_string()),
        "the refusal names the input; stderr:\n{stderr}"
    );
    assert!(!output.exists(), "a refused run publishes nothing");
    stderr
}

/// The history path groups versions by contiguous ID, believing the sorted
/// header: node 2 coming back after node 1 used to be written twice. It is
/// refused as unsorted, with the repair named, on indexed and unindexed
/// input alike (neither path reads indexdata).
#[test]
fn history_path_refuses_an_object_out_of_order() {
    let dir = crate::common::test_scratch();
    for indexed in [true, false] {
        let input = dir
            .path()
            .join(format!("history-unsorted-{indexed}.osm.pbf"));
        write_node_blocks(
            &input,
            true,
            indexed,
            &[&[(2, 1, 100)], &[(1, 1, 100), (2, 2, 200)]],
        );
        let stderr = assert_time_filter_refuses(&input, "node 1 follows node 2");
        assert!(stderr.contains("sort --distrust-metadata"), "{stderr}");
    }
}

/// Within one object the history path keeps the last version at or before
/// the cutoff in input order, so a version descent used to pick the older
/// version silently, and a repeated version the later of two records.
#[test]
fn history_path_refuses_versions_out_of_order() {
    let dir = crate::common::test_scratch();
    // Version 0 claims no version, so it cannot be ordered against the 1.
    for (name, versions) in [
        ("descending", [2, 1]),
        ("repeated", [2, 2]),
        ("unversioned", [0, 1]),
    ] {
        let input = dir.path().join(format!("history-{name}.osm.pbf"));
        let block = [(7, versions[0], 100), (7, versions[1], 200)];
        write_node_blocks(&input, true, true, &[&block]);
        assert_time_filter_refuses(&input, "versions must be strictly ascending");
    }
}

/// An object's versions are checked across a blob seam as within a blob,
/// against the last record's version whether or not it was at or before
/// the cutoff, and the refusal names the blob holding the version that
/// fails to ascend (blob 0 is the header).
#[test]
fn history_path_refuses_versions_out_of_order_across_a_blob_seam() {
    let dir = crate::common::test_scratch();
    for (name, left) in [("eligible", 100), ("past the cutoff", 2000)] {
        let input = dir.path().join(format!("history-seam-{left}.osm.pbf"));
        write_node_blocks(
            &input,
            true,
            true,
            &[&[(5, 1, 100), (7, 2, left)], &[(7, 2, 3000)]],
        );
        let stderr = assert_time_filter_refuses(&input, "node 7 has version 2 after version 2");
        assert!(
            stderr.contains(", blob 2, at byte offset"),
            "{name}: {stderr}"
        );
    }
}

/// The snapshot path filters each block on its own and carries the sorted
/// claim into the output: a descent across blocks or inside one is refused
/// as unsorted, and an object twice in a non-history file (both occurrences
/// used to be written) is refused as such, whatever the gate keeps.
#[test]
fn snapshot_path_refuses_disorder_and_duplicates() {
    let dir = crate::common::test_scratch();
    type Blocks<'a> = &'a [&'a [(i64, i32, i64)]];
    let cases: [(&str, Blocks<'_>, &str); 4] = [
        (
            "across",
            &[&[(2, 1, 100)], &[(1, 1, 100)]],
            "node 1 follows node 2",
        ),
        (
            "inside",
            &[&[(2, 1, 100), (1, 1, 100)]],
            "node 1 follows node 2",
        ),
        // Both versions are past the cutoff, so the gate keeps neither.
        (
            "dropped",
            &[&[(3, 1, 5_000)], &[(1, 1, 5_000)]],
            "node 1 follows node 3",
        ),
        (
            "duplicate",
            &[&[(1, 1, 100)], &[(1, 2, 200)]],
            "appears more than once",
        ),
    ];
    for (name, blocks, needle) in cases {
        let input = dir.path().join(format!("snapshot-{name}.osm.pbf"));
        write_node_blocks(&input, false, true, blocks);
        assert_time_filter_refuses(&input, needle);
    }
}

/// The passing counterpart: a sorted history input without any indexdata,
/// several versions per object, filters as the indexed one does.
#[test]
fn unindexed_sorted_history_input_still_filters() {
    let dir = crate::common::test_scratch();
    let input = dir.path().join("unindexed-history.osm.pbf");
    write_node_blocks(
        &input,
        true,
        false,
        &[&[(1, 1, 100), (1, 2, 200)], &[(1, 3, 2_000), (2, 1, 100)]],
    );
    let output = dir.path().join("out.osm.pbf");
    run_time_filter(&input, &output, 1000);
    assert_eq!(
        read_nodes_with_metadata(&output),
        vec![
            NodeSnapshot {
                id: 1,
                version: 2,
                milli_timestamp: 200_000
            },
            NodeSnapshot {
                id: 2,
                version: 1,
                milli_timestamp: 100_000
            },
        ]
    );
}
