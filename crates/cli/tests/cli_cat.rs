//! CLI-driven integration tests for `pbfhogg cat`.
//!
//! Replaces the removed library-API `cat.rs` test. Fixture PBFs are
//! written via the stable-allowlist writers; `cat` runs through
//! `CliInvoker`; output is verified by reading the resulting
//! PBF with the stable-allowlist readers, with stats inspected
//! through stderr (`CatStats::write_summary`). No imports from
//! `pbfhogg::transform` - a rewrite of `crates/lib/src/commands/cat/` cannot
//! break these tests by type changes alone.

#![allow(clippy::unwrap_used)]

use std::path::Path;

use crate::common::{
    NormalizedMeta, NormalizedPbf, TestMember, TestMeta, TestNode, TestRelation, TestWay,
    generate_nodes, generate_ways, node_ids_with_coords as node_ids, read_all_elements_with_coords,
    read_normalized, relation_ids_with_coords as relation_ids, way_ids_with_coords as way_ids,
    write_multi_block_test_pbf, write_test_pbf,
};
use crate::invoker::CliInvoker;
use crate::invoker::{EXIT_FAILED, EXIT_USAGE};
use pbfhogg::MemberId;

/// Invoke `pbfhogg cat <inputs...> -o <output> [--type T] [--clean A]...
/// [--direct-io] [--force]` and assert success. Returns the captured
/// `CliOutput` so callers can inspect stderr for stats and stdout if needed.
/// `--force` is passed only with `--type`: plain cat and `--clean` without
/// `--type` never refuse unindexed input, so they refuse `--force`.
///
/// `clean_attrs` is the list of `--clean <name>` flags to pass; passing
/// `&[]` is equivalent to `CleanAttrs::default()` (no fields cleaned).
fn run_cat(
    inputs: &[&Path],
    output: &Path,
    type_filter: Option<&str>,
    clean_attrs: &[&str],
    direct_io: bool,
) -> crate::invoker::CliOutput {
    let invocation_scratch = pbfhogg_test_scratch::scratch();
    let mut cli = CliInvoker::new(&invocation_scratch).arg("cat");
    for input in inputs {
        cli = cli.arg(*input);
    }
    cli = cli.arg("-o").arg(output);
    if let Some(types) = type_filter {
        cli = cli.arg("--type").arg(types);
    }
    for attr in clean_attrs {
        cli = cli.arg("--clean").arg(*attr);
    }
    if direct_io {
        // The witness stream: `direct_markers(output)` holds it afterwards.
        let markers = direct_markers(output);
        std::fs::write(&markers, []).expect("create the marker file");
        cli = cli.marker_fifo(markers).arg("--direct-io");
    }
    if type_filter.is_some() {
        cli = cli.arg("--force");
    }
    cli.run()
}

/// Where [`run_cat`] puts the marker stream of a `--direct-io` run.
fn direct_markers(output: &Path) -> std::path::PathBuf {
    output.with_extension("markers")
}

#[test]
fn cat_passthrough_buffered() {
    let dir = crate::common::test_scratch();
    let input = dir.path().join("input.osm.pbf");
    let output = dir.path().join("output.osm.pbf");

    write_test_pbf(
        &input,
        &[
            TestNode {
                id: 1,
                lat: 100_000_000,
                lon: 200_000_000,
                tags: vec![("name", "a")],
                meta: None,
            },
            TestNode {
                id: 2,
                lat: 110_000_000,
                lon: 210_000_000,
                tags: vec![("name", "b")],
                meta: None,
            },
        ],
        &[TestWay {
            id: 10,
            refs: vec![1, 2],
            tags: vec![("highway", "path")],
            meta: None,
        }],
        &[TestRelation {
            id: 20,
            members: vec![TestMember {
                id: MemberId::Way(10),
                role: "outer",
            }],
            tags: vec![("type", "multipolygon")],
            meta: None,
        }],
    );

    let out = run_cat(&[&input], &output, None, &[], false);
    assert!(
        out.status.success(),
        "cat failed; stderr:\n{}",
        out.stderr_str()
    );
    // Passthrough path summary: "{N} blobs passed through"
    assert!(
        out.stderr_str().contains("blobs passed through"),
        "stderr missing passthrough summary; stderr:\n{}",
        out.stderr_str(),
    );

    let contents = read_all_elements_with_coords(&output);
    assert_eq!(contents.nodes.len(), 2);
    assert_eq!(contents.ways.len(), 1);
    assert_eq!(contents.relations.len(), 1);

    // Verify element data preserved
    assert_eq!(contents.nodes[0].0, 1);
    assert_eq!(contents.nodes[1].0, 2);
    assert_eq!(contents.ways[0].0, 10);
    assert_eq!(contents.relations[0].0, 20);
}

// ---------------------------------------------------------------------------
// Type filtering
// ---------------------------------------------------------------------------

#[test]
fn cat_type_filter_nodes_only() {
    let dir = crate::common::test_scratch();
    let input = dir.path().join("input.osm.pbf");
    let output = dir.path().join("output.osm.pbf");

    write_test_pbf(
        &input,
        &[
            TestNode {
                id: 1,
                lat: 100_000_000,
                lon: 200_000_000,
                tags: vec![("name", "a")],
                meta: None,
            },
            TestNode {
                id: 2,
                lat: 110_000_000,
                lon: 210_000_000,
                tags: vec![],
                meta: None,
            },
        ],
        &[TestWay {
            id: 10,
            refs: vec![1, 2],
            tags: vec![("highway", "path")],
            meta: None,
        }],
        &[TestRelation {
            id: 20,
            members: vec![TestMember {
                id: MemberId::Way(10),
                role: "outer",
            }],
            tags: vec![("type", "multipolygon")],
            meta: None,
        }],
    );

    let out = run_cat(&[&input], &output, Some("node"), &[], false);
    assert!(
        out.status.success(),
        "cat --type node failed; stderr:\n{}",
        out.stderr_str()
    );

    let c = read_all_elements_with_coords(&output);
    assert_eq!(node_ids(&c), vec![1, 2]);
    assert!(way_ids(&c).is_empty(), "ways should be filtered out");
    assert!(
        relation_ids(&c).is_empty(),
        "relations should be filtered out"
    );
}

#[test]
fn cat_type_filter_ways_only() {
    let dir = crate::common::test_scratch();
    let input = dir.path().join("input.osm.pbf");
    let output = dir.path().join("output.osm.pbf");

    write_test_pbf(
        &input,
        &[
            TestNode {
                id: 1,
                lat: 100_000_000,
                lon: 200_000_000,
                tags: vec![],
                meta: None,
            },
            TestNode {
                id: 2,
                lat: 110_000_000,
                lon: 210_000_000,
                tags: vec![],
                meta: None,
            },
        ],
        &[TestWay {
            id: 10,
            refs: vec![1, 2],
            tags: vec![("highway", "path")],
            meta: None,
        }],
        &[TestRelation {
            id: 20,
            members: vec![TestMember {
                id: MemberId::Way(10),
                role: "outer",
            }],
            tags: vec![("type", "multipolygon")],
            meta: None,
        }],
    );

    let out = run_cat(&[&input], &output, Some("way"), &[], false);
    assert!(
        out.status.success(),
        "cat --type way failed; stderr:\n{}",
        out.stderr_str()
    );

    let c = read_all_elements_with_coords(&output);
    assert!(node_ids(&c).is_empty(), "nodes should be filtered out");
    assert_eq!(way_ids(&c), vec![10]);
    assert!(
        relation_ids(&c).is_empty(),
        "relations should be filtered out"
    );
}

#[test]
fn cat_type_filter_node_way() {
    let dir = crate::common::test_scratch();
    let input = dir.path().join("input.osm.pbf");
    let output = dir.path().join("output.osm.pbf");

    write_test_pbf(
        &input,
        &[TestNode {
            id: 1,
            lat: 100_000_000,
            lon: 200_000_000,
            tags: vec![],
            meta: None,
        }],
        &[TestWay {
            id: 10,
            refs: vec![1],
            tags: vec![("highway", "path")],
            meta: None,
        }],
        &[TestRelation {
            id: 20,
            members: vec![TestMember {
                id: MemberId::Way(10),
                role: "outer",
            }],
            tags: vec![("type", "multipolygon")],
            meta: None,
        }],
    );

    let out = run_cat(&[&input], &output, Some("node,way"), &[], false);
    assert!(
        out.status.success(),
        "cat --type node,way failed; stderr:\n{}",
        out.stderr_str()
    );

    let c = read_all_elements_with_coords(&output);
    assert_eq!(node_ids(&c), vec![1]);
    assert_eq!(way_ids(&c), vec![10]);
    assert!(
        relation_ids(&c).is_empty(),
        "relations should be filtered out"
    );
}

#[test]
fn cat_rejects_unknown_type_without_creating_output() {
    let dir = crate::common::test_scratch();
    let input = dir.path().join("input.osm.pbf");
    let output = dir.path().join("output.osm.pbf");
    write_test_pbf(&input, &[], &[], &[]);

    let result = run_cat(&[&input], &output, Some("nodes"), &[], false);
    assert_eq!(result.status.code(), Some(EXIT_USAGE));
    assert!(result.stderr_str().contains("invalid element type 'nodes'"));
    assert!(!output.exists());
}

#[test]
fn cat_rejects_input_output_alias_before_truncation() {
    let dir = crate::common::test_scratch();
    let input = dir.path().join("input.osm.pbf");
    write_test_pbf(&input, &[], &[], &[]);
    let before = std::fs::read(&input).expect("read input before command");

    let result = run_cat(&[&input], &input, None, &[], false);
    assert_eq!(result.status.code(), Some(EXIT_FAILED));
    assert!(result.stderr_str().contains("aliases input"));
    assert_eq!(std::fs::read(&input).expect("read preserved input"), before);
}

// ---------------------------------------------------------------------------
// Multi-file concatenation
// ---------------------------------------------------------------------------

#[test]
fn cat_multi_file() {
    let dir = crate::common::test_scratch();
    let input1 = dir.path().join("a.osm.pbf");
    let input2 = dir.path().join("b.osm.pbf");
    let output = dir.path().join("output.osm.pbf");

    write_test_pbf(
        &input1,
        &[TestNode {
            id: 1,
            lat: 100_000_000,
            lon: 200_000_000,
            tags: vec![("name", "a")],
            meta: None,
        }],
        &[],
        &[],
    );
    write_test_pbf(
        &input2,
        &[TestNode {
            id: 2,
            lat: 110_000_000,
            lon: 210_000_000,
            tags: vec![("name", "b")],
            meta: None,
        }],
        &[TestWay {
            id: 10,
            refs: vec![2],
            tags: vec![("highway", "road")],
            meta: None,
        }],
        &[],
    );

    let out = run_cat(&[&input1, &input2], &output, None, &[], false);
    assert!(
        out.status.success(),
        "cat multi-file failed; stderr:\n{}",
        out.stderr_str()
    );

    let c = read_all_elements_with_coords(&output);
    assert_eq!(c.nodes.len(), 2);
    assert_eq!(c.ways.len(), 1);
    assert_eq!(node_ids(&c), vec![1, 2]);
    assert_eq!(way_ids(&c), vec![10]);
}

/// Write a node-only PBF whose header carries an explicit bbox and a full set
/// of replication fields, so a `cat` of two of them has something to
/// reconcile.
fn write_pbf_with_header(
    path: &Path,
    node_id: i64,
    bbox: (f64, f64, f64, f64),
    replication: (i64, i64, &str),
) {
    use pbfhogg::Compression;
    use pbfhogg::write::{BlockBuilder, HeaderBuilder, PbfWriter};

    let (left, bottom, right, top) = bbox;
    let (timestamp, sequence, url) = replication;
    let header = HeaderBuilder::new()
        .bbox(left, bottom, right, top)
        .replication_timestamp(timestamp)
        .replication_sequence_number(sequence)
        .replication_base_url(url)
        .build()
        .expect("build header");
    let mut writer = PbfWriter::to_path(
        path,
        Compression::default(),
        &header,
        crate::common::test_executor(),
    )
    .expect("create writer");
    let mut bb = BlockBuilder::new();
    bb.add_node(node_id, 0, 0, [("name", "x")], None);
    if let Some(bytes) = bb.take().expect("take") {
        writer.write_primitive_block(bytes).expect("write block");
    }
    writer.flush().expect("flush");
}

/// A multi-input `cat` output must not advertise a bounding box that fails to
/// cover its own data. All three cat paths built the output header from the
/// first input alone, so the second input's elements fell outside the declared
/// extent and the replication fields described whichever file was listed
/// first.
#[test]
fn cat_multi_file_unions_the_bbox_and_reconciles_replication() {
    let dir = crate::common::test_scratch();
    let west = dir.path().join("west.osm.pbf");
    let east = dir.path().join("east.osm.pbf");
    let output = dir.path().join("output.osm.pbf");

    // Disjoint boxes, and replication fields that agree on the base URL but
    // disagree on timestamp and sequence.
    write_pbf_with_header(
        &west,
        1,
        (1.0, 10.0, 2.0, 20.0),
        (1_700_000_000, 100, "https://example.invalid/replication"),
    );
    write_pbf_with_header(
        &east,
        2,
        (30.0, 40.0, 40.0, 50.0),
        (1_800_000_000, 200, "https://example.invalid/replication"),
    );

    let out = run_cat(&[&west, &east], &output, None, &[], false);
    assert!(
        out.status.success(),
        "cat multi-file failed; stderr:\n{}",
        out.stderr_str()
    );

    let header = crate::common::read_header(&output);
    let bbox = header
        .bbox()
        .expect("both inputs declare a bbox, so the output must declare their union");
    let close = |a: f64, b: f64| (a - b).abs() < 1e-6;
    assert!(
        close(bbox.left, 1.0)
            && close(bbox.bottom, 10.0)
            && close(bbox.right, 40.0)
            && close(bbox.top, 50.0),
        "expected the union (1, 10, 40, 50), got ({}, {}, {}, {}) - the first \
         input's box alone does not cover the second input's elements",
        bbox.left,
        bbox.bottom,
        bbox.right,
        bbox.top,
    );

    assert_eq!(
        header.osmosis_replication_timestamp(),
        None,
        "the inputs disagree on the replication timestamp; dropping it is honest, \
         inheriting whichever file was listed first is not"
    );
    assert_eq!(
        header.osmosis_replication_sequence_number(),
        None,
        "same for the sequence number"
    );
    assert_eq!(
        header.osmosis_replication_base_url(),
        Some("https://example.invalid/replication"),
        "the one replication field both inputs agree on must survive"
    );
}

/// The single-input counterpart: nothing to reconcile, so the header is
/// carried through unchanged. Without this, a fix that simply blanked the
/// header for every `cat` would pass the test above.
#[test]
fn cat_single_file_preserves_the_input_header() {
    let dir = crate::common::test_scratch();
    let input = dir.path().join("in.osm.pbf");
    let output = dir.path().join("out.osm.pbf");

    write_pbf_with_header(
        &input,
        1,
        (1.0, 10.0, 2.0, 20.0),
        (1_700_000_000, 100, "https://example.invalid/replication"),
    );

    let out = run_cat(&[&input], &output, None, &[], false);
    assert!(out.status.success(), "cat failed:\n{}", out.stderr_str());

    let header = crate::common::read_header(&output);
    let bbox = header.bbox().expect("bbox preserved");
    let close = |a: f64, b: f64| (a - b).abs() < 1e-6;
    assert!(close(bbox.left, 1.0) && close(bbox.right, 2.0));
    assert_eq!(
        header.osmosis_replication_timestamp(),
        Some(1_700_000_000),
        "a single input has nothing to disagree with"
    );
    assert_eq!(header.osmosis_replication_sequence_number(), Some(100));
}

/// `cat` has three output paths - plain passthrough, the `--type` blob-filter
/// passthrough, and the full-decode filtered path - and each built the output
/// header independently from `files[0]`. The reconciliation test above drives
/// only the first of them, so a fix applied to one path and not the others
/// would look complete. This drives the remaining two over the same inputs and
/// demands the same header.
#[test]
fn cat_reconciles_the_header_on_every_output_path() {
    let dir = crate::common::test_scratch();
    let west = dir.path().join("west.osm.pbf");
    let east = dir.path().join("east.osm.pbf");

    write_pbf_with_header(
        &west,
        1,
        (1.0, 10.0, 2.0, 20.0),
        (1_700_000_000, 100, "https://example.invalid/replication"),
    );
    write_pbf_with_header(
        &east,
        2,
        (30.0, 40.0, 40.0, 50.0),
        (1_800_000_000, 200, "https://example.invalid/replication"),
    );

    // (label, --type, -c attrs): the type-filter passthrough, then the
    // full-decode filtered path.
    let cases: [(&str, Option<&str>, &[&str]); 2] =
        [("type", Some("node"), &[]), ("clean", None, &["version"])];

    for (label, type_filter, clean) in cases {
        let output = dir.path().join(format!("out-{label}.osm.pbf"));
        let out = run_cat(&[&west, &east], &output, type_filter, clean, false);
        assert!(
            out.status.success(),
            "cat ({label}) failed:\n{}",
            out.stderr_str()
        );

        let header = crate::common::read_header(&output);
        let bbox = header
            .bbox()
            .unwrap_or_else(|| panic!("{label}: the union of two declared boxes is known"));
        let close = |a: f64, b: f64| (a - b).abs() < 1e-6;
        assert!(
            close(bbox.left, 1.0)
                && close(bbox.bottom, 10.0)
                && close(bbox.right, 40.0)
                && close(bbox.top, 50.0),
            "{label}: expected the union (1, 10, 40, 50), got ({}, {}, {}, {})",
            bbox.left,
            bbox.bottom,
            bbox.right,
            bbox.top,
        );
        assert_eq!(
            header.osmosis_replication_timestamp(),
            None,
            "{label}: the inputs disagree, so the field must be dropped"
        );
        assert_eq!(
            header.osmosis_replication_base_url(),
            Some("https://example.invalid/replication"),
            "{label}: the agreed field must survive"
        );
    }
}

/// A missing bbox on any input makes the union unknown, so the output must
/// declare no bbox rather than the boxes it happens to know about.
#[test]
fn cat_multi_file_drops_the_bbox_when_an_input_declares_none() {
    let dir = crate::common::test_scratch();
    let boxed = dir.path().join("boxed.osm.pbf");
    let unboxed = dir.path().join("unboxed.osm.pbf");
    let output = dir.path().join("out.osm.pbf");

    write_pbf_with_header(
        &boxed,
        1,
        (1.0, 10.0, 2.0, 20.0),
        (1_700_000_000, 100, "https://example.invalid/replication"),
    );
    write_test_pbf(
        &unboxed,
        &[TestNode {
            id: 2,
            lat: 0,
            lon: 0,
            tags: vec![],
            meta: None,
        }],
        &[],
        &[],
    );

    let out = run_cat(&[&boxed, &unboxed], &output, None, &[], false);
    assert!(out.status.success(), "cat failed:\n{}", out.stderr_str());

    let header = crate::common::read_header(&output);
    assert!(
        header.bbox().is_none(),
        "an input of unknown extent makes the union unknown"
    );
}

// ---------------------------------------------------------------------------
// CleanAttrs field stripping
// ---------------------------------------------------------------------------
//
// `--clean <ATTR>` selectively zeros metadata fields (version,
// changeset, timestamp, uid) and empties `user` via
// `clean_metadata` in `crates/lib/src/commands/clean.rs`. Each test below writes a
// fixture whose elements all carry metadata with distinctive non-zero
// values, runs `cat` with a specific set of `-c` flags, reads the
// result via `read_normalized`, and asserts that exactly the requested
// fields were cleaned while every other field round-tripped intact.

/// Metadata values that are impossible to get "accidentally": every
/// field is distinct and non-zero, so a cleared field is unambiguous.
fn sentinel_meta() -> TestMeta {
    TestMeta {
        version: 7,
        timestamp: 1_700_000_000,
        changeset: 12_345,
        uid: 99,
        user: "alice",
        visible: true,
    }
}

/// Build a small sorted+indexed fixture with sentinel metadata on every
/// node, way, and relation. One of each type is enough - `clean_metadata`
/// runs per-element and has no cross-element coupling we need to stress.
fn write_clean_fixture(path: &Path) {
    let meta = Some(sentinel_meta());
    write_test_pbf(
        path,
        &[TestNode {
            id: 1,
            lat: 100_000_000,
            lon: 200_000_000,
            tags: vec![("name", "n1")],
            meta,
        }],
        &[TestWay {
            id: 10,
            refs: vec![1],
            tags: vec![("highway", "primary")],
            meta,
        }],
        &[TestRelation {
            id: 100,
            members: vec![TestMember {
                id: MemberId::Way(10),
                role: "outer",
            }],
            tags: vec![("type", "route")],
            meta,
        }],
    );
}

/// Run cat with the supplied `-c` flag list and return the normalized
/// output PBF. Shared by every `clean_*` test.
fn cat_with_clean(clean_attrs: &[&str]) -> NormalizedPbf {
    let dir = crate::common::test_scratch();
    let input = dir.path().join("input.osm.pbf");
    let output = dir.path().join("output.osm.pbf");
    write_clean_fixture(&input);

    let out = run_cat(&[&input], &output, None, clean_attrs, false);
    assert!(
        out.status.success(),
        "cat --clean failed; stderr:\n{}",
        out.stderr_str(),
    );

    read_normalized(&output)
}

/// The sentinel's claims as written: every field, `visible` included.
fn sentinel_claims() -> NormalizedMeta {
    let m = sentinel_meta();
    NormalizedMeta {
        version: Some(m.version),
        milli_timestamp: Some(m.timestamp * 1000),
        changeset: Some(m.changeset),
        uid: Some(m.uid),
        user: Some(m.user.to_owned()),
        visible: Some(m.visible),
    }
}

/// Assert each kind's claims after a clean: `node` for the dense node,
/// `plain` for the way and the relation, whose `Info` keeps presence per
/// field (DEVIATIONS.md "Re-encoding: absent metadata fields stay absent").
/// `claims` as a plain `Info` carries them: the writer leaves a plain
/// `visible` true out, the PBF default, so it is no claim there.
fn as_plain(claims: &NormalizedMeta) -> NormalizedMeta {
    NormalizedMeta {
        visible: None,
        ..claims.clone()
    }
}

fn assert_clean_claims(c: &NormalizedPbf, node: Option<&NormalizedMeta>, plain: &NormalizedMeta) {
    assert_eq!(c.nodes[0].meta.as_ref(), node, "node");
    assert_eq!(c.ways[0].meta.as_ref(), Some(plain), "way");
    assert_eq!(c.relations[0].meta.as_ref(), Some(plain), "relation");
}

#[test]
fn clean_default_preserves_all_metadata() {
    let c = cat_with_clean(&[]);
    assert_clean_claims(&c, Some(&sentinel_claims()), &as_plain(&sentinel_claims()));
}

#[test]
fn clean_version_only() {
    let c = cat_with_clean(&["version"]);
    let cleaned = NormalizedMeta {
        version: None,
        ..sentinel_claims()
    };
    // A dense slot below version 1 claims only values padding never holds,
    // so its `visible` true is no longer a claim.
    let node = NormalizedMeta {
        visible: None,
        ..cleaned.clone()
    };
    assert_clean_claims(&c, Some(&node), &as_plain(&cleaned));
}

#[test]
fn clean_user_only() {
    let c = cat_with_clean(&["user"]);
    let cleaned = NormalizedMeta {
        user: Some(String::new()),
        ..sentinel_claims()
    };
    assert_clean_claims(&c, Some(&cleaned), &as_plain(&cleaned));
}

#[test]
fn clean_timestamp_and_changeset() {
    let c = cat_with_clean(&["timestamp", "changeset"]);
    let cleaned = NormalizedMeta {
        milli_timestamp: Some(0),
        changeset: Some(0),
        ..sentinel_claims()
    };
    assert_clean_claims(&c, Some(&cleaned), &as_plain(&cleaned));
}

#[test]
fn clean_all_fields() {
    let c = cat_with_clean(&["version", "changeset", "timestamp", "uid", "user"]);

    // A dense node with every field cleaned is version 0 with all-zero
    // fields, which on the wire is indistinguishable from a metadata-less
    // padding slot, so it claims nothing. Ways and relations keep each
    // field present, zeroed.
    let plain = NormalizedMeta {
        version: None,
        milli_timestamp: Some(0),
        changeset: Some(0),
        uid: Some(0),
        user: Some(String::new()),
        visible: None,
    };
    assert_clean_claims(&c, None, &plain);
}

/// Elements that started with no metadata must remain without metadata
/// after a clean - `clean_metadata` maps `None -> None` and must not
/// synthesise a zeroed metadata block.
#[test]
fn clean_does_not_fabricate_metadata_on_meta_less_elements() {
    let dir = crate::common::test_scratch();
    let input = dir.path().join("input.osm.pbf");
    let output = dir.path().join("output.osm.pbf");

    write_test_pbf(
        &input,
        &[TestNode {
            id: 1,
            lat: 0,
            lon: 0,
            tags: vec![],
            meta: None,
        }],
        &[],
        &[],
    );

    let out = run_cat(
        &[&input],
        &output,
        None,
        &["version", "changeset", "timestamp", "uid", "user"],
        false,
    );
    assert!(
        out.status.success(),
        "cat --clean on metadata-less input failed; stderr:\n{}",
        out.stderr_str(),
    );

    let c = read_normalized(&output);
    assert_eq!(c.nodes.len(), 1);
    assert!(
        c.nodes[0].meta.is_none(),
        "clean_metadata must not fabricate metadata on elements that had none"
    );
}

// ---------------------------------------------------------------------------
// Multi-blob raw passthrough for `cat --type way`
// ---------------------------------------------------------------------------
//
// `cat_type_passthrough` at `crates/lib/src/commands/cat/mod.rs` uses the per-blob
// indexdata to decide whether a blob's elements match the type filter.
// Matching blobs go through `writer.write_raw_owned` as pre-framed
// bytes (counts toward `blobs_passthrough`); non-matching blobs are
// skipped entirely. This test forces multiple blobs per type via
// `write_multi_block_test_pbf` and asserts the stderr summary names
// the expected number of passthrough blobs.

#[test]
fn cat_type_way_passthrough_across_multiple_blobs() {
    let dir = crate::common::test_scratch();
    let input = dir.path().join("input.osm.pbf");
    let output = dir.path().join("output.osm.pbf");

    // 20 nodes at block_size=10 -> 2 node blobs (both skipped).
    // 20 ways  at block_size=10 -> 2 way blobs  (both pass through raw).
    // No relations.
    let nodes = generate_nodes(20, 1);
    let ways = generate_ways(20, 1_000, 2, 1);
    write_multi_block_test_pbf(&input, &nodes, &ways, &[], 10);

    let out = run_cat(&[&input], &output, Some("way"), &[], false);
    assert!(
        out.status.success(),
        "cat --type way failed; stderr:\n{}",
        out.stderr_str()
    );

    // Nothing is re-encoded or rewritten; in
    // type-filter raw passthrough we expect exactly 2 way blobs
    // through, so the line is "2 blobs passed through".
    let stderr = out.stderr_str();
    assert!(
        stderr.contains("2 blobs passed through"),
        "expected '2 blobs passed through' in stderr; got:\n{stderr}",
    );

    // Round-trip check: all 20 ways present, zero nodes, zero relations.
    let c = read_all_elements_with_coords(&output);
    assert_eq!(c.nodes.len(), 0, "node blobs must be skipped");
    assert_eq!(c.relations.len(), 0, "no relations in input");
    assert_eq!(
        way_ids(&c),
        (1_000..1_020).collect::<Vec<_>>(),
        "all way ids must survive raw passthrough"
    );
}

/// `--clean` without `--type` needs no indexdata: it decodes every blob
/// exactly once whether or not the blob is indexed, so an unindexed input runs
/// without `--force` and gives what the indexed input gives. `--type` with
/// `--clean` still asks for indexdata, since it skips unselected blobs on it.
#[test]
fn clean_needs_no_indexdata_but_a_type_filter_does() {
    let invocation_scratch = pbfhogg_test_scratch::scratch();
    let dir = crate::common::test_scratch();
    let indexed = dir.path().join("indexed.osm.pbf");
    let unindexed = dir.path().join("unindexed.osm.pbf");
    let output = dir.path().join("out.osm.pbf");

    write_clean_fixture(&indexed);
    CliInvoker::new(&invocation_scratch)
        .arg("degrade")
        .arg(&indexed)
        .arg("-o")
        .arg(&unindexed)
        .arg("--strip-indexdata")
        .assert_success();

    let from_unindexed = dir.path().join("from-unindexed.osm.pbf");
    let from_indexed = dir.path().join("from-indexed.osm.pbf");
    for (input, dest) in [(&unindexed, &from_unindexed), (&indexed, &from_indexed)] {
        CliInvoker::new(&invocation_scratch)
            .arg("cat")
            .arg(input)
            .arg("-o")
            .arg(dest)
            .arg("--clean")
            .arg("version")
            .assert_success();
    }
    assert_eq!(
        ordered_elements(&from_unindexed),
        ordered_elements(&from_indexed)
    );

    let out = CliInvoker::new(&invocation_scratch)
        .arg("cat")
        .arg(&unindexed)
        .arg("-o")
        .arg(&output)
        .args(["--type", "way", "--clean", "version"])
        .run();
    assert_eq!(out.status.code(), Some(2), "{}", out.stderr_str());
    out.assert_stderr_contains("no blob-level indexdata");
}

/// `--clean` writes in input order: an unsorted input is not regrouped by
/// kind, and a block holding several kinds becomes consecutive single-kind
/// blocks in its own element order. The summary counts input blobs decoded,
/// not blocks written. An indexed blob labelled with an unselected kind is
/// skipped undecoded (its payload is made undecodable to prove it); an
/// unindexed one is decoded and filtered.
#[test]
fn clean_keeps_input_order() {
    let invocation_scratch = pbfhogg_test_scratch::scratch();
    let dir = crate::common::test_scratch();
    let input = dir.path().join("unsorted.osm.pbf");
    write_raw_block_pbf(&input, false, &[], &unsorted_clean_blocks());

    // The same file with the indexed node blob's payload overwritten: its
    // header (and indexdata) intact, its Blob no longer decodable.
    let poisoned = dir.path().join("poisoned.osm.pbf");
    let mut bytes = std::fs::read(&input).expect("read fixture");
    let frames = crate::common::adversarial::locate_blobs(&bytes);
    let node_blob = &frames[2];
    bytes[node_blob.blob_start..node_blob.blob_end].fill(0xff);
    std::fs::write(&poisoned, &bytes).expect("write poisoned fixture");

    let run = |source: &Path, name: &str, extra: &[&str], summary: &str| {
        let output = dir.path().join(name);
        let out = CliInvoker::new(&invocation_scratch)
            .arg("cat")
            .arg(source)
            .arg("-o")
            .arg(&output)
            .args(["--clean", "version"])
            .args(extra.iter().copied())
            .run();
        assert!(out.status.success(), "{name}: {}", out.stderr_str());
        out.assert_stderr_contains(summary);
        block_layout(&output)
    };
    assert_eq!(
        run(
            &input,
            "all.osm.pbf",
            &[],
            "Rebuilt elements from 3 input blobs (6 elements written)"
        ),
        [
            ("way", 31, 31, 1),
            ("node", 9, 5, 2),
            ("way", 30, 30, 1),
            ("node", 1, 1, 1),
            ("relation", 7, 7, 1),
        ]
    );
    assert_eq!(
        run(
            &poisoned,
            "ways.osm.pbf",
            &["--type", "way"],
            "Rebuilt elements from 2 input blobs (2 elements written)"
        ),
        [("way", 31, 31, 1), ("way", 30, 30, 1)]
    );
    // The poisoned blob is what a node selection reads, so it fails there.
    CliInvoker::new(&invocation_scratch)
        .arg("cat")
        .arg(&poisoned)
        .arg("-o")
        .arg(dir.path().join("nodes.osm.pbf"))
        .args(["--clean", "version", "--type", "node"])
        .assert_refused("varint overflows u64 (in ")
        .assert_stderr_contains("blob 2,");
}

/// The `CAT_FILTERED_*` and kind-phase marker names of one `cat` run, in
/// order, with the marker stream armed at a fresh file. Counter lines are
/// left out.
fn clean_phase_markers(
    dir: &Path,
    label: &str,
    inputs: &[&Path],
    flags: &[&str],
) -> (crate::invoker::CliOutput, Vec<String>) {
    let invocation_scratch = pbfhogg_test_scratch::scratch();
    let markers = dir.join(format!("{label}.markers"));
    std::fs::write(&markers, []).unwrap();
    let mut cli = CliInvoker::new(&invocation_scratch)
        .marker_fifo(&markers)
        .arg("cat");
    for input in inputs {
        cli = cli.arg(*input);
    }
    let out = cli
        .arg("-o")
        .arg(dir.join(format!("{label}.out.osm.pbf")))
        .args(flags.iter().copied())
        .run();
    let names = std::fs::read_to_string(&markers)
        .unwrap()
        .lines()
        .filter_map(|line| line.split_once(' ').map(|(_, name)| name.to_owned()))
        .filter(|name| {
            ["CAT_FILTERED_", "CAT_NODES_", "CAT_WAYS_", "CAT_RELATIONS_"]
                .iter()
                .any(|prefix| name.starts_with(prefix))
        })
        .collect();
    (out, names)
}

/// `--clean` marks its kind phases with the names the earlier one-phase-per-
/// kind shape emitted, so a sidecar compare against a run of that shape
/// lines up: a phase opens at the first written blob of its kind and closes
/// at the first of a greater kind, nested in one `CAT_FILTERED_*` pair per
/// input. An unsorted input folds a lower kind into the open phase rather
/// than reopening one, a pass that writes nothing has the outer pair alone,
/// and a failing pass still closes every pair it opened.
#[test]
fn clean_marks_each_kind_phase() {
    let dir = crate::common::test_scratch();
    let sorted = dir.path().join("sorted.osm.pbf");
    let blocks: Vec<(bool, Vec<u8>)> = partial_index_blocks()
        .into_iter()
        .map(|block| (true, block))
        .collect();
    write_raw_block_pbf(&sorted, true, &[], &blocks);

    let unsorted = dir.path().join("unsorted.osm.pbf");
    write_raw_block_pbf(&unsorted, false, &[], &unsorted_clean_blocks());
    // The same file with the node blob undecodable: the pass fails after
    // writing the way blob ahead of it.
    let poisoned = dir.path().join("poisoned.osm.pbf");
    let mut bytes = std::fs::read(&unsorted).unwrap();
    let frames = crate::common::adversarial::locate_blobs(&bytes);
    bytes[frames[2].blob_start..frames[2].blob_end].fill(0xff);
    std::fs::write(&poisoned, &bytes).unwrap();

    // One unindexed node-only blob: decoded under `--type way`, nothing
    // written.
    let nodes_only = dir.path().join("nodes-only.osm.pbf");
    let meta = pb::info(1, 8);
    write_raw_block_pbf(
        &nodes_only,
        true,
        &[],
        &[(false, pb::block(&[vec![(1, pb::node(1, Some(&meta)))]]))],
    );

    let (sorted, unsorted, poisoned, nodes_only) = (
        sorted.as_path(),
        unsorted.as_path(),
        poisoned.as_path(),
        nodes_only.as_path(),
    );
    let pass = |kinds: &[&str]| {
        let mut names = vec!["CAT_FILTERED_START".to_owned()];
        for kind in kinds {
            names.push(format!("CAT_{kind}_START"));
            names.push(format!("CAT_{kind}_END"));
        }
        names.push("CAT_FILTERED_END".to_owned());
        names
    };
    let check = |label: &str, inputs: &[&Path], extra: &[&str], succeeds: bool| {
        let flags = [&["--clean", "version"][..], extra].concat();
        let (out, names) = clean_phase_markers(dir.path(), label, inputs, &flags);
        assert_eq!(
            out.status.success(),
            succeeds,
            "{label}: {}",
            out.stderr_str()
        );
        names
    };
    let every = ["NODES", "WAYS", "RELATIONS"];
    assert_eq!(check("sorted", &[sorted], &[], true), pass(&every));
    assert_eq!(
        check("two-inputs", &[sorted, sorted], &[], true),
        [pass(&every), pass(&every)].concat()
    );
    assert_eq!(
        check("way-relation", &[sorted], &["--type", "way,relation"], true),
        pass(&["WAYS", "RELATIONS"])
    );
    assert_eq!(
        check("unsorted", &[unsorted], &[], true),
        pass(&["WAYS", "RELATIONS"])
    );
    assert_eq!(
        check(
            "nothing-written",
            &[nodes_only],
            &["--type", "way", "--force"],
            true
        ),
        pass(&[])
    );
    assert_eq!(check("failing", &[poisoned], &[], false), pass(&["WAYS"]));
}

/// Ways 31, nodes 9 and 5, then one unindexed block of way 30, node 1 and
/// relation 7: an unsorted file whose `--clean` output is way, node, way,
/// node, relation.
fn unsorted_clean_blocks() -> Vec<(bool, Vec<u8>)> {
    let meta = pb::info(1, 8);
    vec![
        (
            true,
            pb::block(&[vec![(3, pb::way(31, &[9, 5], None, &meta))]]),
        ),
        (
            true,
            pb::block(&[vec![
                (1, pb::node(9, Some(&meta))),
                (1, pb::node(5, Some(&meta))),
            ]]),
        ),
        (
            false,
            pb::block(&[
                vec![(3, pb::way(30, &[5, 9], None, &meta))],
                vec![(1, pb::node(1, Some(&meta)))],
                vec![(4, pb::relation(7, &[(30, 1, 7)], &meta))],
            ]),
        ),
    ]
}

/// The kinds and ids of a file every `cat` partial-index fixture holds, in
/// order: nodes 1..=3, nodes 4..=5, ways 10 and 11, relation 20, one block
/// each.
fn partial_index_blocks() -> Vec<Vec<u8>> {
    let meta = pb::info(1, 8);
    vec![
        pb::block(&[vec![
            (1, pb::node(1, Some(&meta))),
            (1, pb::node(2, Some(&meta))),
            (1, pb::node(3, Some(&meta))),
        ]]),
        pb::block(&[vec![(2, pb::dense(&[(4, 1), (5, 1)], 8))]]),
        pb::block(&[vec![
            (3, pb::way(10, &[1, 2], None, &meta)),
            (3, pb::way(11, &[4, 5], None, &meta)),
        ]]),
        pb::block(&[vec![(4, pb::relation(20, &[(10, 1, 7), (5, 0, 7)], &meta))]]),
    ]
}

/// Every `cat` mode gives the wholly indexed file's elements on a file
/// indexed on some blobs and not others, in either order: no mode skips or
/// copies raw a blob on indexdata it lacks
/// (`reference/indexdata-trust.md`, "Missing and partial indexdata").
/// `--force` is passed where the first data blob is unindexed and the mode
/// asks for indexdata at all.
#[test]
fn every_mode_gives_the_indexed_output_on_a_partially_indexed_input() {
    let invocation_scratch = pbfhogg_test_scratch::scratch();
    let dir = crate::common::test_scratch();
    let blocks = partial_index_blocks();
    let shapes: [(&str, [bool; 4]); 3] = [
        ("indexed", [true; 4]),
        ("head-indexed", [true, false, false, false]),
        ("head-unindexed", [false, true, true, true]),
    ];
    for (shape, indexed) in &shapes {
        let blocks: Vec<(bool, Vec<u8>)> = indexed.iter().copied().zip(blocks.clone()).collect();
        write_raw_block_pbf(
            &dir.path().join(format!("{shape}.osm.pbf")),
            true,
            &[],
            &blocks,
        );
    }

    let modes: [(&str, &[&str], bool); 6] = [
        ("plain", &[], false),
        ("type-node", &["--type", "node"], true),
        ("type-way", &["--type", "way"], true),
        ("clean", &["--clean", "version"], false),
        (
            "type-way-clean",
            &["--type", "way", "--clean", "version"],
            true,
        ),
        ("dedupe", &["--dedupe"], true),
    ];
    for (mode, flags, gated) in modes {
        let mut results = Vec::new();
        for (shape, indexed) in &shapes {
            let output = dir.path().join(format!("{mode}-{shape}.out.osm.pbf"));
            let mut cli = CliInvoker::new(&invocation_scratch)
                .arg("cat")
                .arg(dir.path().join(format!("{shape}.osm.pbf")))
                .arg("-o")
                .arg(&output)
                .args(flags.iter().copied());
            if gated && !indexed[0] {
                cli = cli.arg("--force");
            }
            let out = cli.run();
            assert!(
                out.status.success(),
                "{mode} on {shape}: {}",
                out.stderr_str()
            );
            results.push((shape, ordered_elements(&output)));
        }
        let (_, expected) = &results[0];
        assert!(
            !expected.is_empty(),
            "{mode}: the indexed run wrote nothing"
        );
        for (shape, got) in &results[1..] {
            assert_eq!(got, expected, "{mode} on {shape}");
        }
    }
}

// ---------------------------------------------------------------------------
// --dedupe: header reconciliation, input framing, observed vs claimed counts
// ---------------------------------------------------------------------------

/// Write a sorted single-node PBF whose header is `configure(new().sorted())`.
/// `--dedupe` refuses unsorted inputs, so its fixtures need the stamp.
fn write_sorted_pbf_with(
    path: &Path,
    node_id: i64,
    configure: impl FnOnce(
        pbfhogg::write::HeaderBuilder<'static>,
    ) -> pbfhogg::write::HeaderBuilder<'static>,
) {
    use pbfhogg::Compression;
    use pbfhogg::write::{BlockBuilder, HeaderBuilder, PbfWriter};

    let header = configure(HeaderBuilder::new().sorted())
        .build()
        .expect("build header");
    let mut writer = PbfWriter::to_path(
        path,
        Compression::default(),
        &header,
        crate::common::test_executor(),
    )
    .expect("create writer");
    let mut bb = BlockBuilder::new();
    bb.add_node(node_id, 0, 0, [("name", "x")], None);
    if let Some(bytes) = bb.take().expect("take") {
        writer.write_primitive_block(bytes).expect("write block");
    }
    writer.flush().expect("flush");
}

fn run_dedupe(inputs: &[&Path], output: &Path) -> crate::invoker::CliOutput {
    let invocation_scratch = pbfhogg_test_scratch::scratch();
    let mut cli = CliInvoker::new(&invocation_scratch).arg("cat");
    for input in inputs {
        cli = cli.arg(*input);
    }
    cli.arg("--dedupe")
        .arg("-o")
        .arg(output)
        .arg("--force")
        .run()
}

/// `cat --dedupe` must reconcile its output header across every input, like
/// the other three cat paths. It used to keep the first OSMHeader its index
/// pass met, so the merge advertised the first input's bbox over both
/// inputs' data, carried the first input's replication state, and dropped
/// `HistoricalInformation` declared only by a later input.
#[test]
fn cat_dedupe_reconciles_the_header_across_every_input() {
    let dir = crate::common::test_scratch();
    let west = dir.path().join("west.osm.pbf");
    let east = dir.path().join("east.osm.pbf");
    let output = dir.path().join("out.osm.pbf");

    let url = "https://example.invalid/replication";
    write_sorted_pbf_with(&west, 1, |hb| {
        hb.bbox(1.0, 10.0, 2.0, 20.0)
            .replication_timestamp(1_700_000_000)
            .replication_sequence_number(100)
            .replication_base_url(url)
            .source("shared-source")
    });
    write_sorted_pbf_with(&east, 2, |hb| {
        hb.bbox(30.0, 40.0, 40.0, 50.0)
            .replication_timestamp(1_800_000_000)
            .replication_sequence_number(200)
            .replication_base_url(url)
            .source("shared-source")
            .historical()
    });

    let out = run_dedupe(&[&west, &east], &output);
    assert!(
        out.status.success(),
        "cat --dedupe failed:\n{}",
        out.stderr_str()
    );

    let header = crate::common::read_header(&output);
    let bbox = header
        .bbox()
        .expect("both inputs declare a bbox, so the merge must declare their union");
    let close = |a: f64, b: f64| (a - b).abs() < 1e-6;
    assert!(
        close(bbox.left, 1.0)
            && close(bbox.bottom, 10.0)
            && close(bbox.right, 40.0)
            && close(bbox.top, 50.0),
        "expected the union (1, 10, 40, 50), got ({}, {}, {}, {}) - the first \
         input's box alone does not cover the second input's node",
        bbox.left,
        bbox.bottom,
        bbox.right,
        bbox.top,
    );
    assert_eq!(
        header.osmosis_replication_timestamp(),
        None,
        "the inputs disagree on the replication timestamp, so it must be dropped"
    );
    assert_eq!(
        header.osmosis_replication_sequence_number(),
        None,
        "and on the sequence number"
    );
    assert_eq!(
        header.osmosis_replication_base_url(),
        Some(url),
        "the agreed base URL must survive"
    );
    assert_eq!(
        header.source(),
        Some("shared-source"),
        "the agreed source must survive"
    );
    assert!(
        header.has_historical_information(),
        "one input declaring HistoricalInformation makes it true of the merge"
    );
    assert!(header.is_sorted(), "a dedupe merge is always sorted");

    let c = read_all_elements_with_coords(&output);
    assert_eq!(node_ids(&c), vec![1, 2]);
}

/// Every input must start with its own OSMHeader. When dedupe kept only the
/// first header found across all inputs, a headerless input never met the
/// sortedness check and was merged under the `Sort.Type_then_ID` stamp; a
/// second header inside one input was silently ignored along with whatever it
/// declared.
#[test]
fn cat_dedupe_refuses_an_input_without_exactly_one_leading_header() {
    let dir = crate::common::test_scratch();
    let good = dir.path().join("good.osm.pbf");
    let other = dir.path().join("other.osm.pbf");
    write_sorted_pbf_with(&good, 1, |hb| hb);
    write_sorted_pbf_with(&other, 2, |hb| hb);

    let bytes = std::fs::read(&other).expect("read fixture");
    let blobs = crate::common::adversarial::locate_blobs(&bytes);
    assert!(
        blobs.len() >= 2,
        "fixture must hold a header and a data blob"
    );
    let header_frame = &bytes[blobs[0].frame_start..blobs[0].blob_end];
    let data_frames = &bytes[blobs[1].frame_start..];

    let headerless = dir.path().join("headerless.osm.pbf");
    std::fs::write(&headerless, data_frames).expect("write headerless");
    let twice = dir.path().join("twice.osm.pbf");
    std::fs::write(&twice, [header_frame, &bytes[..]].concat()).expect("write twice");

    for (label, bad, expected) in [
        (
            "headerless",
            &headerless,
            "does not start with an OsmHeader blob",
        ),
        ("two headers", &twice, "a second OSMHeader blob"),
    ] {
        let output = dir.path().join(format!("out-{label}.osm.pbf"));
        let out = run_dedupe(&[&good, bad], &output);
        assert_eq!(
            out.status.code(),
            Some(EXIT_FAILED),
            "{label}: cat --dedupe must refuse the input; stderr:\n{}",
            out.stderr_str()
        );
        assert!(
            out.stderr_str().contains(expected),
            "{label}: expected {expected:?} in stderr:\n{}",
            out.stderr_str()
        );
    }
}

/// A blob copied through without decoding has only its indexdata's word for
/// how many elements it holds. That claim must not reach the observed
/// "Merged N elements" headline: `degrade --corrupt-indexdata` inflates every
/// blob's count by 1 000 000 through a structurally valid index, and the
/// headline used to report the inflated figure as fact.
#[test]
fn cat_dedupe_keeps_indexdata_claims_out_of_the_observed_count() {
    let invocation_scratch = pbfhogg_test_scratch::scratch();
    let dir = crate::common::test_scratch();
    let honest = dir.path().join("honest.osm.pbf");
    let lying = dir.path().join("lying.osm.pbf");
    let output = dir.path().join("out.osm.pbf");
    write_sorted_pbf_with(&honest, 1, |hb| hb);
    CliInvoker::new(&invocation_scratch)
        .arg("degrade")
        .arg(&honest)
        .arg("-o")
        .arg(&lying)
        .arg("--corrupt-indexdata")
        .assert_success();

    let out = run_dedupe(&[&lying], &output);
    assert!(
        out.status.success(),
        "cat --dedupe failed:\n{}",
        out.stderr_str()
    );
    let stderr = out.stderr_str();
    assert!(
        stderr.contains("Merged 0 elements: 0 nodes, 0 ways, 0 relations"),
        "the one blob was never decoded, so nothing was observed; stderr:\n{stderr}"
    );
    assert!(
        stderr.contains("plus 1000001 elements in blobs copied through without decoding"),
        "the claim must still be reported, labelled as unverified; stderr:\n{stderr}"
    );

    let c = read_all_elements_with_coords(&output);
    assert_eq!(node_ids(&c), vec![1], "the data itself is untouched");
}

/// The observed counterpart: elements the merge decoded are counted as
/// observed, and an all-decoded run prints no claimed line.
#[test]
fn cat_dedupe_counts_decoded_overlap_runs_as_observed() {
    let dir = crate::common::test_scratch();
    let a = dir.path().join("a.osm.pbf");
    let b = dir.path().join("b.osm.pbf");
    let output = dir.path().join("out.osm.pbf");
    write_sorted_pbf_with(&a, 1, |hb| hb);
    write_sorted_pbf_with(&b, 1, |hb| hb);

    let out = run_dedupe(&[&a, &b], &output);
    assert!(
        out.status.success(),
        "cat --dedupe failed:\n{}",
        out.stderr_str()
    );
    let stderr = out.stderr_str();
    assert!(
        stderr.contains("Merged 1 elements: 1 nodes") && stderr.contains("1 duplicates removed"),
        "two copies of node 1 overlap, are decoded, and merge to one; stderr:\n{stderr}"
    );
    assert!(
        !stderr.contains("copied through without decoding"),
        "nothing was copied through on a claim; stderr:\n{stderr}"
    );
}

/// Frames: the header, a node blob (ids 1 and 20), a way blob (id 10), under
/// a sorted header. With `forge`, the way blob claims nodes, so its claimed
/// range sits inside the node blob's and `--dedupe` decodes it in a node
/// overlap run.
fn write_dedupe_claim_fixture(dir: &Path, forge: bool) -> std::path::PathBuf {
    use pbfhogg::write::BlockBuilder;

    let honest = dir.join("honest.osm.pbf");
    let mut bb = BlockBuilder::new();
    bb.add_node(1, 10, 10, [], None);
    bb.add_node(20, 20, 20, [], None);
    let nodes = bb.take().expect("take").expect("block").to_vec();
    bb.add_way(10, [("highway", "path")], &[1, 20], None);
    let ways = bb.take().expect("take").expect("block").to_vec();
    write_raw_block_pbf(&honest, true, &[], &[(true, nodes), (true, ways)]);
    if !forge {
        return honest;
    }
    let bytes = std::fs::read(&honest).expect("read fixture");
    let lying = crate::common::adversarial::mutate_blob_header_indexdata(&bytes, 2, |ix| {
        assert_eq!(ix[1], 1, "frame 2 is the way blob");
        ix[1] = 0;
    });
    let path = dir.join("lying.osm.pbf");
    std::fs::write(&path, lying).expect("write forged file");
    path
}

/// A way blob whose believed claim says nodes, decoded by the dedupe sweep
/// in a node run, used to lose its way and exit 0. It is refused, and
/// nothing is published.
#[test]
fn cat_dedupe_refuses_a_believed_claim_its_decoded_overlap_blob_contradicts() {
    let dir = crate::common::test_scratch();
    let input = write_dedupe_claim_fixture(dir.path(), true);
    let output = dir.path().join("out.osm.pbf");

    let out = run_dedupe(&[&input], &output);
    assert_eq!(
        out.status.code(),
        Some(EXIT_FAILED),
        "dedupe published a wrong answer"
    );
    out.assert_stderr_contains("claims node elements but the blob holds way elements");
    assert!(!output.exists(), "a refused dedupe published output");
}

/// The dedupe sweep is sort's: a decoded overlap blob whose believed range
/// does not describe it is refused rather than merged out of order.
#[test]
fn cat_dedupe_refuses_a_decoded_overlap_blob_its_claimed_range_misdescribes() {
    for (blobs, frame, min_id, max_id) in crate::cli_sort::FORGED_SWEEP_RANGES {
        let dir = crate::common::test_scratch();
        let honest = dir.path().join("honest.osm.pbf");
        let input = dir.path().join("lying.osm.pbf");
        let output = dir.path().join("out.osm.pbf");
        crate::cli_sort::write_sorted_node_blobs(&honest, blobs);
        let bytes = std::fs::read(&honest).expect("read fixture");
        let lying =
            crate::common::adversarial::forge_indexdata_range(&bytes, frame, min_id, max_id, None);
        std::fs::write(&input, lying).expect("write forged file");

        let out = run_dedupe(&[&input], &output);
        assert_eq!(
            out.status.code(),
            Some(2),
            "{blobs:?}: dedupe must fail, not publish a wrong answer"
        );
        out.assert_stderr_contains("but the decoded blob holds");
        out.assert_stderr_contains("check --index");
        assert!(
            !output.exists(),
            "{blobs:?}: a refused dedupe published output"
        );
    }
}

/// Of two copies equal in (id, version), the one from the earlier input
/// survives, whichever order the inputs come in.
#[test]
fn cat_dedupe_keeps_the_earliest_inputs_copy() {
    use pbfhogg::write::BlockBuilder;

    let dir = crate::common::test_scratch();
    let write = |name: &str, lat: i32| {
        let path = dir.path().join(name);
        let mut bb = BlockBuilder::new();
        bb.add_node(1, 10, 10, [], None);
        bb.add_node(5, lat, 50, [], None);
        bb.add_node(9, 90, 90, [], None);
        let nodes = bb.take().expect("take").expect("block").to_vec();
        write_raw_block_pbf(&path, true, &[], &[(true, nodes)]);
        path
    };
    let a = write("a.osm.pbf", 111);
    let b = write("b.osm.pbf", 222);
    for (inputs, lat) in [
        ([a.as_path(), b.as_path()], 111),
        ([b.as_path(), a.as_path()], 222),
    ] {
        let output = dir.path().join(format!("out-{lat}.osm.pbf"));
        let out = run_dedupe(&inputs, &output);
        assert!(out.status.success(), "{}", out.stderr_str());
        let c = read_all_elements_with_coords(&output);
        let ids: Vec<i64> = c.nodes.iter().map(|n| n.0).collect();
        assert_eq!(ids, vec![1, 5, 9]);
        assert_eq!(c.nodes[1].1, lat, "node 5 must come from the first input");
    }
}

/// A blob believed sorted under its header that descends internally is
/// refused when the merge reads it, not silently reordered or written out
/// of order.
#[test]
fn cat_dedupe_refuses_a_believed_blob_that_descends() {
    use pbfhogg::write::BlockBuilder;

    let dir = crate::common::test_scratch();
    let input = dir.path().join("in.osm.pbf");
    let output = dir.path().join("out.osm.pbf");
    let mut bb = BlockBuilder::new();
    bb.add_node(1, 10, 10, [], None);
    bb.add_node(9, 90, 90, [], None);
    bb.add_node(5, 50, 50, [], None);
    let nodes = bb.take().expect("take").expect("block").to_vec();
    write_raw_block_pbf(&input, true, &[], &[(true, nodes)]);

    let out = run_dedupe(&[&input, &input], &output);
    assert_eq!(
        out.status.code(),
        Some(EXIT_FAILED),
        "dedupe published a wrong answer"
    );
    out.assert_stderr_contains("internally out of order");
    assert!(!output.exists(), "a refused dedupe published output");
}

/// The counterpart: the honest file dedupes and keeps the way.
#[test]
fn cat_dedupe_keeps_the_way_when_the_claim_is_honest() {
    let dir = crate::common::test_scratch();
    let input = write_dedupe_claim_fixture(dir.path(), false);
    let output = dir.path().join("out.osm.pbf");

    let out = run_dedupe(&[&input], &output);
    assert!(out.status.success(), "{}", out.stderr_str());
    let c = read_all_elements_with_coords(&output);
    assert_eq!(c.nodes.len(), 2);
    assert_eq!(c.ways.len(), 1);
}

// ---------------------------------------------------------------------------
// Output backends
// ---------------------------------------------------------------------------
//
// `--direct-io` on a filesystem that supports O_DIRECT must produce
// identical output to the default path. Tier 1: cheap, and skips on the
// typed refusal where the host lacks O_DIRECT; the module only carries
// the feature gate.

#[cfg(feature = "linux-direct-io")]
mod backends {
    use super::*;

    #[test]
    fn cat_direct_leases_preserve_frames_across_inputs_and_the_pool() {
        let dir = crate::common::test_scratch();
        let first = dir.path().join("first.pbf");
        let second = dir.path().join("second.pbf");
        let expected = dir.path().join("buffered.pbf");
        let actual = dir.path().join("direct.pbf");
        let blocks: Vec<_> = [true, false, true, true]
            .into_iter()
            .zip(partial_index_blocks())
            .collect();
        write_raw_block_pbf(&first, true, &[], &blocks);
        write_raw_block_pbf(&second, true, &[], &blocks);
        let mut bytes = std::fs::read(&first).unwrap();
        let frames = crate::common::adversarial::locate_blobs(&bytes);
        // Preserve an unknown varint field in the inline indexed prefix, in
        // an unindexed frame that gets indexdata, and in an indexed frame
        // returned by the frame pool.
        for frame in [&frames[3], &frames[2], &frames[1]] {
            let header_len = u32::try_from(frame.header_end - frame.header_start).unwrap();
            bytes[frame.frame_start..frame.header_start]
                .copy_from_slice(&(header_len + 2).to_be_bytes());
            bytes.splice(frame.header_end..frame.header_end, [0x38, 0x2a]);
        }
        std::fs::write(&first, bytes).unwrap();
        let inputs = [first.as_path(), second.as_path()];

        let buffered = run_cat(&inputs, &expected, None, &[], false);
        assert!(buffered.status.success(), "{}", buffered.stderr_str());
        let direct = run_cat(&inputs, &actual, None, &[], true);
        if direct.is_o_direct_unsupported() {
            crate::common::skip("O_DIRECT not supported on this filesystem");
            return;
        }
        assert!(direct.status.success(), "{}", direct.stderr_str());
        assert_eq!(
            std::fs::read(actual).unwrap(),
            std::fs::read(expected).unwrap()
        );
    }

    #[test]
    fn cat_passthrough_direct_io() {
        let dir = crate::common::test_scratch();
        let input = dir.path().join("input.osm.pbf");
        let output = dir.path().join("output.osm.pbf");

        write_test_pbf(
            &input,
            &[
                TestNode {
                    id: 1,
                    lat: 100_000_000,
                    lon: 200_000_000,
                    tags: vec![("name", "a")],
                    meta: None,
                },
                TestNode {
                    id: 2,
                    lat: 110_000_000,
                    lon: 210_000_000,
                    tags: vec![("name", "b")],
                    meta: None,
                },
            ],
            &[TestWay {
                id: 10,
                refs: vec![1, 2],
                tags: vec![("highway", "path")],
                meta: None,
            }],
            &[TestRelation {
                id: 20,
                members: vec![TestMember {
                    id: MemberId::Way(10),
                    role: "outer",
                }],
                tags: vec![("type", "multipolygon")],
                meta: None,
            }],
        );

        let out = run_cat(&[&input], &output, None, &[], true);
        if out.is_o_direct_unsupported() {
            crate::common::skip("O_DIRECT not supported on this filesystem");
            return;
        }
        assert!(
            out.status.success(),
            "cat --direct-io failed unexpectedly; stderr:\n{}",
            out.stderr_str(),
        );
        crate::invoker::assert_direct_opened(&direct_markers(&output), "read");
        crate::invoker::assert_direct_opened(&direct_markers(&output), "write");

        assert!(
            out.stderr_str().contains("blobs passed through"),
            "stderr missing passthrough summary; stderr:\n{}",
            out.stderr_str(),
        );

        let contents = read_all_elements_with_coords(&output);
        assert_eq!(contents.nodes.len(), 2);
        assert_eq!(contents.ways.len(), 1);
        assert_eq!(contents.relations.len(), 1);

        // Verify element data preserved
        assert_eq!(contents.nodes[0].0, 1);
        assert_eq!(contents.nodes[1].0, 2);
        assert_eq!(contents.ways[0].0, 10);
        assert_eq!(contents.relations[0].0, 20);
    }
}

#[test]
fn passthrough_rejects_malformed_unindexed_payload() {
    let invocation_scratch = pbfhogg_test_scratch::scratch();
    let dir = crate::common::test_scratch();
    let input = dir.path().join("malformed.pbf");
    let output = dir.path().join("output.pbf");
    let file = std::fs::File::create(&input).expect("create input");
    let mut writer = pbfhogg::write::PbfWriter::new(file, pbfhogg::Compression::None);
    let header = pbfhogg::write::HeaderBuilder::new()
        .build()
        .expect("header");
    writer.write_header(&header).expect("write header");
    writer
        .write_primitive_block_no_indexdata(&[0x80])
        .expect("write adversarial payload");
    writer.flush().expect("flush fixture");
    drop(writer);

    let out = crate::invoker::CliInvoker::new(&invocation_scratch)
        .arg("cat")
        .arg(&input)
        .arg("-o")
        .arg(&output)
        .run();
    assert_eq!(
        out.status.code(),
        Some(2),
        "malformed payload was not refused as a failure"
    );
    assert!(
        out.stderr_str().contains(&input.display().to_string()),
        "scanner error omitted its input path; stderr:\n{}",
        out.stderr_str(),
    );
    assert!(
        out.stderr_str().contains("at byte offset"),
        "scanner error omitted blob location; stderr:\n{}",
        out.stderr_str(),
    );
    assert!(
        !output.exists(),
        "a refused cat must not publish its output"
    );
}

#[test]
fn every_cat_path_refuses_non_leading_header_frames() {
    let invocation_scratch = pbfhogg_test_scratch::scratch();
    let dir = crate::common::test_scratch();
    let input = dir.path().join("input.osm.pbf");
    write_sorted_pbf_with(&input, 1, |hb| hb);
    let bytes = std::fs::read(&input).expect("read fixture");
    let frames = crate::common::adversarial::locate_blobs(&bytes);
    let header = &bytes[..frames[0].blob_end];
    for insertion in [frames[0].blob_end, bytes.len()] {
        let bad = dir.path().join(format!("header-at-{insertion}.osm.pbf"));
        let doubled = [&bytes[..insertion], header, &bytes[insertion..]].concat();
        std::fs::write(&bad, doubled).expect("write repeated header");
        for (mode, flags) in [
            ("passthrough", vec![]),
            ("filtered", vec!["--type", "node"]),
            ("clean", vec!["--clean", "version"]),
            ("dedupe", vec!["--dedupe"]),
        ] {
            let mut cli = CliInvoker::new(&invocation_scratch).arg("cat").arg(&bad);
            // Plain cat and --clean without --type never refuse unindexed
            // input, so they refuse --force.
            let force = mode == "filtered" || mode == "dedupe";
            for flag in flags {
                cli = cli.arg(flag);
            }
            if force {
                cli = cli.arg("--force");
            }
            let out = cli
                .arg("-o")
                .arg(dir.path().join(format!("out-{mode}-{insertion}.osm.pbf")))
                .run();
            assert_eq!(
                out.status.code(),
                Some(EXIT_FAILED),
                "{mode}: {}",
                out.stderr_str()
            );
            assert!(
                out.stderr_str().contains("a second OSMHeader blob"),
                "{mode}: {}",
                out.stderr_str()
            );
        }
    }
}

// ---------------------------------------------------------------------------
// Unclassifiable blocks: plain cat re-encodes them into indexed blocks
// ---------------------------------------------------------------------------

/// Minimal protobuf emitter for blocks the crate's writers never produce.
mod pb {
    use crate::common::adversarial::write_varint;

    pub fn zz(v: i64) -> u64 {
        ((v << 1) ^ (v >> 63)).cast_unsigned()
    }

    pub fn key(buf: &mut Vec<u8>, field: u64, wire: u64) {
        write_varint(buf, (field << 3) | wire);
    }

    pub fn uint(buf: &mut Vec<u8>, field: u64, v: u64) {
        key(buf, field, 0);
        write_varint(buf, v);
    }

    pub fn bytes(buf: &mut Vec<u8>, field: u64, data: &[u8]) {
        key(buf, field, 2);
        write_varint(buf, u64::try_from(data.len()).expect("length fits u64"));
        buf.extend_from_slice(data);
    }

    /// A packed field of raw varints.
    pub fn packed(buf: &mut Vec<u8>, field: u64, vals: impl IntoIterator<Item = u64>) {
        let mut body = Vec::new();
        for v in vals {
            write_varint(&mut body, v);
        }
        bytes(buf, field, &body);
    }

    /// A packed sint64 field of the deltas of `vals`.
    pub fn deltas(buf: &mut Vec<u8>, field: u64, vals: &[i64]) {
        let mut prev = 0i64;
        packed(
            buf,
            field,
            vals.iter().map(|&v| {
                let d = v - prev;
                prev = v;
                zz(d)
            }),
        );
    }

    /// An `Info` with every field set; `user` is a string-table index.
    pub fn info(version: i32, user: u64) -> Vec<u8> {
        let mut b = Vec::new();
        uint(&mut b, 1, u64::from(version.cast_unsigned()));
        uint(&mut b, 2, 1_600_000_000);
        uint(&mut b, 3, 77);
        uint(&mut b, 4, 5);
        uint(&mut b, 5, user);
        uint(&mut b, 6, 1);
        b
    }

    /// `DenseNodes` for `(id, version)` pairs; version -1 means no metadata.
    /// Node `id` sits at `(id * 10, id * 20)` and the first node is tagged
    /// `name=a` (string indices 1 and 2).
    pub fn dense(nodes: &[(i64, i32)], user: u64) -> Vec<u8> {
        let ids: Vec<i64> = nodes.iter().map(|n| n.0).collect();
        let mut b = Vec::new();
        deltas(&mut b, 1, &ids);
        let mut di = Vec::new();
        packed(
            &mut di,
            1,
            nodes.iter().map(|n| i64::from(n.1).cast_unsigned()),
        );
        deltas(&mut di, 2, &vec![1_600_000_000; nodes.len()]);
        deltas(&mut di, 3, &vec![77; nodes.len()]);
        deltas(&mut di, 4, &vec![5; nodes.len()]);
        let user = i64::try_from(user).expect("string index fits i64");
        deltas(&mut di, 5, &vec![user; nodes.len()]);
        packed(&mut di, 6, nodes.iter().map(|_| 1));
        bytes(&mut b, 5, &di);
        deltas(&mut b, 8, &ids.iter().map(|id| id * 10).collect::<Vec<_>>());
        deltas(&mut b, 9, &ids.iter().map(|id| id * 20).collect::<Vec<_>>());
        let mut kv = vec![1, 2, 0];
        kv.extend(std::iter::repeat_n(0, nodes.len() - 1));
        packed(&mut b, 10, kv);
        b
    }

    /// A plain `Node` at `(id * 10, id * 20)`, tagged `name=a`.
    pub fn node(id: i64, info: Option<&[u8]>) -> Vec<u8> {
        let mut b = Vec::new();
        uint(&mut b, 1, zz(id));
        packed(&mut b, 2, [1]);
        packed(&mut b, 3, [2]);
        if let Some(info) = info {
            bytes(&mut b, 4, info);
        }
        uint(&mut b, 8, zz(id * 10));
        uint(&mut b, 9, zz(id * 20));
        b
    }

    /// A `Way` tagged `highway=path` (indices 3 and 4), with inline
    /// locations when given.
    pub fn way(id: i64, refs: &[i64], locations: Option<&[(i64, i64)]>, info: &[u8]) -> Vec<u8> {
        let mut b = Vec::new();
        uint(&mut b, 1, id.cast_unsigned());
        packed(&mut b, 2, [3]);
        packed(&mut b, 3, [4]);
        bytes(&mut b, 4, info);
        deltas(&mut b, 8, refs);
        if let Some(locations) = locations {
            deltas(
                &mut b,
                9,
                &locations.iter().map(|l| l.0).collect::<Vec<_>>(),
            );
            deltas(
                &mut b,
                10,
                &locations.iter().map(|l| l.1).collect::<Vec<_>>(),
            );
        }
        b
    }

    /// A `Relation` tagged `type=route` (indices 5 and 6) with members
    /// `(id, type, role index)`.
    pub fn relation(id: i64, members: &[(i64, u64, u64)], info: &[u8]) -> Vec<u8> {
        let mut b = Vec::new();
        uint(&mut b, 1, id.cast_unsigned());
        packed(&mut b, 2, [5]);
        packed(&mut b, 3, [6]);
        bytes(&mut b, 4, info);
        packed(&mut b, 8, members.iter().map(|m| m.2));
        deltas(&mut b, 9, &members.iter().map(|m| m.0).collect::<Vec<_>>());
        packed(&mut b, 10, members.iter().map(|m| m.1));
        b
    }

    /// A `PrimitiveBlock` over the shared string table, one entry per group;
    /// each group is a list of `(field, message)` pairs.
    pub fn block(groups: &[Vec<(u64, Vec<u8>)>]) -> Vec<u8> {
        let mut st = Vec::new();
        for s in [
            "", "name", "a", "highway", "path", "type", "route", "outer", "alice",
        ] {
            bytes(&mut st, 1, s.as_bytes());
        }
        let mut b = Vec::new();
        bytes(&mut b, 1, &st);
        for group in groups {
            let mut g = Vec::new();
            for (field, msg) in group {
                bytes(&mut g, *field, msg);
            }
            bytes(&mut b, 2, &g);
        }
        b
    }
}

/// Every element of a PBF in wire order, through the shared oracle: kind,
/// id, nanodegree coordinates, tags as stored, refs, inline locations,
/// members and metadata claims. Wire order and pbfhogg's iteration order
/// agree except inside a group carrying several element fields out of kind
/// order; only `passthrough_reencode_writes_a_plain_before_dense_group_dense_first`
/// builds one, and states the reordering it expects.
fn ordered_elements(path: &Path) -> Vec<crate::common::NormalizedElement> {
    crate::common::read_in_file_order(path)
}

/// Every data block's kind, first and last id, and element count, in file
/// order.
fn block_layout(path: &Path) -> Vec<(&'static str, i64, i64, usize)> {
    use pbfhogg::{BlobDecode, BlobReader, Element};

    let mut out = Vec::new();
    for blob in BlobReader::from_path(path).expect("open pbf") {
        let blob = blob.expect("read blob");
        let BlobDecode::OsmData(block) = blob.decode().expect("decode blob") else {
            continue;
        };
        let elements: Vec<(&'static str, i64)> = block
            .elements()
            .map(|e| match e {
                Element::DenseNode(n) => ("node", n.id()),
                Element::Node(n) => ("node", n.id()),
                Element::Way(w) => ("way", w.id()),
                Element::Relation(r) => ("relation", r.id()),
                other => panic!("unexpected element {other:?}"),
            })
            .collect();
        let (first, last) = (elements[0], elements[elements.len() - 1]);
        assert!(
            elements.iter().all(|e| e.0 == first.0),
            "a block holds more than one kind: {elements:?}"
        );
        out.push((first.0, first.1, last.1, elements.len()));
    }
    out
}

/// Write a PBF whose header declares `features` (and `Sort.Type_then_ID`
/// when `sorted`) and whose data blobs are `blocks`, each `(indexed, bytes)`.
fn write_raw_block_pbf(path: &Path, sorted: bool, features: &[&str], blocks: &[(bool, Vec<u8>)]) {
    use pbfhogg::Compression;
    use pbfhogg::write::{HeaderBuilder, PbfWriter};

    let mut hb = HeaderBuilder::new();
    if sorted {
        hb = hb.sorted();
    }
    for feature in features {
        hb = hb.optional_feature(*feature);
    }
    let header = hb.build().expect("header");
    let file = std::fs::File::create(path).expect("create input");
    let mut writer = PbfWriter::new(file, Compression::default());
    writer.write_header(&header).expect("write header");
    for (indexed, bytes) in blocks {
        if *indexed {
            writer.write_primitive_block(bytes).expect("write block");
        } else {
            writer
                .write_primitive_block_no_indexdata(bytes)
                .expect("write block");
        }
    }
    writer.flush().expect("flush fixture");
}

/// The length-delimited `field` of a `BlobHeader` message.
fn blob_header_bytes(header: &[u8], wanted: u64) -> Vec<u8> {
    use crate::common::adversarial::read_varint;
    let mut pos = 0;
    while pos < header.len() {
        let (tag, n) = read_varint(&header[pos..]).expect("tag");
        pos += n;
        let (v, n) = read_varint(&header[pos..]).expect("value");
        pos += n;
        if tag & 7 == 2 {
            let end = pos + usize::try_from(v).expect("len");
            if tag >> 3 == wanted {
                return header[pos..end].to_vec();
            }
            pos = end;
        }
    }
    panic!("no field {wanted}");
}

/// For every OsmData frame, whether its `BlobHeader` carries indexdata
/// (field 2). Parsed independently of the crate's own frame reader.
fn data_blob_indexdata(path: &Path) -> Vec<bool> {
    data_blob_header_field(path, 2)
}

/// For every OsmData frame, whether its `BlobHeader` carries the
/// length-delimited `field` (2 indexdata, 4 tagdata).
fn data_blob_header_field(path: &Path, wanted: u64) -> Vec<bool> {
    use crate::common::adversarial::{locate_blobs, read_varint};

    let bytes = std::fs::read(path).expect("read pbf");
    let mut out = Vec::new();
    for frame in locate_blobs(&bytes) {
        let header = &bytes[frame.header_start..frame.header_end];
        let (mut pos, mut is_data, mut present) = (0, false, false);
        while pos < header.len() {
            let (tag, n) = read_varint(&header[pos..]).expect("tag");
            pos += n;
            let (field, wire) = (tag >> 3, tag & 7);
            let (v, n) = read_varint(&header[pos..]).expect("value");
            pos += n;
            if wire == 2 {
                let len = usize::try_from(v).expect("len");
                if field == 1 {
                    is_data = &header[pos..pos + len] == b"OSMData";
                }
                present |= field == wanted;
                pos += len;
            }
        }
        if is_data {
            out.push(present);
        }
    }
    out
}

/// The advised indexing recipe, `pbfhogg cat <input> -o indexed.osm.pbf`,
/// must index a blob whose block no single index can describe instead of
/// copying it through unindexed - otherwise the command that refused the
/// input refuses the recipe's output again. Plain cat re-encodes such a
/// block into single-kind blocks, in element order, splitting at a change of
/// kind and at the block cap but not where node metadata presence flips (the
/// builder gives such nodes their own group, inventing no metadata), and
/// drops an element-less block.
#[test]
fn passthrough_reencodes_unclassifiable_blocks_into_indexed_ones() {
    let invocation_scratch = pbfhogg_test_scratch::scratch();
    use pbfhogg::Compression;
    use pbfhogg::write::{BlockBuilder, HeaderBuilder, PbfWriter};

    let dir = crate::common::test_scratch();
    let input = dir.path().join("unclassifiable.osm.pbf");
    let output = dir.path().join("indexed.osm.pbf");

    let alice = 8;
    let meta = pb::info(3, alice);
    let header = HeaderBuilder::new().sorted().build().expect("header");
    let file = std::fs::File::create(&input).expect("create input");
    let mut writer = PbfWriter::new(file, Compression::default());
    writer.write_header(&header).expect("write header");

    // 1. No elements: one empty group. First, so the first-blob probe sees
    //    an unindexed blob too.
    writer
        .write_primitive_block_no_indexdata(&pb::block(&[vec![]]))
        .expect("write empty block");
    // 2. One group carrying two element fields: dense nodes 1 and 2 with
    //    metadata, then plain node 3 without (a Some -> None flip).
    writer
        .write_primitive_block_no_indexdata(&pb::block(&[vec![
            (2, pb::dense(&[(1, 3), (2, 3)], alice)),
            (1, pb::node(3, None)),
        ]]))
        .expect("write multi-field block");
    // 3. An ordinary unindexed node block: the reindex arm.
    let mut bb = BlockBuilder::new();
    bb.add_node(4, 40, 80, [("name", "a")], None);
    bb.add_node(5, 50, 100, [], None);
    let bytes = bb.take().expect("take").expect("block").to_vec();
    writer
        .write_primitive_block_no_indexdata(&bytes)
        .expect("write ordinary block");
    // 4. Kinds mixed across groups: node 6 with the Osmosis -1 version,
    //    whose slot is kept (as version 0, its other fields intact), then
    //    8001 nodes with metadata (one run over the 8000 cap), then two
    //    ways.
    let mut nodes = vec![(6, -1), (7, 3)];
    nodes.extend((100..8100).map(|id| (id, 3)));
    writer
        .write_primitive_block_no_indexdata(&pb::block(&[
            vec![(2, pb::dense(&nodes, alice))],
            vec![
                (3, pb::way(10, &[1, 2], None, &meta)),
                (3, pb::way(11, &[2, 3], None, &meta)),
            ],
        ]))
        .expect("write mixed node/way block");
    // 5. An ordinary indexed way block: the raw-copy arm.
    bb.add_way(12, [("highway", "path")], &[4, 5], None);
    let bytes = bb.take().expect("take").expect("block").to_vec();
    writer
        .write_primitive_block(&bytes)
        .expect("write indexed block");
    // 6. Kinds mixed across groups: a way with inline locations, then a
    //    relation with roles.
    writer
        .write_primitive_block_no_indexdata(&pb::block(&[
            vec![(3, pb::way(13, &[4, 5], Some(&[(40, 80), (50, 100)]), &meta))],
            vec![(4, pb::relation(20, &[(10, 1, 7), (1, 0, 0)], &meta))],
        ]))
        .expect("write mixed way/relation block");
    writer.flush().expect("flush fixture");
    drop(writer);

    // Only the ordinary way block carries indexdata in the input.
    assert_eq!(
        data_blob_indexdata(&input),
        [false, false, false, false, true, false]
    );

    // A command that needs indexdata on every blob refuses the input.
    CliInvoker::new(&invocation_scratch)
        .arg("renumber")
        .arg(&input)
        .arg("-o")
        .arg(dir.path().join("renumbered-input.osm.pbf"))
        .assert_refused("indexdata");

    let out = CliInvoker::new(&invocation_scratch)
        .arg("cat")
        .arg(&input)
        .arg("-o")
        .arg(&output)
        .run();
    assert!(out.status.success(), "cat failed:\n{}", out.stderr_str());
    out.assert_stderr_contains(
        "Rebuilt elements from 4 input blobs (8009 elements written); 2 blobs passed through",
    );
    // The reindexed ordinary block passed through but was opened to scan it:
    // the four rebuilt blobs and it.
    out.assert_stderr_contains("Opened the payloads of 5 input blobs");
    // The note tells the three rebuilt blobs from the omitted empty one.
    out.assert_stderr_contains("Note: 3 blobs held blocks no single index describes");
    out.assert_stderr_contains("; 1 more such blobs yielded no elements and were omitted");

    // Every data blob is indexed, and the splits are the expected ones. The
    // empty block is gone.
    assert_eq!(data_blob_indexdata(&output), [true; 8]);
    assert_eq!(
        block_layout(&output),
        [
            ("node", 1, 3, 3),
            ("node", 4, 5, 2),
            ("node", 6, 8097, 8000),
            ("node", 8098, 8099, 2),
            ("way", 10, 11, 2),
            ("way", 12, 12, 1),
            ("way", 13, 13, 1),
            ("relation", 20, 20, 1),
        ]
    );

    // Same elements, same order, same content.
    assert_eq!(ordered_elements(&output), ordered_elements(&input));

    // The recipe's output passes the gate that refused its input.
    CliInvoker::new(&invocation_scratch)
        .arg("renumber")
        .arg(&output)
        .arg("-o")
        .arg(dir.path().join("renumbered-output.osm.pbf"))
        .assert_success();
}

/// A group carrying plain nodes before its `DenseNodes` field is re-encoded
/// in pbfhogg's in-group order - the group's dense nodes, then its plain
/// nodes - not in its field order, which libosmium follows. DEVIATIONS.md
/// records the difference; this pins the order plain cat writes.
#[test]
fn passthrough_reencode_writes_a_plain_before_dense_group_dense_first() {
    let invocation_scratch = pbfhogg_test_scratch::scratch();
    let dir = crate::common::test_scratch();
    let input = dir.path().join("plain-before-dense.osm.pbf");
    let output = dir.path().join("indexed.osm.pbf");

    let alice = 8;
    write_raw_block_pbf(
        &input,
        false,
        &[],
        &[(
            false,
            pb::block(&[vec![
                (1, pb::node(1, None)),
                (1, pb::node(2, None)),
                (2, pb::dense(&[(3, 3), (4, 3)], alice)),
            ]]),
        )],
    );

    CliInvoker::new(&invocation_scratch)
        .arg("cat")
        .arg(&input)
        .arg("-o")
        .arg(&output)
        .assert_success();

    // Dense nodes 3 and 4 first, then plain nodes 1 and 2, in one block: the
    // flip in metadata presence starts a group, not a block.
    assert_eq!(block_layout(&output), [("node", 3, 2, 4)]);
    let wire = ordered_elements(&input);
    assert_eq!(wire.len(), 4);
    let expected = vec![
        wire[2].clone(),
        wire[3].clone(),
        wire[0].clone(),
        wire[1].clone(),
    ];
    assert_eq!(ordered_elements(&output), expected);
}

/// The re-encode keeps the input's element order, not type-then-ID order:
/// an unsorted block with repeated kind changes and descending ids within a
/// run comes out in the same sequence, one block per run.
#[test]
fn passthrough_reencode_keeps_unsorted_element_order() {
    let invocation_scratch = pbfhogg_test_scratch::scratch();
    let dir = crate::common::test_scratch();
    let input = dir.path().join("unsorted.osm.pbf");
    let output = dir.path().join("indexed.osm.pbf");
    let meta = pb::info(1, 8);
    write_raw_block_pbf(
        &input,
        false,
        &[],
        &[(
            false,
            pb::block(&[
                vec![(3, pb::way(31, &[9, 5], None, &meta))],
                vec![(1, pb::node(9, Some(&meta))), (1, pb::node(5, Some(&meta)))],
                vec![
                    (3, pb::way(30, &[5, 9], None, &meta)),
                    (3, pb::way(2, &[9], None, &meta)),
                ],
                vec![(1, pb::node(1, Some(&meta)))],
            ]),
        )],
    );

    let out = CliInvoker::new(&invocation_scratch)
        .arg("cat")
        .arg(&input)
        .arg("-o")
        .arg(&output)
        .run();
    assert!(out.status.success(), "cat failed:\n{}", out.stderr_str());
    assert_eq!(ordered_elements(&output), ordered_elements(&input));
    assert_eq!(
        block_layout(&output),
        [
            ("way", 31, 31, 1),
            ("node", 9, 5, 2),
            ("way", 30, 2, 2),
            ("node", 1, 1, 1),
        ]
    );
    assert_eq!(data_blob_indexdata(&output), [true; 4]);
}

/// `cat --dedupe` and `sort` share one merge engine, and on an unindexed
/// input it indexes the way plain `cat` does: a blob one index describes is
/// copied under indexdata and tagdata scanned from it, an element-less blob
/// is omitted, and a block holding several kinds is merged per kind into
/// type order (plain `cat` keeps input order, so it only splits). Both used
/// to fail on the empty and the mixed blocks with "failed to scan block IDs".
#[test]
fn merge_engine_places_blocks_no_single_index_describes() {
    let invocation_scratch = pbfhogg_test_scratch::scratch();
    use pbfhogg::write::BlockBuilder;

    let dir = crate::common::test_scratch();
    let input = dir.path().join("unclassifiable.osm.pbf");
    let meta = pb::info(3, 8);
    let mut bb = BlockBuilder::new();
    bb.add_node(3, 30, 60, [("name", "a")], None);
    bb.add_node(4, 40, 80, [], None);
    let ordinary = bb.take().expect("take").expect("block").to_vec();
    write_raw_block_pbf(
        &input,
        true,
        &[],
        &[
            // Holds nothing: omitted.
            (false, pb::block(&[vec![]])),
            // Nodes 1 and 2, then way 10.
            (
                false,
                pb::block(&[
                    vec![(2, pb::dense(&[(1, 3), (2, 3)], 8))],
                    vec![(3, pb::way(10, &[1, 2], None, &meta))],
                ]),
            ),
            // One kind: reframed with its scanned index and tag keys.
            (false, ordinary),
            // One group carrying dense nodes 5 and a plain node 6: one kind,
            // but no single index, so restructured all the same.
            (
                false,
                pb::block(&[vec![(2, pb::dense(&[(5, 3)], 8)), (1, pb::node(6, None))]]),
            ),
            // Way 11, then relation 20.
            (
                false,
                pb::block(&[
                    vec![(3, pb::way(11, &[3, 4], None, &meta))],
                    vec![(4, pb::relation(20, &[(10, 1, 7)], &meta))],
                ]),
            ),
        ],
    );
    assert_eq!(
        data_blob_header_field(&input, 4),
        [false; 5],
        "the input carries no tagdata, so the output's must be scanned"
    );

    let dedupe_out = dir.path().join("dedupe.osm.pbf");
    let sort_out = dir.path().join("sort.osm.pbf");
    let dedupe = run_dedupe(&[&input], &dedupe_out);
    let sort = CliInvoker::new(&invocation_scratch)
        .arg("sort")
        .arg(&input)
        .arg("-o")
        .arg(&sort_out)
        .arg("--force")
        .run();
    for (name, out) in [("dedupe", &dedupe), ("sort", &sort)] {
        assert!(out.status.success(), "{name}:\n{}", out.stderr_str());
        out.assert_stderr_contains("3 blobs held blocks no single index describes");
        out.assert_stderr_contains("1 blobs held no elements and were omitted");
    }
    dedupe.assert_stderr_contains(
        "Merged 9 elements: 6 nodes, 2 ways, 1 relations \
         (5 blobs: 1 passthrough, 3 rewritten, 1 omitted, 0 duplicates removed)",
    );
    sort.assert_stderr_contains(
        "Sorted 6 nodes, 2 ways, 1 relations (5 blobs: 1 passthrough, 3 rewritten, 1 omitted)",
    );

    for output in [&dedupe_out, &sort_out] {
        assert_eq!(
            block_layout(output),
            [
                ("node", 1, 2, 2),
                ("node", 3, 4, 2),
                ("node", 5, 6, 2),
                ("way", 10, 10, 1),
                ("way", 11, 11, 1),
                ("relation", 20, 20, 1),
            ]
        );
        assert_eq!(data_blob_indexdata(output), [true; 6]);
        assert!(
            data_blob_header_field(output, 4)[1],
            "the reframed passthrough carries its scanned tag keys"
        );
        // The pass that refuses an unindexed blob accepts the output.
        CliInvoker::new(&invocation_scratch)
            .arg("check")
            .arg("--index")
            .arg(output)
            .assert_success();
    }
}

/// Two frames no single index describes, each holding ways with inline
/// coordinates: dense nodes 1-4 then ways 10 and 11, and way 12 then
/// relation 20. Way IDs ascend and the frames' way ranges are disjoint, so
/// restructuring is the only reason the merge engine rewrites them. Way 11
/// carries refs and no coordinates when `strip_way_11`.
fn write_restructured_located_ways(path: &Path, strip_way_11: bool) {
    let meta = pb::info(3, 8);
    let way_11_locations: &[(i64, i64)] = &[(14, 24), (13, 23), (12, 22)];
    write_raw_block_pbf(
        path,
        true,
        &["LocationsOnWays"],
        &[
            (
                false,
                pb::block(&[
                    vec![(2, pb::dense(&[(1, 3), (2, 3), (3, 3), (4, 3)], 8))],
                    vec![
                        (3, pb::way(10, &[1, 2], Some(&[(11, 21), (12, 22)]), &meta)),
                        (
                            3,
                            pb::way(
                                11,
                                &[4, 3, 2],
                                (!strip_way_11).then_some(way_11_locations),
                                &meta,
                            ),
                        ),
                    ],
                ]),
            ),
            (
                false,
                pb::block(&[
                    vec![(3, pb::way(12, &[3, 1], Some(&[(13, 23), (11, 21)]), &meta))],
                    vec![(4, pb::relation(20, &[(10, 1, 7)], &meta))],
                ]),
            ),
        ],
    );
}

/// A way as `(id, refs, inline decimicro coordinates)`.
type LocatedWay = (i64, Vec<i64>, Vec<(i32, i32)>);

/// Every way of a PBF, in file order.
fn located_ways(path: &Path) -> Vec<LocatedWay> {
    let mut ways = Vec::new();
    for blob in pbfhogg::BlobReader::from_path(path).expect("open") {
        let blob = blob.expect("blob");
        let pbfhogg::BlobDecode::OsmData(block) = blob.decode().expect("decode") else {
            continue;
        };
        for element in block.elements() {
            if let pbfhogg::Element::Way(w) = element {
                let locs = w
                    .node_locations()
                    .map(|l| {
                        (
                            l.decimicro_lat().expect("representable"),
                            l.decimicro_lon().expect("representable"),
                        )
                    })
                    .collect();
                ways.push((w.id(), w.refs().collect(), locs));
            }
        }
    }
    ways
}

/// The user ID of every way of a PBF, in file order.
fn way_uids(path: &Path) -> Vec<Option<i32>> {
    let mut uids = Vec::new();
    for blob in pbfhogg::BlobReader::from_path(path).expect("open") {
        let blob = blob.expect("blob");
        let pbfhogg::BlobDecode::OsmData(block) = blob.decode().expect("decode") else {
            continue;
        };
        for element in block.elements() {
            if let pbfhogg::Element::Way(w) = element {
                uids.push(w.info().uid());
            }
        }
    }
    uids
}

/// `sort` and `cat --dedupe` rewrite the way entries of a restructured
/// frame through the sweep's sorted views; on an input declaring
/// `LocationsOnWays` each way keeps its own inline coordinates and the
/// output keeps the declaration.
#[test]
fn merge_engine_restructured_way_rewrite_keeps_inline_way_locations() {
    let invocation_scratch = pbfhogg_test_scratch::scratch();
    let dir = crate::common::test_scratch();
    let input = dir.path().join("restructured-located.osm.pbf");
    write_restructured_located_ways(&input, false);
    let want = vec![
        (10, vec![1, 2], vec![(11, 21), (12, 22)]),
        (11, vec![4, 3, 2], vec![(14, 24), (13, 23), (12, 22)]),
        (12, vec![3, 1], vec![(13, 23), (11, 21)]),
    ];
    assert_eq!(located_ways(&input), want, "fixture ways");

    let dedupe_out = dir.path().join("dedupe.osm.pbf");
    let sort_out = dir.path().join("sort.osm.pbf");
    let dedupe = run_dedupe(&[&input], &dedupe_out);
    let sort = CliInvoker::new(&invocation_scratch)
        .arg("sort")
        .arg(&input)
        .arg("-o")
        .arg(&sort_out)
        .arg("--force")
        .run();
    for (name, out) in [("dedupe", &dedupe), ("sort", &sort)] {
        assert!(out.status.success(), "{name}:\n{}", out.stderr_str());
        out.assert_stderr_contains("Note: 2 blobs held blocks no single index describes");
        let stderr = out.stderr_str();
        assert!(
            !stderr.contains("which the output does not declare"),
            "{name} warned of a loss: {stderr}"
        );
    }
    dedupe.assert_stderr_contains(
        "Merged 8 elements: 4 nodes, 3 ways, 1 relations \
         (2 blobs: 0 passthrough, 2 rewritten, 0 duplicates removed)",
    );
    sort.assert_stderr_contains(
        "Sorted 4 nodes, 3 ways, 1 relations (2 blobs: 0 passthrough, 2 rewritten)",
    );
    for output in [&dedupe_out, &sort_out] {
        let header = crate::common::read_header(output);
        assert!(header.has_locations_on_ways());
        assert!(header.is_sorted());
        assert_eq!(located_ways(output), want);
    }
}

/// The restructured rewrite refuses a way with refs and no coordinates in
/// an input declaring `LocationsOnWays`, as the overlap and intra-blob
/// rewrites do.
#[test]
fn merge_engine_restructured_way_rewrite_refuses_a_way_without_the_declared_locations() {
    let invocation_scratch = pbfhogg_test_scratch::scratch();
    let dir = crate::common::test_scratch();
    let input = dir.path().join("restructured-stripped.osm.pbf");
    write_restructured_located_ways(&input, true);
    let dedupe = run_dedupe(&[&input], &dir.path().join("dedupe.osm.pbf"));
    assert_eq!(dedupe.status.code(), Some(2), "{}", dedupe.stderr_str());
    dedupe.assert_stderr_contains("0 inline location(s)");
    // Also of a duplicate that would not be written, naming the input it is in.
    let good = dir.path().join("restructured-located.osm.pbf");
    write_restructured_located_ways(&good, false);
    let dedupe = run_dedupe(&[&good, &input], &dir.path().join("dedupe.osm.pbf"));
    assert_eq!(dedupe.status.code(), Some(2), "{}", dedupe.stderr_str());
    dedupe
        .assert_stderr_contains("way 11: ")
        .assert_stderr_contains(&format!("--clean uid {}", input.display()));
    CliInvoker::new(&invocation_scratch)
        .arg("sort")
        .arg(&input)
        .arg("-o")
        .arg(dir.path().join("sort.osm.pbf"))
        .arg("--force")
        .assert_refused("0 inline location(s)");
}

/// Plain `cat` and `cat --repair` encode such a frame anew too, and refuse the
/// way for the same reason: its output would go on declaring what the way does
/// not have, and `sort`, which copies the blobs `cat` indexed, would no longer
/// see it. Each command of the advice does what it says: the first on input
/// without indexdata, and the second, which the first can follow, on that and on
/// input that has indexdata in part.
#[test]
fn passthrough_reencode_refuses_a_way_without_the_declared_locations() {
    let invocation_scratch = pbfhogg_test_scratch::scratch();
    let dir = crate::common::test_scratch();
    let input = dir.path().join("in.osm.pbf");
    let other = dir.path().join("other.osm.pbf");
    let output = dir.path().join("out.osm.pbf");
    let unlocated = dir.path().join("unlocated.osm.pbf");
    let located = dir.path().join("located.osm.pbf");
    let run = |args: &[&str], input: &Path, output: &Path| {
        CliInvoker::new(&invocation_scratch)
            .args(args)
            .args(["-O", "-o"])
            .arg(output)
            .arg(input)
    };
    write_restructured_located_ways(&other, false);
    write_restructured_located_ways(&input, true);
    for args in [&["cat"][..], &["cat", "--repair"]] {
        let refused = run(args, &input, &output).assert_refused("way 11: ");
        refused
            .assert_stderr_contains("3 node ref(s) and 0 inline location(s)")
            .assert_stderr_contains(&input.display().to_string())
            .assert_stderr_contains("pbfhogg add-locations-to-ways --keep-untagged-nodes ")
            .assert_stderr_lacks("several inputs");
        run(args, &other, &output)
            .arg(&input)
            .assert_refused("way 11: ")
            .assert_stderr_contains(&format!(" --clean uid {}", input.display()))
            .assert_stderr_contains("several inputs");
        assert!(!output.exists());
    }

    let check_located = || {
        CliInvoker::new(&invocation_scratch)
            .args(["check", "--locations"])
            .arg(&located)
            .assert_success();
        assert!(crate::common::read_header(&located).has_locations_on_ways());
    };
    let locate = ["add-locations-to-ways", "--keep-untagged-nodes"];
    run(&[locate[0], locate[1], "--force"], &input, &located).assert_success();
    check_located();
    run(&["cat", "--clean", "uid"], &input, &unlocated).assert_success();
    assert!(!crate::common::read_header(&unlocated).has_locations_on_ways());
    let ways = located_ways(&unlocated);
    assert!(ways.len() == 3 && ways.iter().all(|way| way.2.is_empty()));
    assert_eq!(way_uids(&input), [Some(5); 3]);
    // Cleaned is 0, as osmium writes it.
    assert_eq!(way_uids(&unlocated), [Some(0); 3]);
    run(&locate, &unlocated, &located).assert_success();
    check_located();

    // It is the output's declaration that counts: beside an input that does not
    // declare locations, all ways are written with what they have.
    let plain = dir.path().join("plain.osm.pbf");
    let mut bb = pbfhogg::write::BlockBuilder::new();
    bb.add_way(1, [], &[1], None);
    let way = bb.take().expect("take").expect("block").to_vec();
    write_raw_block_pbf(&plain, false, &[], &[(true, way)]);
    for args in [&["cat"][..], &["cat", "--repair"]] {
        run(args, &input, &output).arg(&plain).assert_success();
        assert!(!crate::common::read_header(&output).has_locations_on_ways());
        let mut want = located_ways(&input);
        want.extend(located_ways(&plain));
        assert_eq!(located_ways(&output), want);
        std::fs::remove_file(&output).expect("remove");
    }

    // Indexdata on the first blob only, and metadata to repair beside the way:
    // the advice keeps the repair.
    let meta = pb::info(3, 8);
    let mut repeated = pb::node(1, Some(&meta));
    pb::bytes(&mut repeated, 4, &meta);
    let mut bb = pbfhogg::write::BlockBuilder::new();
    bb.add_node(2, 20, 40, [], None);
    let node = bb.take().expect("take").expect("block").to_vec();
    write_raw_block_pbf(
        &input,
        false,
        &["LocationsOnWays"],
        &[
            (true, node),
            (
                false,
                pb::block(&[
                    vec![(1, repeated)],
                    vec![(3, pb::way(11, &[1, 2], None, &meta))],
                ]),
            ),
        ],
    );
    std::fs::remove_file(&unlocated).expect("remove");
    run(&["cat", "--repair"], &input, &output)
        .assert_refused("way 11: ")
        .assert_stderr_contains("pbfhogg cat --repair --clean uid ");
    assert!(!output.exists());
    // The repair looks into an indexed blob too, whatever its indexdata says.
    let bytes = std::fs::read(&input).expect("read");
    let frame = crate::common::adversarial::locate_blobs(&bytes)[1];
    let index = blob_header_bytes(&bytes[frame.header_start..frame.header_end], 2);
    let indexed = dir.path().join("indexed.osm.pbf");
    std::fs::write(&indexed, with_header_field(&bytes, 2, 2, &index)).expect("write");
    assert_eq!(data_blob_indexdata(&indexed), [true, true]);
    run(&["cat", "--repair"], &indexed, &output).assert_refused("way 11: ");
    assert!(!output.exists());
    run(&["cat", "--repair", "--clean", "uid"], &input, &unlocated).assert_success();
    run(&locate, &unlocated, &located).assert_success();
    check_located();
}

/// A malformed payload keeps its own error through the merge engine's scan,
/// located at its frame, rather than the old "failed to scan block IDs".
#[test]
fn merge_engine_reports_a_malformed_payload_as_itself() {
    let dir = crate::common::test_scratch();
    let input = dir.path().join("malformed.osm.pbf");
    write_raw_block_pbf(&input, true, &[], &[(false, vec![0x80])]);
    let output = dir.path().join("out.osm.pbf");
    let out = run_dedupe(&[&input], &output);
    assert_eq!(out.status.code(), Some(2), "{}", out.stderr_str());
    let stderr = out.stderr_str();
    assert!(!stderr.contains("failed to scan block IDs"), "{stderr}");
    assert!(
        stderr.contains(&input.display().to_string()) && stderr.contains("at byte offset"),
        "the error must name its frame; stderr:\n{stderr}"
    );
}

/// `sort` decodes every blob of an input whose header does not claim
/// `Sort.Type_then_ID`, so it knows when a blob's indexdata is false. It
/// plans on the scanned index, and must not then copy the false claim into
/// an output declared sorted: such a blob is copied under indexdata scanned
/// from its payload, and the output passes `check --index`.
#[test]
fn sort_replaces_indexdata_it_found_false() {
    let invocation_scratch = pbfhogg_test_scratch::scratch();
    use pbfhogg::write::BlockBuilder;

    let dir = crate::common::test_scratch();
    let honest = dir.path().join("honest.osm.pbf");
    let mut bb = BlockBuilder::new();
    bb.add_node(1, 10, 10, [("name", "a")], None);
    bb.add_node(2, 20, 20, [], None);
    let nodes = bb.take().expect("take").expect("block").to_vec();
    bb.add_way(10, [("highway", "path")], &[1, 2], None);
    let ways = bb.take().expect("take").expect("block").to_vec();
    write_raw_block_pbf(&honest, false, &[], &[(true, nodes), (true, ways)]);

    // `--corrupt-indexdata` inflates every blob's count and max_id.
    let lying = dir.path().join("lying.osm.pbf");
    CliInvoker::new(&invocation_scratch)
        .arg("degrade")
        .arg(&honest)
        .arg("-o")
        .arg(&lying)
        .arg("--corrupt-indexdata")
        .assert_success();
    let refused = CliInvoker::new(&invocation_scratch)
        .arg("check")
        .arg("--index")
        .arg(&lying)
        .run();
    assert_eq!(refused.status.code(), Some(1), "{}", refused.stderr_str());

    let output = dir.path().join("sorted.osm.pbf");
    let out = CliInvoker::new(&invocation_scratch)
        .arg("sort")
        .arg(&lying)
        .arg("-o")
        .arg(&output)
        .run();
    assert!(out.status.success(), "{}", out.stderr_str());
    out.assert_stderr_contains("2 blobs carried indexdata their payload contradicts");
    out.assert_stderr_contains("(2 blobs: 2 passthrough, 0 rewritten)");
    CliInvoker::new(&invocation_scratch)
        .arg("check")
        .arg("--index")
        .arg(&output)
        .assert_success();
    assert_eq!(ordered_elements(&output), ordered_elements(&honest));
}

/// The bbox half of the same rule, which is `check --index`'s: with kind,
/// count and IDs honest, a stored node box too small for the nodes, and any
/// stored box over a node coordinate outside the decimicrodegree range, are
/// false claims `sort` replaces, and its output passes `check --index`.
#[test]
fn sort_replaces_a_false_bbox_by_the_check_index_rule() {
    let invocation_scratch = pbfhogg_test_scratch::scratch();
    use pbfhogg::write::BlockBuilder;

    let dir = crate::common::test_scratch();
    let honest = dir.path().join("honest.osm.pbf");
    let mut bb = BlockBuilder::new();
    bb.add_node(1, 10, 10, [], None);
    bb.add_node(2, 20, 20, [], None);
    let nodes = bb.take().expect("take").expect("block").to_vec();
    write_raw_block_pbf(&honest, false, &[], &[(true, nodes)]);
    let bytes = std::fs::read(&honest).expect("read fixture");

    // Frame 1 is the node blob. Too small: a box at (1, 1), bytes 26..42 of
    // the index. Out of range: a top-level lat_offset (field 19) of i64::MAX,
    // the last occurrence and so the one the scan and the decoder read.
    let too_small = crate::common::adversarial::mutate_blob_header_indexdata(&bytes, 1, |ix| {
        for word in ix[26..42].as_chunks_mut::<4>().0 {
            *word = 1i32.to_le_bytes();
        }
    });
    let out_of_range = crate::common::adversarial::mutate_blob_payload(&bytes, 1, |p| {
        p.extend_from_slice(&[0x98, 0x01]);
        crate::common::adversarial::write_varint(p, i64::MAX.cast_unsigned());
    });

    for (name, lying_bytes, detail) in [
        (
            "small",
            too_small,
            "does not contain the blob's coordinates",
        ),
        ("far", out_of_range, "outside the decimicrodegree range"),
    ] {
        let lying = dir.path().join(format!("{name}.osm.pbf"));
        std::fs::write(&lying, lying_bytes).expect("write lying fixture");
        let refused = CliInvoker::new(&invocation_scratch)
            .arg("check")
            .arg("--index")
            .arg(&lying)
            .run();
        assert_eq!(
            refused.status.code(),
            Some(1),
            "{name}: {}",
            refused.stderr_str()
        );
        refused.assert_stdout_contains(detail);

        let output = dir.path().join(format!("{name}-sorted.osm.pbf"));
        let out = CliInvoker::new(&invocation_scratch)
            .arg("sort")
            .arg(&lying)
            .arg("-o")
            .arg(&output)
            .run();
        assert!(out.status.success(), "{name}: {}", out.stderr_str());
        out.assert_stderr_contains("1 blobs carried indexdata their payload contradicts");
        CliInvoker::new(&invocation_scratch)
            .arg("check")
            .arg("--index")
            .arg(&output)
            .assert_success();
    }

    // Counterpart: the honest file under the same unclaimed header keeps its
    // indexdata, so the rule is not "always reframe".
    let output = dir.path().join("honest-sorted.osm.pbf");
    let out = CliInvoker::new(&invocation_scratch)
        .arg("sort")
        .arg(&honest)
        .arg("-o")
        .arg(&output)
        .run();
    assert!(out.status.success(), "{}", out.stderr_str());
    assert!(
        !out.stderr_str().contains("their payload contradicts"),
        "{}",
        out.stderr_str()
    );
}

/// A copy of `pbf` whose frame `frame` carries `field` (length-delimited,
/// `bytes`) appended to its BlobHeader, everything else unchanged.
fn with_header_field(pbf: &[u8], frame: usize, field: u8, bytes: &[u8]) -> Vec<u8> {
    let target = crate::common::adversarial::locate_blobs(pbf)[frame];
    let mut header = pbf[target.header_start..target.header_end].to_vec();
    header.push(field << 3 | 2);
    header.push(u8::try_from(bytes.len()).expect("short field"));
    header.extend_from_slice(bytes);
    let mut out = pbf[..target.frame_start].to_vec();
    out.extend_from_slice(&u32::try_from(header.len()).expect("header").to_be_bytes());
    out.extend_from_slice(&header);
    out.extend_from_slice(&pbf[target.blob_start..]);
    out
}

/// A way blob `sort` reframes for a false index keeps every other header
/// field, its field-5 way members included (the payload, and so each way's
/// position, is unchanged), so the output keeps declaring `WayMembers-v1`.
/// The reframe used to rebuild the header from the index and tag keys
/// alone, dropping field 5 and with it the declaration.
#[test]
fn sort_keeps_way_members_when_it_reframes_a_false_way_index() {
    let invocation_scratch = pbfhogg_test_scratch::scratch();
    use pbfhogg::write::BlockBuilder;

    let dir = crate::common::test_scratch();
    let honest = dir.path().join("honest.osm.pbf");
    let mut bb = BlockBuilder::new();
    bb.add_node(1, 10, 10, [], None);
    bb.add_node(2, 20, 20, [], None);
    let nodes = bb.take().expect("take").expect("block").to_vec();
    bb.add_way(10, [("highway", "path")], &[1, 2], None);
    let ways = bb.take().expect("take").expect("block").to_vec();
    write_raw_block_pbf(
        &honest,
        false,
        &["pbfhogg.WayMembers-v1"],
        &[(true, nodes), (true, ways)],
    );

    // Frames: the header, the node blob, the way blob. Inflate the way
    // blob's count (bytes 18..26 of the index).
    let bytes = std::fs::read(&honest).expect("read fixture");
    let lying_bytes = crate::common::adversarial::mutate_blob_header_indexdata(&bytes, 2, |ix| {
        let count = u64::from_le_bytes(ix[18..26].try_into().expect("count"));
        ix[18..26].copy_from_slice(&(count + 1).to_le_bytes());
    });
    // Field 5: WayMembers v1, one way, not a member.
    let lying_bytes = with_header_field(&lying_bytes, 2, 5, &[1, 1, 0]);
    let lying = dir.path().join("lying.osm.pbf");
    std::fs::write(&lying, lying_bytes).expect("write lying fixture");
    assert!(crate::common::read_header(&lying).has_way_members_v1());
    assert_eq!(data_blob_header_field(&lying, 5), vec![false, true]);

    let output = dir.path().join("sorted.osm.pbf");
    let out = CliInvoker::new(&invocation_scratch)
        .arg("sort")
        .arg(&lying)
        .arg("-o")
        .arg(&output)
        .run();
    assert!(out.status.success(), "{}", out.stderr_str());
    out.assert_stderr_contains("1 blobs carried indexdata their payload contradicts");
    assert!(
        crate::common::read_header(&output).has_way_members_v1(),
        "the reframed way blob keeps field 5, so WayMembers-v1 stays"
    );
    assert_eq!(
        data_blob_header_field(&output, 5),
        vec![false, true],
        "field 5 survives the reframe"
    );
    CliInvoker::new(&invocation_scratch)
        .arg("check")
        .arg("--index")
        .arg(&output)
        .assert_success();
}

/// The re-encode cannot write `WayMembers-v1` (blob field 5) or
/// `SharedNodePins-v1` (way field 20). Where the output header declares one,
/// a way in an unclassifiable block is refused, located at its input frame,
/// rather than written without the enrichment the header promised.
#[test]
fn passthrough_reencode_refuses_to_drop_a_declared_way_enrichment() {
    let invocation_scratch = pbfhogg_test_scratch::scratch();
    let dir = crate::common::test_scratch();
    let meta = pb::info(1, 8);
    let mut pinned = pb::way(10, &[1, 2], None, &meta);
    pb::bytes(&mut pinned, 20, &[1]);
    let mixed =
        |way: Vec<u8>| pb::block(&[vec![(2, pb::dense(&[(1, 1), (2, 1)], 8))], vec![(3, way)]]);
    let indexed_node = {
        let mut bb = pbfhogg::write::BlockBuilder::new();
        bb.add_node(100, 0, 0, [], None);
        bb.take().expect("take").expect("block").to_vec()
    };

    let members = dir.path().join("way-members.osm.pbf");
    write_raw_block_pbf(
        &members,
        false,
        &["pbfhogg.WayMembers-v1"],
        &[
            (true, indexed_node),
            (false, mixed(pb::way(10, &[1, 2], None, &meta))),
        ],
    );
    // Neither does it matter if the first data blob is unindexed.
    let pins = dir.path().join("pins.osm.pbf");
    write_raw_block_pbf(
        &pins,
        false,
        &["pbfhogg.SharedNodePins-v1"],
        &[(false, mixed(pinned))],
    );

    for (input, feature) in [
        (&members, "pbfhogg.WayMembers-v1"),
        (&pins, "pbfhogg.SharedNodePins-v1"),
    ] {
        let output = dir.path().join("out.osm.pbf");
        let out = CliInvoker::new(&invocation_scratch)
            .arg("cat")
            .arg(input)
            .arg("-o")
            .arg(&output)
            .run();
        assert_eq!(
            out.status.code(),
            Some(2),
            "{feature}: {}",
            out.stderr_str()
        );
        let stderr = out.stderr_str();
        assert!(
            stderr.contains(feature) && stderr.contains("re-encoding"),
            "{feature}: {stderr}"
        );
        assert!(
            stderr.contains(&input.display().to_string()) && stderr.contains("at byte offset"),
            "{feature}: the refusal must name its input frame; stderr:\n{stderr}"
        );
        assert!(
            !output.exists(),
            "{feature}: a refused cat published output"
        );

        // The advice names the one command that takes the file, and what it
        // costs, which the run says too.
        assert!(
            stderr.contains("pbfhogg sort --distrust-metadata")
                && stderr.contains("WayMembers-v1 and pbfhogg.SharedNodePins-v1")
                && !stderr.contains("--reindex"),
            "{feature}: {stderr}"
        );
        let sorted = dir.path().join("sorted.osm.pbf");
        CliInvoker::new(&invocation_scratch)
            .args(["sort", "--distrust-metadata", "-O", "-o"])
            .arg(&sorted)
            .arg(input)
            .assert_success()
            .assert_stderr_contains(&format!("the input declares {feature}"));
        let header = crate::common::read_header(&sorted);
        assert!(!header.has_way_members_v1() && !header.has_shared_node_pins_v1());
    }
}

/// A blob of several kinds that also needs `--repair`: sort cannot read it, and
/// the repair cannot keep the pins. The advice of the second names the way out.
#[test]
fn a_repair_that_cannot_keep_the_pins_names_what_takes_the_file() {
    let invocation_scratch = pbfhogg_test_scratch::scratch();
    let dir = crate::common::test_scratch();
    let input = dir.path().join("in.osm.pbf");
    let output = dir.path().join("out.osm.pbf");
    let meta = pb::info(1, 8);
    let mut way = pb::way(10, &[1, 2], None, &meta);
    pb::bytes(&mut way, 4, &meta);
    pb::bytes(&mut way, 20, &[1]);
    let block = pb::block(&[vec![(2, pb::dense(&[(1, 1), (2, 1)], 8))], vec![(3, way)]]);
    write_raw_block_pbf(
        &input,
        false,
        &["pbfhogg.SharedNodePins-v1"],
        &[(false, block)],
    );
    let run = |args: &[&str]| {
        CliInvoker::new(&invocation_scratch)
            .args(args)
            .arg("-o")
            .arg(&output)
            .arg(&input)
    };
    run(&["cat", "--repair"])
        .assert_refused("cannot be described by one index")
        .assert_stderr_contains("pbfhogg cat --repair --clean uid ");
    run(&["sort", "--distrust-metadata"]).assert_refused("appears twice with data");
    assert!(!output.exists());
    run(&["cat", "--repair", "--clean", "uid"]).assert_success();
    CliInvoker::new(&invocation_scratch)
        .args(["check", "--index", "--ids"])
        .arg(&output)
        .assert_success();
}

/// What a blob header holds already leaves less room for what `cat` adds. The
/// list of tag keys goes first, with a warning, and without room for the
/// indexdata the run is refused. `cat --reindex` does the same.
#[test]
fn a_full_blob_header_loses_its_tag_keys_and_then_refuses() {
    use crate::common::adversarial::{append_to_blob_header, locate_blobs};
    let invocation_scratch = pbfhogg_test_scratch::scratch();
    let dir = crate::common::test_scratch();
    let input = dir.path().join("in.osm.pbf");
    let output = dir.path().join("out.osm.pbf");
    let mut bb = pbfhogg::write::BlockBuilder::new();
    bb.add_node(1, 0, 0, [("name", "a")], None);
    let nodes = bb.take().expect("take").expect("block").to_vec();
    write_raw_block_pbf(&input, false, &[], &[(false, nodes)]);
    let bytes = std::fs::read(&input).expect("read");
    let write_padded = |pad: usize| {
        let mut field = Vec::new();
        pb::bytes(&mut field, 15, &vec![7; pad]);
        std::fs::write(&input, append_to_blob_header(&bytes, 1, &field)).expect("write");
    };
    for reindex in [&[][..], &["--reindex"]] {
        let cat = || {
            CliInvoker::new(&invocation_scratch)
                .arg("cat")
                .args(reindex)
                .args(["-O", "-o"])
                .arg(&output)
                .arg(&input)
        };
        let header_len = || {
            let bytes = std::fs::read(&output).expect("read");
            let frame = locate_blobs(&bytes)[1];
            frame.header_end - frame.header_start
        };
        let warning = "1 output blobs lost their tag skip-index";
        write_padded(60_000);
        cat().assert_success().assert_stderr_lacks(warning);
        assert_eq!(data_blob_header_field(&output, 4), vec![true]);
        // Fill the header up to the last byte below 64 KiB, tag keys included.
        // It has no room for them once the pad has one byte more.
        let full = 60_000 + 65_535 - header_len();
        write_padded(full);
        cat().assert_success().assert_stderr_lacks(warning);
        assert_eq!(header_len(), 65_535);
        write_padded(full + 1);
        cat().assert_success().assert_stderr_contains(warning);
        assert_eq!(data_blob_header_field(&output, 4), vec![false]);
        assert_eq!(data_blob_header_field(&output, 2), vec![true]);
        assert_eq!(data_blob_header_field(&output, 15), vec![true]);
        // The same for the indexdata alone.
        let full = full + 1 + 65_535 - header_len();
        write_padded(full);
        cat().assert_success().assert_stderr_contains(warning);
        assert_eq!(header_len(), 65_535);
        let kept = std::fs::read(&output).expect("read");
        write_padded(full + 1);
        cat().assert_refused("must be smaller than 65536");
        assert_eq!(std::fs::read(&output).expect("read"), kept);
    }
}

/// `cat` does not check what a copied header declares: a way blob without its
/// way members gets indexdata and keeps lacking them, whether it is the first
/// blob without indexdata or not, and the declaration is the input's. The full
/// digest is what refuses such a file.
#[test]
fn cat_carries_a_declaration_it_does_not_check() {
    let invocation_scratch = pbfhogg_test_scratch::scratch();
    let dir = crate::common::test_scratch();
    let input = dir.path().join("in.osm.pbf");
    let output = dir.path().join("out.osm.pbf");
    let block = |way: bool| {
        let mut bb = pbfhogg::write::BlockBuilder::new();
        if way {
            bb.add_way(10, [("highway", "path")], &[1, 1], None);
        } else {
            bb.add_node(1, 0, 0, [], None);
        }
        bb.take().expect("take").expect("block").to_vec()
    };
    for (nodes_indexed, ways_indexed) in [(true, false), (false, true), (false, false)] {
        write_raw_block_pbf(
            &input,
            false,
            &["pbfhogg.WayMembers-v1"],
            &[(nodes_indexed, block(false)), (ways_indexed, block(true))],
        );
        CliInvoker::new(&invocation_scratch)
            .args(["cat", "-O", "-o"])
            .arg(&output)
            .arg(&input)
            .assert_success();
        assert!(crate::common::read_header(&output).has_way_members_v1());
        assert_eq!(data_blob_header_field(&output, 5), vec![false, false]);
        assert_eq!(data_blob_header_field(&output, 2), vec![true, true]);
        CliInvoker::new(&invocation_scratch)
            .args(["digest", "--form", "full"])
            .arg(&output)
            .assert_refused("WayMembers-v1");
    }
}

/// `cat` keeps a blob header field it does not know when it adds indexdata, as
/// `--reindex` does.
#[test]
fn cat_keeps_an_unknown_blob_header_field_when_it_adds_indexdata() {
    let invocation_scratch = pbfhogg_test_scratch::scratch();
    let dir = crate::common::test_scratch();
    let input = dir.path().join("in.osm.pbf");
    let output = dir.path().join("out.osm.pbf");
    let mut bb = pbfhogg::write::BlockBuilder::new();
    bb.add_node(1, 0, 0, [("name", "a")], None);
    let nodes = bb.take().expect("take").expect("block").to_vec();
    write_raw_block_pbf(&input, false, &[], &[(false, nodes)]);
    let bytes = std::fs::read(&input).expect("read");
    std::fs::write(&input, with_unknown_header_field(&bytes, 1)).expect("write");
    CliInvoker::new(&invocation_scratch)
        .args(["cat", "-o"])
        .arg(&output)
        .arg(&input)
        .assert_success();
    for field in [2, 4, 15] {
        assert_eq!(
            data_blob_header_field(&output, field),
            vec![true],
            "{field}"
        );
    }
}

// ---------------------------------------------------------------------------
// --reindex: the lossless repair for false indexdata
// ---------------------------------------------------------------------------

/// The Blob payload of every frame after the leading header, in order.
fn data_payloads(path: &Path) -> Vec<Vec<u8>> {
    let bytes = std::fs::read(path).expect("read pbf");
    crate::common::adversarial::locate_blobs(&bytes)
        .into_iter()
        .skip(1)
        .map(|f| bytes[f.blob_start..f.blob_end].to_vec())
        .collect()
}

/// Append a length-delimited field 15 holding `keep` to the `BlobHeader` of
/// frame `frame`: a field pbfhogg does not model, standing in for every
/// header field `--reindex` must carry through (field 5 included).
fn with_unknown_header_field(bytes: &[u8], frame: usize) -> Vec<u8> {
    let target = crate::common::adversarial::locate_blobs(bytes)[frame];
    let mut header = bytes[target.header_start..target.header_end].to_vec();
    header.extend_from_slice(&[0x7a, 4]);
    header.extend_from_slice(b"keep");
    let mut out = bytes[..target.frame_start].to_vec();
    out.extend_from_slice(&u32::try_from(header.len()).expect("len").to_be_bytes());
    out.extend_from_slice(&header);
    out.extend_from_slice(&bytes[target.blob_start..]);
    out
}

fn run_reindex(input: &Path, output: &Path) -> crate::invoker::CliOutput {
    let invocation_scratch = pbfhogg_test_scratch::scratch();
    CliInvoker::new(&invocation_scratch)
        .args(["cat", "--reindex"])
        .arg(input)
        .arg("-o")
        .arg(output)
        .run()
}

/// A file whose kind claims are all false (`degrade --corrupt-indexdata-kind`
/// rotates them) fails `check`; `cat --reindex` rewrites its indexdata from
/// the payloads, copying every payload byte for byte and every other header
/// field through, and the result passes `check` and `check --index`.
#[test]
fn reindex_repairs_false_kind_claims_losslessly() {
    let invocation_scratch = pbfhogg_test_scratch::scratch();
    use pbfhogg::write::BlockBuilder;

    let dir = crate::common::test_scratch();
    let honest = dir.path().join("honest.osm.pbf");
    let mut bb = BlockBuilder::new();
    bb.add_node(1, 10, 10, [("name", "a")], None);
    bb.add_node(2, 20, 20, [], None);
    let nodes = bb.take().expect("take").expect("block").to_vec();
    bb.add_way(10, [("highway", "path")], &[1, 2], None);
    let ways = bb.take().expect("take").expect("block").to_vec();
    write_raw_block_pbf(&honest, true, &[], &[(true, nodes), (true, ways)]);

    let rotated = dir.path().join("rotated.osm.pbf");
    CliInvoker::new(&invocation_scratch)
        .arg("degrade")
        .arg(&honest)
        .arg("-o")
        .arg(&rotated)
        .arg("--corrupt-indexdata-kind")
        .assert_success();
    // Frame 2 (the way blob) also carries a header field nobody models.
    let lying = dir.path().join("lying.osm.pbf");
    let bytes = std::fs::read(&rotated).expect("read rotated");
    std::fs::write(&lying, with_unknown_header_field(&bytes, 2)).expect("write lying");
    let bare = CliInvoker::new(&invocation_scratch)
        .arg("check")
        .arg(&lying)
        .run();
    assert_eq!(bare.status.code(), Some(1), "{}", bare.stderr_str());

    let output = dir.path().join("reindexed.osm.pbf");
    let out = run_reindex(&lying, &output);
    assert!(out.status.success(), "{}", out.stderr_str());
    out.assert_stderr_contains("Reindexed 2 blobs; indexdata changed in 2, tagdata changed in 0");
    CliInvoker::new(&invocation_scratch)
        .args(["check", "--index"])
        .arg(&output)
        .assert_success();
    CliInvoker::new(&invocation_scratch)
        .arg("check")
        .arg(&output)
        .assert_success();
    assert_eq!(data_payloads(&output), data_payloads(&lying));
    assert_eq!(ordered_elements(&output), ordered_elements(&honest));
    let out_bytes = std::fs::read(&output).expect("read output");
    let frame = crate::common::adversarial::locate_blobs(&out_bytes)[2];
    assert!(
        out_bytes[frame.header_start..frame.header_end]
            .windows(6)
            .any(|w| w == [0x7a, 4, b'k', b'e', b'e', b'p']),
        "the unknown header field must survive"
    );

    // Counterpart: an honest file is reindexed with nothing changed.
    let again = dir.path().join("again.osm.pbf");
    let out = run_reindex(&honest, &again);
    assert!(out.status.success(), "{}", out.stderr_str());
    out.assert_stderr_contains("Reindexed 2 blobs; indexdata changed in 0, tagdata changed in 0");
    assert_eq!(data_payloads(&again), data_payloads(&honest));
}

/// A frame of unknown type between two data frames is left out by every
/// mode but `--reindex`, which copies it byte for byte in place; the data
/// payloads come through either way. Its body is no `Blob` message, so a
/// mode that tried to decode it would fail.
#[test]
fn only_reindex_keeps_a_frame_of_unknown_type() {
    use pbfhogg::write::BlockBuilder;

    let dir = crate::common::test_scratch();
    let plain = dir.path().join("plain.osm.pbf");
    let mut bb = BlockBuilder::new();
    bb.add_node(1, 10, 10, [("name", "a")], None);
    bb.add_node(2, 20, 20, [], None);
    let nodes = bb.take().expect("take").expect("block").to_vec();
    bb.add_way(10, [("highway", "path")], &[1, 2], None);
    let ways = bb.take().expect("take").expect("block").to_vec();
    write_raw_block_pbf(&plain, true, &[], &[(true, nodes), (true, ways)]);

    let bytes = std::fs::read(&plain).expect("read plain");
    let frames = crate::common::adversarial::locate_blobs(&bytes);
    let extension = crate::common::adversarial::raw_frame("x-vendor", b"not a Blob message");
    let mut with_extension = bytes[..frames[2].frame_start].to_vec();
    with_extension.extend_from_slice(&extension);
    with_extension.extend_from_slice(&bytes[frames[2].frame_start..]);
    let input = dir.path().join("extended.osm.pbf");
    std::fs::write(&input, &with_extension).expect("write extended");

    // Every frame of a strictly framed output, as (type, whole frame bytes).
    let frames_of = |path: &Path| -> Vec<(Vec<u8>, Vec<u8>)> {
        let out = std::fs::read(path).expect("read output");
        crate::common::adversarial::locate_blobs_strict(&out)
            .expect("strict framing")
            .frames
            .into_iter()
            .map(|(at, kind)| (kind, out[at.frame_start..at.blob_end].to_vec()))
            .collect()
    };
    let types =
        |path: &Path| -> Vec<Vec<u8>> { frames_of(path).into_iter().map(|f| f.0).collect() };

    // Each dropping mode gives the data it gives on the file without the
    // extension frame: `--clean` re-encodes, so it is compared mode to mode.
    let modes: [&[&str]; 5] = [
        &[],
        &["--repair"],
        &["--type", "node,way"],
        &["--clean", "version"],
        &["--dedupe"],
    ];
    for flags in modes {
        let output = dir.path().join("dropped.osm.pbf");
        let reference = dir.path().join("reference.osm.pbf");
        for (from, to) in [(&input, &output), (&plain, &reference)] {
            let out = run_cat_args(from, to, flags);
            assert!(out.status.success(), "{flags:?}: {}", out.stderr_str());
        }
        assert_eq!(types(&output), types(&reference), "{flags:?}");
        assert_eq!(
            data_payloads(&output),
            data_payloads(&reference),
            "{flags:?}"
        );
        assert!(
            !types(&output).iter().any(|t| t == b"x-vendor"),
            "{flags:?}"
        );
        std::fs::remove_file(&output).expect("remove output");
        std::fs::remove_file(&reference).expect("remove reference");
    }

    let output = dir.path().join("reindexed.osm.pbf");
    let out = run_reindex(&input, &output);
    assert!(out.status.success(), "{}", out.stderr_str());
    let frames = frames_of(&output);
    let kinds: Vec<&[u8]> = frames.iter().map(|f| f.0.as_slice()).collect();
    assert_eq!(
        kinds,
        [&b"OSMHeader"[..], b"OSMData", b"x-vendor", b"OSMData"]
    );
    assert_eq!(
        frames[2].1, extension,
        "the extension frame must be copied in place, byte for byte"
    );
    let payloads = data_payloads(&output);
    let plain_payloads = data_payloads(&plain);
    assert_eq!(
        [&payloads[0], &payloads[2]],
        [&plain_payloads[0], &plain_payloads[1]],
        "the data payloads must come through in order, unchanged"
    );
}

/// False tagdata alone is counted: `degrade --corrupt-tagdata` replaces
/// every blob's key set and leaves indexdata true, so the reindex summary
/// reports every blob's tagdata changed and no indexdata, and the result
/// passes `check --index`.
#[test]
fn reindex_counts_false_tagdata() {
    let invocation_scratch = pbfhogg_test_scratch::scratch();
    use pbfhogg::write::BlockBuilder;

    let dir = crate::common::test_scratch();
    let honest = dir.path().join("honest.osm.pbf");
    let mut bb = BlockBuilder::new();
    bb.add_node(1, 10, 10, [("name", "a")], None);
    bb.add_node(2, 20, 20, [], None);
    let nodes = bb.take().expect("take").expect("block").to_vec();
    bb.add_way(10, [("highway", "path")], &[1, 2], None);
    let ways = bb.take().expect("take").expect("block").to_vec();
    write_raw_block_pbf(&honest, true, &[], &[(true, nodes), (true, ways)]);

    let corrupt = dir.path().join("tags.osm.pbf");
    CliInvoker::new(&invocation_scratch)
        .arg("degrade")
        .arg(&honest)
        .arg("-o")
        .arg(&corrupt)
        .arg("--corrupt-tagdata")
        .assert_success();
    let bad = CliInvoker::new(&invocation_scratch)
        .args(["check", "--index"])
        .arg(&corrupt)
        .run();
    assert_eq!(bad.status.code(), Some(1), "{}", bad.stderr_str());

    let output = dir.path().join("reindexed.osm.pbf");
    let out = run_reindex(&corrupt, &output);
    assert!(out.status.success(), "{}", out.stderr_str());
    out.assert_stderr_contains("Reindexed 2 blobs; indexdata changed in 0, tagdata changed in 2");
    CliInvoker::new(&invocation_scratch)
        .args(["check", "--index"])
        .arg(&output)
        .assert_success();
    assert_eq!(data_payloads(&output), data_payloads(&corrupt));
}

/// `--reindex` refuses a block no single index describes rather than give
/// it no indexdata (a partially indexed output every command refuses) or
/// re-encode it (not lossless), takes exactly one input, and combines with
/// none of the re-encoding or filtering modes.
#[test]
fn reindex_refuses_an_unindexable_block_and_the_lossy_modes() {
    let invocation_scratch = pbfhogg_test_scratch::scratch();
    let dir = crate::common::test_scratch();
    let input = dir.path().join("mixed.osm.pbf");
    write_raw_block_pbf(&input, false, &[], &unsorted_clean_blocks());
    let output = dir.path().join("out.osm.pbf");
    let out = run_reindex(&input, &output);
    assert_eq!(out.status.code(), Some(2), "{}", out.stderr_str());
    out.assert_stderr_contains("cannot be described by one index");
    out.assert_stderr_contains(&format!(
        "pbfhogg sort --distrust-metadata {} -o sorted.osm.pbf",
        input.display()
    ));
    assert!(!output.exists());
    CliInvoker::new(&invocation_scratch)
        .args(["sort", "--distrust-metadata", "-o"])
        .arg(dir.path().join("sorted.osm.pbf"))
        .arg(&input)
        .assert_success();

    let honest = dir.path().join("honest.osm.pbf");
    crate::common::write_test_pbf_sorted(&honest, &[], &[], &[]);
    let out = CliInvoker::new(&invocation_scratch)
        .args(["cat", "--reindex"])
        .arg(&honest)
        .arg(&honest)
        .arg("-o")
        .arg(&output)
        .run();
    // The block is the data's fault (2); the rest are the command line's (64).
    assert_eq!(out.status.code(), Some(EXIT_USAGE), "{}", out.stderr_str());
    out.assert_stderr_contains("exactly one input");
    for flags in [
        &["--dedupe"][..],
        &["--type", "node"],
        &["--clean", "uid"],
        &["--generator", "x"],
    ] {
        let out = CliInvoker::new(&invocation_scratch)
            .args(["cat", "--reindex"])
            .args(flags)
            .arg(&honest)
            .arg("-o")
            .arg(&output)
            .run();
        assert_eq!(
            out.status.code(),
            Some(EXIT_USAGE),
            "{flags:?}: {}",
            out.stderr_str()
        );
    }
}

// ---------------------------------------------------------------------------
// --repair: a repeated Info or DenseInfo merged as protobuf merges it
// ---------------------------------------------------------------------------

/// The three data blocks of the repair fixture: dense nodes 1 and 2, plain
/// node 3 and way 10, every element carrying the full metadata of
/// `pb::info(_, 8)`. `split` writes each element's `Info` (and the dense
/// group's `DenseInfo`) as two occurrences, version and timestamp in the
/// first and the rest in the second, which protobuf merges into exactly the
/// unsplit message; unsplit, the blocks are the well-formed reference.
fn repeated_info_blocks(split: bool) -> Vec<Vec<u8>> {
    let emit = |msg: &mut Vec<u8>, field: u64, first: &[u8], second: &[u8]| {
        if split {
            pb::bytes(msg, field, first);
            pb::bytes(msg, field, second);
        } else {
            pb::bytes(msg, field, &[first, second].concat());
        }
    };
    let info_halves = |version: i32| {
        let mut first = Vec::new();
        pb::uint(&mut first, 1, u64::from(version.cast_unsigned()));
        pb::uint(&mut first, 2, 1_600_000_000);
        let mut second = Vec::new();
        pb::uint(&mut second, 3, 77);
        pb::uint(&mut second, 4, 5);
        pb::uint(&mut second, 5, 8);
        pb::uint(&mut second, 6, 1);
        (first, second)
    };

    let ids = [1i64, 2];
    let mut dense = Vec::new();
    pb::deltas(&mut dense, 1, &ids);
    let mut first = Vec::new();
    pb::packed(&mut first, 1, [1, 1]);
    pb::deltas(&mut first, 2, &[1_600_000_000; 2]);
    let mut second = Vec::new();
    pb::deltas(&mut second, 3, &[77; 2]);
    pb::deltas(&mut second, 4, &[5; 2]);
    pb::deltas(&mut second, 5, &[8; 2]);
    pb::packed(&mut second, 6, [1, 1]);
    emit(&mut dense, 5, &first, &second);
    pb::deltas(&mut dense, 8, &[10, 20]);
    pb::deltas(&mut dense, 9, &[20, 40]);
    pb::packed(&mut dense, 10, [1, 2, 0, 0]);

    let mut node = pb::node(3, None);
    let (first, second) = info_halves(2);
    emit(&mut node, 4, &first, &second);

    let mut way = Vec::new();
    pb::uint(&mut way, 1, 10);
    pb::packed(&mut way, 2, [3]);
    pb::packed(&mut way, 3, [4]);
    let (first, second) = info_halves(3);
    emit(&mut way, 4, &first, &second);
    pb::deltas(&mut way, 8, &[1, 2]);

    vec![
        pb::block(&[vec![(2, dense)]]),
        pb::block(&[vec![(1, node)]]),
        pb::block(&[vec![(3, way)]]),
    ]
}

/// The bytes of length-delimited `field` in frame `frame`'s `BlobHeader`.
fn header_field_bytes(pbf: &[u8], frame: usize, wanted: u64) -> Vec<u8> {
    use crate::common::adversarial::{locate_blobs, read_varint};

    let target = locate_blobs(pbf)[frame];
    let header = &pbf[target.header_start..target.header_end];
    let mut pos = 0;
    while pos < header.len() {
        let (tag, n) = read_varint(&header[pos..]).expect("tag");
        pos += n;
        let (v, n) = read_varint(&header[pos..]).expect("value");
        pos += n;
        if tag & 7 == 2 {
            let len = usize::try_from(v).expect("len");
            if tag >> 3 == wanted {
                return header[pos..pos + len].to_vec();
            }
            pos += len;
        }
    }
    panic!("frame {frame} has no field {wanted}");
}

fn run_cat_args(input: &Path, output: &Path, flags: &[&str]) -> crate::invoker::CliOutput {
    let invocation_scratch = pbfhogg_test_scratch::scratch();
    CliInvoker::new(&invocation_scratch)
        .arg("cat")
        .arg(input)
        .arg("-o")
        .arg(output)
        .args(flags)
        .run()
}

/// Every reader refuses a repeated data-bearing `Info` or `DenseInfo`, and
/// so does every cat mode that reads the blob, `--clean` included.
/// `--repair` merges each as protobuf merges it, and the output holds
/// exactly what the unsplit reference holds, indexed; one note counts the
/// merges. A well-formed input goes through `--repair` with its payloads
/// unchanged and no note.
#[test]
fn repair_merges_a_repeated_info_and_dense_info() {
    let invocation_scratch = pbfhogg_test_scratch::scratch();
    let dir = crate::common::test_scratch();
    let unindexed = |blocks: Vec<Vec<u8>>| -> Vec<(bool, Vec<u8>)> {
        blocks.into_iter().map(|b| (false, b)).collect()
    };
    let broken = dir.path().join("repeated-info.osm.pbf");
    write_raw_block_pbf(&broken, true, &[], &unindexed(repeated_info_blocks(true)));
    let reference = dir.path().join("reference.osm.pbf");
    write_raw_block_pbf(
        &reference,
        true,
        &[],
        &unindexed(repeated_info_blocks(false)),
    );
    let output = dir.path().join("out.osm.pbf");

    for flags in [&[][..], &["--clean", "uid"]] {
        let out = run_cat_args(&broken, &output, flags);
        assert_eq!(
            out.status.code(),
            Some(2),
            "{flags:?}: {}",
            out.stderr_str()
        );
        out.assert_stderr_contains("DenseNodes.denseinfo appears twice");
        assert!(!output.exists(), "{flags:?}");
    }

    let out = run_cat_args(&broken, &output, &["--repair"]);
    assert!(out.status.success(), "{}", out.stderr_str());
    out.assert_stderr_contains(
        "merged repeated metadata in 2 elements and 1 dense groups across 3 input blobs",
    );
    out.assert_stderr_contains("Repaired 3 input blobs");
    // Each repaired blob's fate is a rewrite, not a silent zero: the
    // summary once read "0 blobs passed through" here.
    out.assert_stderr_contains("3 blobs rewritten\n");
    assert!(
        !out.stderr_str().contains("passed through"),
        "{}",
        out.stderr_str()
    );
    assert_eq!(ordered_elements(&output), ordered_elements(&reference));
    assert_eq!(data_blob_indexdata(&output), vec![true, true, true]);
    CliInvoker::new(&invocation_scratch)
        .arg("check")
        .arg("--index")
        .arg(&output)
        .assert_success();

    // `--clean --repair` repairs on the clean pass: the same output as
    // cleaning the reference.
    let cleaned = dir.path().join("cleaned.osm.pbf");
    let out = run_cat_args(&broken, &cleaned, &["--clean", "uid", "--repair"]);
    assert!(out.status.success(), "{}", out.stderr_str());
    out.assert_stderr_contains(
        "merged repeated metadata in 2 elements and 1 dense groups across 3 input blobs",
    );
    let cleaned_reference = dir.path().join("cleaned-reference.osm.pbf");
    let out = run_cat_args(&reference, &cleaned_reference, &["--clean", "uid"]);
    assert!(out.status.success(), "{}", out.stderr_str());
    assert_eq!(
        ordered_elements(&cleaned),
        ordered_elements(&cleaned_reference)
    );

    // A well-formed input: nothing merged, payloads as plain cat writes them.
    let repaired_reference = dir.path().join("repaired-reference.osm.pbf");
    let out = run_cat_args(&reference, &repaired_reference, &["--repair"]);
    assert!(out.status.success(), "{}", out.stderr_str());
    assert!(
        !out.stderr_str().contains("merged repeated metadata"),
        "{}",
        out.stderr_str()
    );
    assert_eq!(
        data_payloads(&repaired_reference),
        data_payloads(&reference)
    );
}

/// An indexed blob is copied unread by plain cat, so a repeated `Info`
/// there passes through it; `--repair` reads every blob, merges it, and
/// keeps every other field of the blob's header (an unknown one here),
/// replacing only indexdata, tagdata and datasize.
#[test]
fn repair_reads_indexed_blobs_and_keeps_their_header_fields() {
    let invocation_scratch = pbfhogg_test_scratch::scratch();
    let dir = crate::common::test_scratch();
    let reference = dir.path().join("reference.osm.pbf");
    let indexed = |blocks: Vec<Vec<u8>>| -> Vec<(bool, Vec<u8>)> {
        blocks.into_iter().map(|b| (true, b)).collect()
    };
    write_raw_block_pbf(&reference, true, &[], &indexed(repeated_info_blocks(false)));
    let unindexed = dir.path().join("unindexed.osm.pbf");
    let blocks: Vec<(bool, Vec<u8>)> = repeated_info_blocks(true)
        .into_iter()
        .map(|b| (false, b))
        .collect();
    write_raw_block_pbf(&unindexed, true, &[], &blocks);

    // Give each broken blob the reference's (true) indexdata, and the way
    // blob an unknown header field 9.
    let reference_bytes = std::fs::read(&reference).expect("read reference");
    let mut bytes = std::fs::read(&unindexed).expect("read fixture");
    for frame in 1..=3 {
        let index = header_field_bytes(&reference_bytes, frame, 2);
        bytes = with_header_field(&bytes, frame, 2, &index);
    }
    bytes = with_header_field(&bytes, 3, 9, b"keep");
    let broken = dir.path().join("indexed-repeated-info.osm.pbf");
    std::fs::write(&broken, bytes).expect("write fixture");
    assert_eq!(data_blob_indexdata(&broken), vec![true, true, true]);

    let output = dir.path().join("out.osm.pbf");
    let out = run_cat_args(&broken, &output, &[]);
    assert!(out.status.success(), "{}", out.stderr_str());
    std::fs::remove_file(&output).expect("remove plain output");

    let out = run_cat_args(&broken, &output, &["--repair"]);
    assert!(out.status.success(), "{}", out.stderr_str());
    out.assert_stderr_contains("across 3 input blobs");
    assert_eq!(ordered_elements(&output), ordered_elements(&reference));
    assert_eq!(data_blob_header_field(&output, 9), vec![false, false, true]);
    CliInvoker::new(&invocation_scratch)
        .arg("check")
        .arg("--index")
        .arg(&output)
        .assert_success();
}

/// The merge is protobuf's, and its result is validated as every block is:
/// two `DenseInfo`s that both carry a version column merge into a column
/// longer than the group, which is refused, naming the merge and the input
/// frame. A truncated `Info` occurrence is refused rather than letting
/// concatenation swallow the next one. `--type` without `--clean` is refused
/// under `--repair`, as are `--dedupe` and `--reindex`.
#[test]
fn repair_refuses_what_the_merge_cannot_make_valid() {
    let dir = crate::common::test_scratch();
    let output = dir.path().join("out.osm.pbf");

    let mut dense = Vec::new();
    pb::deltas(&mut dense, 1, &[1, 2]);
    let mut versions = Vec::new();
    pb::packed(&mut versions, 1, [1, 1]);
    pb::bytes(&mut dense, 5, &versions);
    pb::bytes(&mut dense, 5, &versions);
    pb::deltas(&mut dense, 8, &[10, 20]);
    pb::deltas(&mut dense, 9, &[20, 40]);
    let overrun = dir.path().join("overrun.osm.pbf");
    write_raw_block_pbf(
        &overrun,
        true,
        &[],
        &[(false, pb::block(&[vec![(2, dense)]]))],
    );
    let out = run_cat_args(&overrun, &output, &["--repair"]);
    assert_eq!(out.status.code(), Some(2), "{}", out.stderr_str());
    out.assert_stderr_contains("after merging a repeated Info or DenseInfo");
    out.assert_stderr_contains("at byte offset");
    assert!(!output.exists());

    // Unknown field 15 claiming two bytes it does not have, then version 1.
    let mut node = pb::node(3, None);
    pb::bytes(&mut node, 4, &[0x7a, 0x02]);
    let mut version = Vec::new();
    pb::uint(&mut version, 1, 1);
    pb::bytes(&mut node, 4, &version);
    let truncated = dir.path().join("truncated.osm.pbf");
    write_raw_block_pbf(
        &truncated,
        true,
        &[],
        &[(false, pb::block(&[vec![(1, node)]]))],
    );
    let out = run_cat_args(&truncated, &output, &["--repair"]);
    assert_eq!(out.status.code(), Some(2), "{}", out.stderr_str());
    assert!(!output.exists());

    for flags in [
        &["--repair", "--type", "node"][..],
        &["--repair", "--type", "node,way,relation"],
        &["--repair", "--dedupe"],
        &["--repair", "--reindex"],
    ] {
        let out = run_cat_args(&overrun, &output, flags);
        assert_eq!(
            out.status.code(),
            Some(EXIT_USAGE),
            "{flags:?}: {}",
            out.stderr_str()
        );
    }
}

/// A sorted one-node input (node 1, raw lat and lon 0) whose block carries
/// `lat_offset`. 429_496_729_600 puts the node at 429.4967296 degrees,
/// 4_294_967_296 decimicrodegrees, which a wrapping `as i32` narrows to 0;
/// 0 is the in-range control at (0, 0). `plain` writes a plain Node message
/// instead of a dense group.
fn write_offset_node_pbf(path: &Path, plain: bool, lat_offset: u64) {
    use pbfhogg::Compression;
    use pbfhogg::write::{HeaderBuilder, PbfWriter};
    fn varint(mut v: u64, out: &mut Vec<u8>) {
        while v >= 0x80 {
            out.push(u8::try_from(v & 0x7f).unwrap() | 0x80);
            v >>= 7;
        }
        out.push(u8::try_from(v).unwrap());
    }
    let group: Vec<u8> = if plain {
        vec![10, 6, 8, 2, 64, 0, 72, 0]
    } else {
        vec![18, 9, 10, 1, 2, 66, 1, 0, 74, 1, 0]
    };
    let mut block = vec![10, 2, 10, 0, 18];
    varint(u64::try_from(group.len()).unwrap(), &mut block);
    block.extend_from_slice(&group);
    varint(19 << 3, &mut block);
    varint(lat_offset, &mut block);
    let mut writer = PbfWriter::new(std::fs::File::create(path).unwrap(), Compression::default());
    writer
        .write_header(&HeaderBuilder::new().sorted().build().unwrap())
        .unwrap();
    writer.write_primitive_block(&block).unwrap();
    writer.flush().unwrap();
}

/// Re-encoding and comparing commands refuse a node whose coordinate does
/// not fit an `i32` decimicrodegree instead of writing or comparing it at
/// the wrapped (0, 0): cat's clean re-encode and getid write nothing, and
/// diff against the control at (0, 0) and the content digest refuse rather
/// than call the two files identical. The control passes every command.
#[test]
fn reencoders_and_comparisons_refuse_an_unrepresentable_coordinate() {
    const REFUSAL: &str = "node coordinate does not fit in an i32 decimicrodegree";
    let invocation_scratch = pbfhogg_test_scratch::scratch();
    let dir = crate::common::test_scratch();
    for plain in [false, true] {
        let control = dir.path().join(format!("control-{plain}.osm.pbf"));
        write_offset_node_pbf(&control, plain, 0);
        let corrupt = dir.path().join(format!("corrupt-{plain}.osm.pbf"));
        write_offset_node_pbf(&corrupt, plain, 429_496_729_600);
        for (input, refused) in [(&control, false), (&corrupt, true)] {
            let case = format!("plain {plain} refused {refused}");
            let out = dir.path().join(format!("cat-{plain}-{refused}.osm.pbf"));
            let cat = CliInvoker::new(&invocation_scratch)
                .arg("cat")
                .arg(input)
                .arg("-o")
                .arg(&out)
                .arg("--clean")
                .arg("version");
            let got = dir.path().join(format!("getid-{plain}-{refused}.osm.pbf"));
            let getid = CliInvoker::new(&invocation_scratch)
                .arg("getid")
                .arg(input)
                .arg("n1")
                .arg("-o")
                .arg(&got);
            let digest = CliInvoker::new(&invocation_scratch)
                .arg("digest")
                .arg("--form")
                .arg("content")
                .arg(input);
            if refused {
                cat.assert_refused(REFUSAL);
                assert!(!out.exists(), "cat publishes nothing, {case}");
                getid.assert_refused(REFUSAL);
                assert!(!got.exists(), "getid publishes nothing, {case}");
                digest.assert_refused(REFUSAL);
            } else {
                let nodes = |p: &Path| -> Vec<(i64, i32, i32)> {
                    read_all_elements_with_coords(p)
                        .nodes
                        .iter()
                        .map(|(id, lat, lon, _)| (*id, *lat, *lon))
                        .collect()
                };
                cat.assert_success();
                assert_eq!(nodes(&out), vec![(1, 0, 0)], "{case}");
                getid.assert_success();
                assert_eq!(nodes(&got), vec![(1, 0, 0)], "{case}");
                digest.assert_success();
            }
        }
        CliInvoker::new(&invocation_scratch)
            .arg("diff")
            .arg("-c")
            .arg(&control)
            .arg(&corrupt)
            .assert_refused(REFUSAL);
    }
}
