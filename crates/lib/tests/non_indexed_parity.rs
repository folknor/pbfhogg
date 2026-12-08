//! Parity tests: non-indexed input with `--force` must produce output
//! element-equivalent to the indexed twin.
//!
//! Several pbfhogg commands check for `BlobHeader.indexdata` via
//! `require_indexdata` at entry and refuse to proceed on non-indexed
//! PBFs unless the caller sets `force: true`. When `--force` is set,
//! the command routes through a slower fallback that cannot rely on
//! per-blob ID ranges or element-kind hints from indexdata. Before
//! these tests there was no coverage for the fallback path on any of
//! these commands; a silent correctness regression on non-indexed
//! input would only surface downstream in a user pipeline.
//!
//! Structure: for each command, build the same logical input twice
//! (indexed via `write_test_pbf_sorted`, non-indexed via
//! `write_test_pbf_non_indexed`), run the command with `force: true`
//! against both, and `assert_elements_equivalent` the outputs. The two
//! inputs hold the same blocks and differ only in the BlobHeaders'
//! `indexdata` and `tagdata` (`oracle_model.rs` checks the writers keep
//! it so). `assert_elements_equivalent` ignores string-table ordering and
//! blob layout but compares every element field, metadata claims
//! (presence included) and tag order among them.

use crate::common::{
    TestMember, TestMeta, TestNode, TestRelation, TestWay, assert_elements_equivalent,
    assert_indexed, assert_non_indexed, generate_nodes, generate_ways,
    write_multi_block_non_indexed_pbf, write_multi_block_test_pbf, write_test_pbf_non_indexed,
    write_test_pbf_sorted,
};
use pbfhogg::MemberId;
use pbfhogg::write::WriteOptions;
use std::fs::File;
use std::io::Write;
use std::path::Path;

/// Default compression and backend with `force` set: these tests feed the
/// commands non-indexed input on purpose.
fn forced() -> WriteOptions {
    WriteOptions {
        force: true,
        ..WriteOptions::default()
    }
}

// ---------------------------------------------------------------------------
// Shared fixture: a small sorted PBF suitable for every command under test.
// ---------------------------------------------------------------------------

fn shared_nodes() -> Vec<TestNode<'static>> {
    let mut nodes = generate_nodes(10, 1);
    // Decorate half the nodes with a matchable tag so tags-filter has
    // something to select.
    for n in &mut nodes[..5] {
        n.tags = vec![("amenity", "cafe")];
    }
    nodes
}

fn shared_ways() -> Vec<TestWay<'static>> {
    let mut ways = generate_ways(4, 1_000, 3, 1);
    for (i, w) in ways.iter_mut().enumerate() {
        w.tags = if i % 2 == 0 {
            vec![("highway", "primary")]
        } else {
            vec![("building", "yes")]
        };
    }
    ways
}

fn shared_relations() -> Vec<TestRelation<'static>> {
    vec![TestRelation {
        id: 100,
        members: vec![TestMember {
            id: MemberId::Way(1_000),
            role: "outer",
        }],
        tags: vec![("type", "multipolygon")],
        meta: None,
    }]
}

fn write_both(indexed: &Path, non_indexed: &Path) {
    let nodes = shared_nodes();
    let ways = shared_ways();
    let relations = shared_relations();
    write_test_pbf_sorted(indexed, &nodes, &ways, &relations);
    write_test_pbf_non_indexed(non_indexed, &nodes, &ways, &relations);
    assert_indexed(indexed);
    assert_non_indexed(non_indexed);
}

// Only `extract --smart` needs this fixture, and that test is gated on
// `commands`.
#[cfg(feature = "commands")]
fn write_smart_both(indexed: &Path, non_indexed: &Path) {
    let nodes = vec![
        TestNode {
            id: 1,
            lat: 557_000_000,
            lon: 125_000_000,
            tags: vec![("name", "inside-a")],
            meta: None,
        },
        TestNode {
            id: 2,
            lat: 540_000_000,
            lon: 125_000_000,
            tags: vec![("name", "south")],
            meta: None,
        },
        TestNode {
            id: 3,
            lat: 556_500_000,
            lon: 125_500_000,
            tags: vec![("name", "inside-b")],
            meta: None,
        },
        TestNode {
            id: 4,
            lat: 557_000_000,
            lon: 140_000_000,
            tags: vec![("name", "east")],
            meta: None,
        },
    ];
    let ways = vec![
        TestWay {
            id: 10,
            refs: vec![1, 2],
            tags: vec![("highway", "primary")],
            meta: None,
        },
        TestWay {
            id: 11,
            refs: vec![2, 4],
            tags: vec![("natural", "coastline")],
            meta: None,
        },
        TestWay {
            id: 12,
            refs: vec![1, 3],
            tags: vec![("boundary", "administrative")],
            meta: None,
        },
    ];
    let relations = vec![
        TestRelation {
            id: 300,
            members: vec![
                TestMember {
                    id: MemberId::Way(10),
                    role: "outer",
                },
                TestMember {
                    id: MemberId::Way(11),
                    role: "inner",
                },
            ],
            tags: vec![("type", "multipolygon")],
            meta: None,
        },
        TestRelation {
            id: 301,
            members: vec![
                TestMember {
                    id: MemberId::Way(12),
                    role: "outer",
                },
                TestMember {
                    id: MemberId::Node(4),
                    role: "admin_centre",
                },
            ],
            tags: vec![("type", "boundary"), ("boundary", "administrative")],
            meta: None,
        },
    ];
    write_test_pbf_sorted(indexed, &nodes, &ways, &relations);
    write_test_pbf_non_indexed(non_indexed, &nodes, &ways, &relations);
    assert_indexed(indexed);
    assert_non_indexed(non_indexed);
}

// ---------------------------------------------------------------------------
// sort
// ---------------------------------------------------------------------------

#[test]
fn sort_non_indexed_parity() {
    let dir = crate::common::test_scratch();
    let in_idx = dir.path().join("in_idx.osm.pbf");
    let in_non = dir.path().join("in_non.osm.pbf");
    let out_idx = dir.path().join("out_idx.osm.pbf");
    let out_non = dir.path().join("out_non.osm.pbf");
    write_both(&in_idx, &in_non);

    let opts = forced();
    pbfhogg::commands::sort::sort(
        &in_idx,
        crate::common::out(&out_idx),
        &opts,
        &pbfhogg::HeaderOverrides::default(),
        &crate::common::test_host(),
    )
    .expect("sort indexed");
    pbfhogg::commands::sort::sort(
        &in_non,
        crate::common::out(&out_non),
        &opts,
        &pbfhogg::HeaderOverrides::default(),
        &crate::common::test_host(),
    )
    .expect("sort non-indexed");

    assert_elements_equivalent(&out_idx, &out_non);
}

// ---------------------------------------------------------------------------
// tags-filter (two-pass)
// ---------------------------------------------------------------------------

#[test]
fn tags_filter_non_indexed_parity() {
    let dir = crate::common::test_scratch();
    let in_idx = dir.path().join("in_idx.osm.pbf");
    let in_non = dir.path().join("in_non.osm.pbf");
    let out_idx = dir.path().join("out_idx.osm.pbf");
    let out_non = dir.path().join("out_non.osm.pbf");
    write_both(&in_idx, &in_non);

    let expression_strs = vec!["w/highway=primary".to_string()];
    let opts = pbfhogg::tags_filter::TagsFilterOptions {
        distrust_metadata: false,
        expression_strs: &expression_strs,
        add_referenced: Some(pbfhogg::tags_filter::AddReferenced {
            remove_tags: false,
            parallelism: pbfhogg::Parallelism::Auto,
        }),
        invert: false,
        write: forced(),
    };
    pbfhogg::tags_filter::tags_filter(
        &in_idx,
        crate::common::out(&out_idx),
        &opts,
        &pbfhogg::HeaderOverrides::default(),
        &crate::common::test_host(),
    )
    .expect("tags_filter indexed");
    pbfhogg::tags_filter::tags_filter(
        &in_non,
        crate::common::out(&out_non),
        &opts,
        &pbfhogg::HeaderOverrides::default(),
        &crate::common::test_host(),
    )
    .expect("tags_filter non-indexed");

    assert_elements_equivalent(&out_idx, &out_non);
}

// ---------------------------------------------------------------------------
// extract --strategy simple
// ---------------------------------------------------------------------------
//
// Pins the non-indexed parity contract for `extract --strategy simple`
// under `force: true`. The earlier regression double-emitted elements
// (3x on nodes, 2x on ways, 1x on relations) because simple's three
// sorted-path write phases fed the same non-indexed blob through each
// phase and the kind-agnostic writer re-emitted matching elements as
// the id sets grew. Fixed 2026-04-23 by kind-scoping the pass-2 writer
// (see `extract_block_pass2`'s `phase_kind` parameter).

#[cfg(feature = "commands")] // uses pbfhogg::extract, gated behind `commands`
#[test]
fn extract_simple_non_indexed_parity() {
    let dir = crate::common::test_scratch();
    let in_idx = dir.path().join("in_idx.osm.pbf");
    let in_non = dir.path().join("in_non.osm.pbf");
    let out_idx = dir.path().join("out_idx.osm.pbf");
    let out_non = dir.path().join("out_non.osm.pbf");
    write_both(&in_idx, &in_non);

    // A bbox that clips about half the nodes - generate_nodes walks
    // coords 1000..=10_000 decimicrodegrees on both axes, so a bbox
    // clipping at 5000 catches ids 1..=5.
    let bbox = pbfhogg::commands::extract::parse_bbox("0.0,0.0,0.0006,0.0006").expect("parse bbox");
    let region = pbfhogg::commands::extract::Region::Bbox(bbox);

    let extract = |input: &Path, output: &Path| {
        pbfhogg::commands::extract::extract(
            input,
            crate::common::out(output),
            &region,
            pbfhogg::commands::extract::ExtractStrategy::Simple,
            true,
            &pbfhogg::cat::CleanAttrs::default(),
            &forced(),
            &pbfhogg::HeaderOverrides::default(),
            &crate::common::test_host(),
        )
        .expect("extract");
    };
    extract(&in_idx, &out_idx);
    extract(&in_non, &out_non);

    assert_elements_equivalent(&out_idx, &out_non);
}

/// Simple extract selects by ID: one in-region occurrence of a node ID
/// writes every occurrence of it. On indexed sorted input each kind runs
/// fused, one decode per blob, and a repeated ID inside one blob takes the
/// blob-local ID set; a repeat across blobs overlaps two ranges, and the two
/// blobs are read as one component selecting by their union. Both must match
/// the non-indexed run, whose node kind classifies first (its node classify
/// observes what the later kinds plan by), and both write the out-of-region
/// twin.
#[cfg(feature = "commands")]
#[test]
fn extract_simple_repeated_ids_match_the_non_indexed_run() {
    let inside = |id: i64| TestNode {
        id,
        lat: 1_000,
        lon: 1_000,
        tags: vec![],
        meta: None,
    };
    let outside = |id: i64| TestNode {
        id,
        lat: 90_000,
        lon: 90_000,
        tags: vec![],
        meta: None,
    };
    // Node 2 repeats inside the first blob; node 4's two occurrences sit
    // on either side of the boundary at block size 3.
    let nodes = vec![
        outside(1),
        outside(2),
        inside(2),
        outside(4),
        inside(4),
        inside(5),
    ];
    let ways = generate_ways(1, 1_000, 2, 1);
    let bbox = pbfhogg::commands::extract::parse_bbox("0.0,0.0,0.0006,0.0006").expect("parse bbox");
    let region = pbfhogg::commands::extract::Region::Bbox(bbox);
    for block_size in [3, 100] {
        let dir = crate::common::test_scratch();
        let in_idx = dir.path().join("in_idx.osm.pbf");
        let in_non = dir.path().join("in_non.osm.pbf");
        let out_idx = dir.path().join("out_idx.osm.pbf");
        let out_non = dir.path().join("out_non.osm.pbf");
        write_multi_block_test_pbf(&in_idx, &nodes, &ways, &[], block_size);
        write_multi_block_non_indexed_pbf(&in_non, &nodes, &ways, &[], block_size);
        let extract = |input: &Path, output: &Path| {
            pbfhogg::commands::extract::extract(
                input,
                crate::common::out(output),
                &region,
                pbfhogg::commands::extract::ExtractStrategy::Simple,
                true,
                &pbfhogg::cat::CleanAttrs::default(),
                &forced(),
                &pbfhogg::HeaderOverrides::default(),
                &crate::common::test_host(),
            )
            .expect("extract")
        };
        let stats = extract(&in_idx, &out_idx);
        extract(&in_non, &out_non);
        assert_elements_equivalent(&out_idx, &out_non);
        // Both occurrences of 2 and of 4, and 5.
        assert_eq!(stats.nodes_in_bbox, 5, "block size {block_size}");
    }
}

/// Multi-extract's counterpart. At block sizes 3 and 100 every repeat sits
/// inside one blob and takes the fused pass's blob-local union; at block
/// size 2 the repeats straddle blobs, the ranges overlap, and the kind
/// classifies then writes. Each region writes every occurrence of an ID any
/// occurrence matched in that region, from the blobs that region's single
/// extract reads. At block sizes 3 and 100 every blob spans both regions,
/// so that is every blob, as in the non-indexed run. At block size 2 the
/// first blob (`1, 2` at region b's coordinate) has a bbox missing region
/// a and the last (`4, 5` at a's) one missing b, so each region skips one
/// blob, as its single extract does, and the indexed run writes fewer
/// occurrences than the non-indexed one, which has no bbox to skip on.
#[cfg(feature = "commands")]
#[test]
fn extract_multi_simple_repeated_ids_match_the_non_indexed_run() {
    let node = |id: i64, at: i32| TestNode {
        id,
        lat: at,
        lon: at,
        tags: vec![],
        meta: None,
    };
    // Region a holds coordinate 1_000, region b 90_000: each repeated ID
    // has one occurrence in each region.
    let nodes = vec![
        node(1, 90_000),
        node(2, 90_000),
        node(2, 1_000),
        node(4, 90_000),
        node(4, 1_000),
        node(5, 1_000),
    ];
    let ways = generate_ways(1, 1_000, 2, 1);
    let regions = || {
        ["0.0,0.0,0.0006,0.0006", "0.008,0.008,0.01,0.01"]
            .into_iter()
            .map(|b| {
                pbfhogg::commands::extract::Region::Bbox(
                    pbfhogg::commands::extract::parse_bbox(b).expect("parse bbox"),
                )
            })
            .collect::<Vec<_>>()
    };
    for block_size in [2, 3, 100] {
        let dir = crate::common::test_scratch();
        let in_idx = dir.path().join("in_idx.osm.pbf");
        let in_non = dir.path().join("in_non.osm.pbf");
        write_multi_block_test_pbf(&in_idx, &nodes, &ways, &[], block_size);
        write_multi_block_non_indexed_pbf(&in_non, &nodes, &ways, &[], block_size);
        let outputs = |suffix: &str| {
            [
                dir.path().join(format!("a_{suffix}.osm.pbf")),
                dir.path().join(format!("b_{suffix}.osm.pbf")),
            ]
        };
        let mut all_stats = Vec::new();
        for (input, suffix) in [(&in_idx, "idx"), (&in_non, "non")] {
            let stats = pbfhogg::commands::extract::extract_multi(
                input,
                &regions(),
                pbfhogg::OutputSet::files(
                    outputs(suffix),
                    pbfhogg::Overwrite::Refuse,
                    &pbfhogg::host::Diagnostics::discard(),
                )
                .expect("stage outputs"),
                pbfhogg::commands::extract::ExtractStrategy::Simple,
                true,
                &pbfhogg::cat::CleanAttrs::default(),
                &forced(),
                &pbfhogg::HeaderOverrides::default(),
                &crate::common::test_host(),
            )
            .expect("extract_multi");
            all_stats.push(stats);
        }
        // Each indexed region equals its single extract.
        for (i, idx) in outputs("idx").iter().enumerate() {
            let single = dir.path().join(format!("single_{i}.osm.pbf"));
            pbfhogg::commands::extract::extract(
                &in_idx,
                crate::common::out(&single),
                &regions()[i],
                pbfhogg::commands::extract::ExtractStrategy::Simple,
                true,
                &pbfhogg::cat::CleanAttrs::default(),
                &forced(),
                &pbfhogg::HeaderOverrides::default(),
                &crate::common::test_host(),
            )
            .expect("extract");
            assert_elements_equivalent(idx, &single);
        }
        if block_size == 2 {
            // a: 2 (blob 2), 4, 4, 5. b: 1, 2, 2 (blob 2), 4.
            for stats in &all_stats[0] {
                assert_eq!(stats.nodes_in_bbox, 4, "indexed");
            }
            for stats in &all_stats[1] {
                assert_eq!(stats.nodes_in_bbox, 5, "non-indexed");
            }
        } else {
            for (idx, non) in outputs("idx").iter().zip(outputs("non").iter()) {
                assert_elements_equivalent(idx, non);
            }
            // a: 2, 2, 4, 4, 5. b: 1, 2, 2, 4, 4.
            for stats in all_stats.iter().flatten() {
                assert_eq!(stats.nodes_in_bbox, 5, "block size {block_size}");
            }
        }
    }
}

/// Markers an extract emitted, for asserting which route a kind took.
#[cfg(feature = "commands")]
#[derive(Default)]
struct Markers(std::sync::Mutex<Vec<String>>);

#[cfg(feature = "commands")]
impl pbfhogg::debug::InstrumentSink for Markers {
    fn marker(&self, name: &str) {
        self.0.lock().expect("sink").push(name.to_owned());
    }
    fn counter(&self, _name: &str, _value: i64) {}
}

/// A sorted unindexed file whose way 7 lies in twenty consecutive blobs, far
/// more than the fused planner reads together, so the way kind classifies,
/// then writes, over the blobs node classify saw holding ways. Only the last
/// version references the node inside the box; the ID-wide rule writes all
/// twenty. A distant way blob whose way references only an outside node is
/// classified and, holding no selected way, not written. Single region and
/// `--config` alike; the classify-then-write markers show the fallback ran.
#[cfg(feature = "commands")]
#[test]
fn extract_simple_falls_back_on_observed_extents_the_planner_declines() {
    use crate::common::groups::{Field, block};
    use crate::common::{read_all_elements_id_only, way_ids_id_only};
    const OUT: i64 = 50_000_000;
    let mut blocks = vec![block(&[&[Field::NodesAt(&[(1, 0, 0), (2, OUT, OUT)])]])];
    for version in 0..20 {
        let refs: &[i64] = if version == 19 { &[1] } else { &[2] };
        blocks.push(block(&[&[Field::WaysWithRefs(&[(7, refs)])]]));
    }
    blocks.push(block(&[&[Field::WaysWithRefs(&[(100, &[2])])]]));
    let dir = crate::common::test_scratch();
    let input = dir.path().join("declined.osm.pbf");
    crate::common::frame_fixture_blocks(
        &input,
        &blocks,
        crate::common::FixtureFraming::NON_INDEXED,
    );
    let region = || {
        pbfhogg::commands::extract::Region::Bbox(
            pbfhogg::commands::extract::parse_bbox("-1,-1,1,1").expect("parse bbox"),
        )
    };
    let host_with = |markers: &std::sync::Arc<Markers>| {
        let mut host = crate::common::test_host();
        host.invocation =
            pbfhogg::host::Invocation::with_sink(std::sync::Arc::clone(markers)
                as std::sync::Arc<dyn pbfhogg::debug::InstrumentSink>);
        host
    };
    let written = |path: &Path| way_ids_id_only(&read_all_elements_id_only(path));

    let single = dir.path().join("single.osm.pbf");
    let markers = std::sync::Arc::new(Markers::default());
    pbfhogg::commands::extract::extract(
        &input,
        crate::common::out(&single),
        &region(),
        pbfhogg::commands::extract::ExtractStrategy::Simple,
        true,
        &pbfhogg::cat::CleanAttrs::default(),
        &WriteOptions::default(),
        &pbfhogg::HeaderOverrides::default(),
        &host_with(&markers),
    )
    .expect("extract");
    assert!(
        markers
            .0
            .lock()
            .expect("sink")
            .iter()
            .any(|m| m == "SIMPLE_WAY_CLASSIFY_START"),
        "the way kind classified, then wrote"
    );
    assert_eq!(written(&single), vec![7; 20]);

    let multi = [
        dir.path().join("multi_a.osm.pbf"),
        dir.path().join("multi_b.osm.pbf"),
    ];
    let markers = std::sync::Arc::new(Markers::default());
    pbfhogg::commands::extract::extract_multi(
        &input,
        &[region(), region()],
        pbfhogg::OutputSet::files(
            &multi,
            pbfhogg::Overwrite::Refuse,
            &pbfhogg::host::Diagnostics::discard(),
        )
        .expect("stage outputs"),
        pbfhogg::commands::extract::ExtractStrategy::Simple,
        true,
        &pbfhogg::cat::CleanAttrs::default(),
        &WriteOptions::default(),
        &pbfhogg::HeaderOverrides::default(),
        &host_with(&markers),
    )
    .expect("extract_multi");
    assert!(
        markers
            .0
            .lock()
            .expect("sink")
            .iter()
            .any(|m| m == "MULTI_WAY_CLASSIFY_START"),
        "the way kind classified, then wrote"
    );
    for path in &multi {
        assert_eq!(written(path), vec![7; 20]);
    }
}

/// On sorted unindexed input no write phase reads a blob that holds no
/// element, so the node classify gives its empty dense messages the write
/// pass's checks: a tag run naming a key past the string table is refused,
/// single region and `--config` alike, and nothing is published.
#[cfg(feature = "commands")]
#[test]
fn extract_simple_refuses_a_bad_empty_dense_message_no_write_reads() {
    use crate::common::groups::{Field, block};
    let dir = crate::common::test_scratch();
    let input = dir.path().join("bad-empty.osm.pbf");
    // String table [""], one group whose dense message holds no ID and only
    // a `keys_vals` run (field 10): key 5, then the delimiter.
    let empty_dense_bad_tags = vec![0x0a, 2, 0x0a, 0, 0x12, 6, 0x12, 4, 0x52, 2, 5, 0];
    crate::common::frame_fixture_blocks(
        &input,
        &[block(&[&[Field::Dense(&[1, 2])]]), empty_dense_bad_tags],
        crate::common::FixtureFraming::NON_INDEXED,
    );
    let region = || {
        pbfhogg::commands::extract::Region::Bbox(
            pbfhogg::commands::extract::parse_bbox("-1,-1,1,1").expect("parse bbox"),
        )
    };
    let refused = |err: pbfhogg::Error| {
        assert!(
            err.to_string().contains("stringtable index out of bounds"),
            "{err}"
        );
    };

    let single = dir.path().join("single.osm.pbf");
    refused(
        pbfhogg::commands::extract::extract(
            &input,
            crate::common::out(&single),
            &region(),
            pbfhogg::commands::extract::ExtractStrategy::Simple,
            true,
            &pbfhogg::cat::CleanAttrs::default(),
            &WriteOptions::default(),
            &pbfhogg::HeaderOverrides::default(),
            &crate::common::test_host(),
        )
        .err()
        .expect("single region refuses"),
    );
    assert!(!single.exists(), "a refused run publishes nothing");

    let multi = [
        dir.path().join("multi_a.osm.pbf"),
        dir.path().join("multi_b.osm.pbf"),
    ];
    refused(
        pbfhogg::commands::extract::extract_multi(
            &input,
            &[region(), region()],
            pbfhogg::OutputSet::files(
                &multi,
                pbfhogg::Overwrite::Refuse,
                &pbfhogg::host::Diagnostics::discard(),
            )
            .expect("stage outputs"),
            pbfhogg::commands::extract::ExtractStrategy::Simple,
            true,
            &pbfhogg::cat::CleanAttrs::default(),
            &WriteOptions::default(),
            &pbfhogg::HeaderOverrides::default(),
            &crate::common::test_host(),
        )
        .err()
        .expect("--config refuses"),
    );
    for path in &multi {
        assert!(!path.exists(), "a refused run publishes nothing");
    }
}

/// Unindexed blobs the node phase must observe before the later kinds can
/// be routed: blobs mixing kinds, a blob holding no element at all (an
/// empty dense message), and a signed way ID (-11) whose two versions lie
/// in two blobs and reference different nodes. Only the second version
/// meets the box (node 1; node 2 lies outside it), and the ID-wide rule
/// writes every version of a selected ID, so both are written: a plan that
/// let each blob decide for itself would drop the first. Relation 20 is
/// selected through way -11, relation 21 (through way 12, outside) is not.
/// Single- and multi-region simple extract give the same elements whether
/// the header claims sorted order (the observed-extent route) or not (the
/// classify-then-write route, here with ways ahead of their nodes).
#[cfg(feature = "commands")]
#[test]
fn extract_simple_routes_mixed_unindexed_blobs_by_their_observed_kinds() {
    use crate::common::groups::{Field, block};
    use crate::common::{node_ids_id_only, read_all_elements_id_only, relation_ids_id_only};
    const OUT: i64 = 50_000_000;
    let empty = block(&[&[Field::Dense(&[])]]);
    let nodes = block(&[&[Field::NodesAt(&[(1, 0, 0), (2, OUT, OUT)])]]);
    let mixed_nodes = block(&[&[Field::Dense(&[3]), Field::WaysWithRefs(&[(-11, &[2])])]]);
    let mixed_ways = block(&[&[
        Field::WaysWithRefs(&[(-11, &[1]), (12, &[2])]),
        Field::RelationsWithMembers(&[(20, &[('w', -11)]), (21, &[('w', 12)])]),
    ]]);
    let region = || {
        pbfhogg::commands::extract::Region::Bbox(
            pbfhogg::commands::extract::parse_bbox("-1,-1,1,1").expect("parse bbox"),
        )
    };
    // Each version of way -11 once, with its own refs, in output order: the
    // sorted route writes kind by kind in file order (the version referencing
    // node 2 comes first), the unsorted one every kind in file order.
    let check = |path: &Path, what: &str, ways: &[(i64, Vec<i64>)]| {
        let contents = read_all_elements_id_only(path);
        let mut nodes = node_ids_id_only(&contents);
        nodes.sort_unstable();
        assert_eq!(nodes, [1, 3], "{what}");
        let written: Vec<(i64, Vec<i64>)> = contents
            .ways
            .iter()
            .map(|(id, refs, _)| (*id, refs.clone()))
            .collect();
        assert_eq!(written, ways, "{what}");
        assert_eq!(relation_ids_id_only(&contents), [20], "{what}");
    };

    let dir = crate::common::test_scratch();
    for (name, framing, blocks, ways) in [
        (
            "sorted",
            crate::common::FixtureFraming::NON_INDEXED,
            vec![
                empty.clone(),
                nodes.clone(),
                mixed_nodes.clone(),
                mixed_ways.clone(),
            ],
            vec![(-11, vec![2]), (-11, vec![1])],
        ),
        (
            "unsorted",
            crate::common::FixtureFraming::NON_INDEXED.unsorted(),
            vec![mixed_ways, empty, mixed_nodes, nodes],
            vec![(-11, vec![1]), (-11, vec![2])],
        ),
    ] {
        let input = dir.path().join(format!("{name}.osm.pbf"));
        crate::common::frame_fixture_blocks(&input, &blocks, framing);

        let single = dir.path().join(format!("{name}-single.osm.pbf"));
        let stats = pbfhogg::commands::extract::extract(
            &input,
            crate::common::out(&single),
            &region(),
            pbfhogg::commands::extract::ExtractStrategy::Simple,
            true,
            &pbfhogg::cat::CleanAttrs::default(),
            &WriteOptions::default(),
            &pbfhogg::HeaderOverrides::default(),
            &crate::common::test_host(),
        )
        .expect("extract");
        assert_eq!(stats.nodes_in_bbox, 2, "{name}");
        assert_eq!(stats.ways_written, 2, "{name}");
        assert_eq!(stats.relations_written, 1, "{name}");
        check(&single, &format!("{name} single"), &ways);

        let multi = [
            dir.path().join(format!("{name}-multi_a.osm.pbf")),
            dir.path().join(format!("{name}-multi_b.osm.pbf")),
        ];
        pbfhogg::commands::extract::extract_multi(
            &input,
            &[region(), region()],
            pbfhogg::OutputSet::files(
                &multi,
                pbfhogg::Overwrite::Refuse,
                &pbfhogg::host::Diagnostics::discard(),
            )
            .expect("stage outputs"),
            pbfhogg::commands::extract::ExtractStrategy::Simple,
            true,
            &pbfhogg::cat::CleanAttrs::default(),
            &WriteOptions::default(),
            &pbfhogg::HeaderOverrides::default(),
            &crate::common::test_host(),
        )
        .expect("extract_multi");
        for path in &multi {
            check(path, &format!("{name} multi"), &ways);
        }
    }
}

/// The last value of each counter an extract emitted.
#[cfg(feature = "commands")]
#[derive(Default)]
struct Counters(std::sync::Mutex<std::collections::HashMap<String, i64>>);

#[cfg(feature = "commands")]
impl pbfhogg::debug::InstrumentSink for Counters {
    fn marker(&self, _name: &str) {}
    fn counter(&self, name: &str, value: i64) {
        self.0.lock().expect("sink").insert(name.to_owned(), value);
    }
}

#[cfg(feature = "commands")]
impl Counters {
    fn get(&self, name: &str) -> i64 {
        *self
            .0
            .lock()
            .expect("sink")
            .get(name)
            .unwrap_or_else(|| panic!("counter {name} was not emitted"))
    }

    /// A test host whose invocation reports its counters here.
    fn host(self: &std::sync::Arc<Self>) -> pbfhogg::host::Host {
        let mut host = crate::common::test_host();
        host.invocation = pbfhogg::host::Invocation::with_sink(
            std::sync::Arc::clone(self) as std::sync::Arc<dyn pbfhogg::debug::InstrumentSink>
        );
        host
    }
}

/// The output every extract in the test below must give.
#[cfg(feature = "commands")]
fn assert_node_1_way_11_relation_20(path: &Path, what: &str) {
    use crate::common::{
        node_ids_id_only, read_all_elements_id_only, relation_ids_id_only, way_ids_id_only,
    };
    let contents = read_all_elements_id_only(path);
    assert_eq!(node_ids_id_only(&contents), [1], "{what}");
    assert_eq!(way_ids_id_only(&contents), [11], "{what}");
    assert_eq!(relation_ids_id_only(&contents), [20], "{what}");
}

/// Forced complete-ways and smart over unindexed blobs the node phase must
/// observe before routing: a blob holding no element, a node blob, a blob
/// mixing an outside node with an unmatched way, a way-only blob holding the
/// matched way, and a blob mixing an unmatched way with the relations. Only
/// the three blobs holding ways reach way classify and only the last reaches
/// relation classify; the multi-region write schedule holds only the three
/// blobs whose observed extents may hold a selected element (the node blob,
/// the matched way's and the relations'), whether a retained frame or a
/// read then fills each slot. Output is node 1, way 11 and relation 20,
/// sorted and unsorted, single region and `--config` alike.
#[cfg(feature = "commands")]
#[test]
fn extract_dependency_routes_unindexed_blobs_by_their_observed_kinds() {
    use crate::common::groups::{Field, block};
    use pbfhogg::commands::extract::ExtractStrategy;
    const OUT: i64 = 50_000_000;
    let empty = block(&[&[Field::Dense(&[])]]);
    let nodes = block(&[&[Field::NodesAt(&[(1, 0, 0), (2, OUT, OUT)])]]);
    let mixed_nodes = block(&[&[
        Field::NodesAt(&[(3, OUT, OUT)]),
        Field::WaysWithRefs(&[(10, &[2])]),
    ]]);
    let ways = block(&[&[Field::WaysWithRefs(&[(11, &[1])])]]);
    let mixed_relations = block(&[&[
        Field::WaysWithRefs(&[(12, &[2])]),
        Field::RelationsWithMembers(&[(20, &[('w', 11)]), (21, &[('w', 12)])]),
    ]]);
    let region = || {
        pbfhogg::commands::extract::Region::Bbox(
            pbfhogg::commands::extract::parse_bbox("-1,-1,1,1").expect("parse bbox"),
        )
    };
    let dir = crate::common::test_scratch();
    for (name, framing, blocks) in [
        (
            "sorted",
            crate::common::FixtureFraming::NON_INDEXED,
            vec![
                empty.clone(),
                nodes.clone(),
                mixed_nodes.clone(),
                ways.clone(),
                mixed_relations.clone(),
            ],
        ),
        (
            "unsorted",
            crate::common::FixtureFraming::NON_INDEXED.unsorted(),
            vec![mixed_relations, ways, empty, mixed_nodes, nodes],
        ),
    ] {
        let input = dir.path().join(format!("{name}.osm.pbf"));
        crate::common::frame_fixture_blocks(&input, &blocks, framing);
        for strategy in [ExtractStrategy::CompleteWays, ExtractStrategy::Smart] {
            let what = format!("{name} {strategy:?}");
            let single = dir
                .path()
                .join(format!("{name}-{strategy:?}-single.osm.pbf"));
            let counters = std::sync::Arc::new(Counters::default());
            pbfhogg::commands::extract::extract(
                &input,
                crate::common::out(&single),
                &region(),
                strategy,
                true,
                &pbfhogg::cat::CleanAttrs::default(),
                &forced(),
                &pbfhogg::HeaderOverrides::default(),
                &counters.host(),
            )
            .expect("extract");
            assert_eq!(counters.get("smart_pass1_node_blobs"), 5, "{what}");
            assert_eq!(counters.get("smart_pass1_way_blobs"), 3, "{what}");
            assert_eq!(counters.get("smart_pass1_relation_blobs"), 1, "{what}");
            assert_node_1_way_11_relation_20(&single, &format!("{what} single"));

            let multi = ["a", "b"].map(|r| {
                dir.path()
                    .join(format!("{name}-{strategy:?}-multi_{r}.osm.pbf"))
            });
            let counters = std::sync::Arc::new(Counters::default());
            pbfhogg::commands::extract::extract_multi(
                &input,
                &[region(), region()],
                pbfhogg::OutputSet::files(
                    &multi,
                    pbfhogg::Overwrite::Refuse,
                    &pbfhogg::host::Diagnostics::discard(),
                )
                .expect("stage outputs"),
                strategy,
                true,
                &pbfhogg::cat::CleanAttrs::default(),
                &forced(),
                &pbfhogg::HeaderOverrides::default(),
                &counters.host(),
            )
            .expect("extract_multi");
            assert_eq!(counters.get("multi_extract_way_blobs"), 3, "{what}");
            assert_eq!(counters.get("multi_extract_relation_blobs"), 1, "{what}");
            assert_eq!(counters.get("multi_extract_write_blobs"), 3, "{what}");
            for path in &multi {
                assert_node_1_way_11_relation_20(path, &format!("{what} multi"));
            }
        }
    }
}

/// A forced complete-ways or smart multi-extract over an unindexed blob
/// mixing a node only the first region selects with a way only the second
/// selects (through a node in another blob): the blob is read for both
/// regions, so a node-only region admission would drop the way from the
/// second.
#[cfg(feature = "commands")]
#[test]
fn extract_dependency_reads_a_mixed_unindexed_blob_for_every_region_it_serves() {
    use crate::common::groups::{Field, block};
    use crate::common::{node_ids_id_only, read_all_elements_id_only, way_ids_id_only};
    use pbfhogg::commands::extract::ExtractStrategy;
    const FAR: i64 = 50_000_000;
    let dir = crate::common::test_scratch();
    let input = dir.path().join("mixed.osm.pbf");
    crate::common::frame_fixture_blocks(
        &input,
        &[
            block(&[&[Field::NodesAt(&[(1, 0, 0), (2, FAR, FAR)])]]),
            block(&[&[
                Field::NodesAt(&[(3, 0, 0)]),
                Field::WaysWithRefs(&[(10, &[2])]),
            ]]),
        ],
        crate::common::FixtureFraming::NON_INDEXED,
    );
    let region = |bbox: &str| {
        pbfhogg::commands::extract::Region::Bbox(
            pbfhogg::commands::extract::parse_bbox(bbox).expect("parse bbox"),
        )
    };
    // Two regions, and 65 with the far one at index 64: past one mask word
    // and past the 64-region frame limit, where node classify observes
    // with frames off. The regions between select nothing.
    let plans = [
        vec![region("-1,-1,1,1"), region("4,4,6,6")],
        std::iter::once(region("-1,-1,1,1"))
            .chain((0..63).map(|_| region("10,10,11,11")))
            .chain(std::iter::once(region("4,4,6,6")))
            .collect(),
    ];
    for (strategy, regions) in [ExtractStrategy::CompleteWays, ExtractStrategy::Smart]
        .into_iter()
        .flat_map(|s| plans.iter().map(move |p| (s, p)))
    {
        let n = regions.len();
        let outputs: Vec<_> = (0..n)
            .map(|i| dir.path().join(format!("{strategy:?}-{n}-{i}.osm.pbf")))
            .collect();
        let strategy_label = format!("{strategy:?} with {n} regions");
        pbfhogg::commands::extract::extract_multi(
            &input,
            regions,
            pbfhogg::OutputSet::files(
                &outputs,
                pbfhogg::Overwrite::Refuse,
                &pbfhogg::host::Diagnostics::discard(),
            )
            .expect("stage outputs"),
            strategy,
            true,
            &pbfhogg::cat::CleanAttrs::default(),
            &forced(),
            &pbfhogg::HeaderOverrides::default(),
            &crate::common::test_host(),
        )
        .expect("extract_multi");
        let near = read_all_elements_id_only(&outputs[0]);
        assert_eq!(node_ids_id_only(&near), [1, 3], "{strategy_label} near");
        assert!(way_ids_id_only(&near).is_empty(), "{strategy_label} near");
        let far = read_all_elements_id_only(&outputs[n - 1]);
        assert_eq!(node_ids_id_only(&far), [2], "{strategy_label} far");
        assert_eq!(way_ids_id_only(&far), [10], "{strategy_label} far");
        for path in &outputs[1..n - 1] {
            let empty = read_all_elements_id_only(path);
            assert!(node_ids_id_only(&empty).is_empty(), "{strategy_label}");
            assert!(way_ids_id_only(&empty).is_empty(), "{strategy_label}");
        }
    }
}

/// Forced complete-ways and smart over unindexed input read no blob holding
/// no element in any later phase, so the node classify gives its empty
/// dense messages the write pass's checks: a tag run naming a key past the
/// string table is refused, single region and `--config` alike, and
/// nothing is published.
#[cfg(feature = "commands")]
#[test]
fn extract_dependency_refuses_a_bad_empty_dense_message_no_later_phase_reads() {
    use crate::common::groups::{Field, block};
    use pbfhogg::commands::extract::ExtractStrategy;
    let dir = crate::common::test_scratch();
    let input = dir.path().join("bad-empty.osm.pbf");
    // String table [""], one group whose dense message holds no ID and only
    // a `keys_vals` run (field 10): key 5, then the delimiter.
    let empty_dense_bad_tags = vec![0x0a, 2, 0x0a, 0, 0x12, 6, 0x12, 4, 0x52, 2, 5, 0];
    crate::common::frame_fixture_blocks(
        &input,
        &[block(&[&[Field::Dense(&[1, 2])]]), empty_dense_bad_tags],
        crate::common::FixtureFraming::NON_INDEXED,
    );
    let region = || {
        pbfhogg::commands::extract::Region::Bbox(
            pbfhogg::commands::extract::parse_bbox("-1,-1,1,1").expect("parse bbox"),
        )
    };
    let refused = |err: pbfhogg::Error| {
        assert!(
            err.to_string().contains("stringtable index out of bounds"),
            "{err}"
        );
    };
    for strategy in [ExtractStrategy::CompleteWays, ExtractStrategy::Smart] {
        let single = dir.path().join(format!("{strategy:?}-single.osm.pbf"));
        refused(
            pbfhogg::commands::extract::extract(
                &input,
                crate::common::out(&single),
                &region(),
                strategy,
                true,
                &pbfhogg::cat::CleanAttrs::default(),
                &forced(),
                &pbfhogg::HeaderOverrides::default(),
                &crate::common::test_host(),
            )
            .err()
            .expect("single region refuses"),
        );
        assert!(!single.exists(), "a refused run publishes nothing");

        let multi = [
            dir.path().join(format!("{strategy:?}-multi_a.osm.pbf")),
            dir.path().join(format!("{strategy:?}-multi_b.osm.pbf")),
        ];
        refused(
            pbfhogg::commands::extract::extract_multi(
                &input,
                &[region(), region()],
                pbfhogg::OutputSet::files(
                    &multi,
                    pbfhogg::Overwrite::Refuse,
                    &pbfhogg::host::Diagnostics::discard(),
                )
                .expect("stage outputs"),
                strategy,
                true,
                &pbfhogg::cat::CleanAttrs::default(),
                &forced(),
                &pbfhogg::HeaderOverrides::default(),
                &crate::common::test_host(),
            )
            .err()
            .expect("--config refuses"),
        );
        for path in &multi {
            assert!(!path.exists(), "a refused run publishes nothing");
        }
    }
}

// ---------------------------------------------------------------------------
// getid (include mode)
// ---------------------------------------------------------------------------

#[test]
fn getid_include_non_indexed_parity() {
    let dir = crate::common::test_scratch();
    let in_idx = dir.path().join("in_idx.osm.pbf");
    let in_non = dir.path().join("in_non.osm.pbf");
    let out_idx = dir.path().join("out_idx.osm.pbf");
    let out_non = dir.path().join("out_non.osm.pbf");
    write_both(&in_idx, &in_non);

    let ids_vec = ["n1".to_string(), "n5".to_string(), "w1000".to_string()]
        .iter()
        .map(ToString::to_string)
        .collect::<Vec<_>>();
    let id_set = pbfhogg::getid::parse_ids(&ids_vec).expect("parse ids");
    let opts = pbfhogg::getid::GetidOptions {
        add_referenced: None,
        report_found: false,
    };
    let write = forced();
    let hdr = pbfhogg::HeaderOverrides::default();

    pbfhogg::getid::getid(
        &in_idx,
        crate::common::out(&out_idx),
        &id_set,
        &opts,
        &write,
        &hdr,
        &crate::common::test_host(),
    )
    .expect("getid indexed");
    pbfhogg::getid::getid(
        &in_non,
        crate::common::out(&out_non),
        &id_set,
        &opts,
        &write,
        &hdr,
        &crate::common::test_host(),
    )
    .expect("getid non-indexed");

    assert_elements_equivalent(&out_idx, &out_non);
}

// ---------------------------------------------------------------------------
// apply-changes (`merge`)
// ---------------------------------------------------------------------------
//
// Pins the non-indexed parity contract for `apply-changes --force`.
// The earlier regression over-emitted one node: the scanner emitted
// non-indexed blobs as `DrainItem::Rewritten` carrying the placeholder
// `kind=Node` and `id_range=None` (→ (0, 0) on the wire), so the
// drain's per-kind upsert cursor never advanced past any id. At
// end-of-stream the trailing-creates loop re-emitted every modify the
// worker had already handled inline. Fixed 2026-04-23 by recovering
// the true `(kind, min_id, max_id)` from the payload before routing it
// into the drain.
//
// The forced output is also wholly indexed: the blobs the diff leaves
// alone (here the way and relation blobs) are reframed with indexdata
// scanned from their payload, not copied unindexed beside the indexed
// rewrites, which made a partially indexed file every schedule walk
// refuses.

fn write_osc_gz(path: &Path, xml: &str) {
    let file = File::create(path).expect("create osc.gz");
    let mut enc = flate2::write::GzEncoder::new(file, flate2::Compression::fast());
    enc.write_all(xml.as_bytes()).expect("write xml");
    enc.finish().expect("finish gz");
}

#[test]
fn apply_changes_non_indexed_parity() {
    let dir = crate::common::test_scratch();
    let in_idx = dir.path().join("in_idx.osm.pbf");
    let in_non = dir.path().join("in_non.osm.pbf");
    let osc = dir.path().join("diff.osc.gz");
    let out_idx = dir.path().join("out_idx.osm.pbf");
    let out_non = dir.path().join("out_non.osm.pbf");
    write_both(&in_idx, &in_non);

    // A minimal OSC: modify node 2, delete node 3, create node 100.
    write_osc_gz(
        &osc,
        r#"<?xml version="1.0" encoding="UTF-8"?>
<osmChange version="0.6">
  <modify>
    <node id="2" lat="11.0" lon="21.0" version="2"/>
  </modify>
  <delete>
    <node id="3" lat="0" lon="0" version="2"/>
  </delete>
  <create>
    <node id="100" lat="55.0" lon="12.0" version="1"/>
  </create>
</osmChange>
"#,
    );

    let opts = pbfhogg::apply_changes::MergeOptions {
        write: forced(),
        locations_on_ways: None,
        parallelism: pbfhogg::Parallelism::Auto,
        allow_version_regression: false,
    };
    pbfhogg::apply_changes::merge(
        &in_idx,
        &osc,
        crate::common::out(&out_idx),
        &opts,
        &pbfhogg::HeaderOverrides::default(),
        &crate::common::test_host(),
    )
    .expect("merge indexed");
    pbfhogg::apply_changes::merge(
        &in_non,
        &osc,
        crate::common::out(&out_non),
        &opts,
        &pbfhogg::HeaderOverrides::default(),
        &crate::common::test_host(),
    )
    .expect("merge non-indexed");

    assert_elements_equivalent(&out_idx, &out_non);
    crate::common::assert_every_data_blob_indexed(&out_non);
}

// ---------------------------------------------------------------------------
// check --refs
// ---------------------------------------------------------------------------
//
// `check_refs` reads a non-indexed file in one combined pass that judges
// each blob's ways and relations against the sets as they stand, and
// reads again only the blobs whose judgement missed a reference. Pin that
// its counts match the indexed twin's, so no dropped provisional
// judgement is counted and no re-read one counted twice.

#[cfg(feature = "commands")] // uses pbfhogg::check, gated behind `commands`
#[test]
fn check_refs_non_indexed_parity() {
    let dir = crate::common::test_scratch();
    let in_idx = dir.path().join("in_idx.osm.pbf");
    let in_non = dir.path().join("in_non.osm.pbf");
    write_both(&in_idx, &in_non);

    let opts = pbfhogg::check::refs::CheckRefsOptions {
        direct_io: false,
        check_relations: true,
        show_ids: None,
    };
    let idx = pbfhogg::check::refs::check_refs(&in_idx, &opts, &crate::common::test_host())
        .expect("check_refs indexed")
        .complete()
        .expect("complete");
    let non = pbfhogg::check::refs::check_refs(&in_non, &opts, &crate::common::test_host())
        .expect("check_refs non-indexed")
        .complete()
        .expect("complete");

    assert_eq!(idx.node_count, non.node_count, "node_count parity");
    assert_eq!(idx.way_count, non.way_count, "way_count parity");
    assert_eq!(
        idx.relation_count, non.relation_count,
        "relation_count parity"
    );
    assert_eq!(
        idx.missing_node_refs, non.missing_node_refs,
        "missing_node_refs parity"
    );
    assert_eq!(
        idx.missing_way_refs, non.missing_way_refs,
        "missing_way_refs parity"
    );
    assert_eq!(
        idx.missing_node_members, non.missing_node_members,
        "missing_node_members parity"
    );
    assert_eq!(
        idx.missing_relation_members, non.missing_relation_members,
        "missing_relation_members parity"
    );
    assert_eq!(idx.is_valid(), non.is_valid(), "is_valid parity");
}

// ---------------------------------------------------------------------------
// inspect --show-id
// ---------------------------------------------------------------------------
//
// `show_element` gates blob-skip on `blob.index()`; non-indexed blobs
// are decompressed and element-scanned unconditionally. Finding the
// target element must work regardless. These tests pin the outcome
// (found / not-found) and the rendered header line on both twins.

#[test]
fn show_element_non_indexed_parity() {
    let dir = crate::common::test_scratch();
    let in_idx = dir.path().join("in_idx.osm.pbf");
    let in_non = dir.path().join("in_non.osm.pbf");
    write_both(&in_idx, &in_non);

    use pbfhogg::ElementKind;
    use pbfhogg::inspect::show_element_to;

    // Render one lookup into a buffer: (found, output text).
    let show = |path: &std::path::Path, ty: ElementKind, id: i64| -> (bool, String) {
        let mut out: Vec<u8> = Vec::new();
        let found = show_element_to(path, ty, id, false, &mut out, &crate::common::test_host())
            .expect("show_element_to");
        (found, String::from_utf8(out).expect("utf8 output"))
    };

    // Hit: node 5 exists in the fixture.
    let (idx_hit, idx_text) = show(&in_idx, ElementKind::Node, 5);
    let (non_hit, non_text) = show(&in_non, ElementKind::Node, 5);
    assert!(idx_hit, "node 5 must be found on indexed fixture");
    assert!(non_hit, "node 5 must be found on non-indexed fixture");
    assert!(idx_text.starts_with("node/5\n"), "got {idx_text:?}");
    assert!(non_text.starts_with("node/5\n"), "got {non_text:?}");

    // Miss: no node at id 999.
    let (idx_miss, idx_miss_text) = show(&in_idx, ElementKind::Node, 999);
    let (non_miss, non_miss_text) = show(&in_non, ElementKind::Node, 999);
    assert!(!idx_miss, "node 999 must NOT be found on indexed fixture");
    assert!(
        !non_miss,
        "node 999 must NOT be found on non-indexed fixture"
    );
    assert!(idx_miss_text.is_empty() && non_miss_text.is_empty());

    // Hit on a way.
    let (idx_way, idx_way_text) = show(&in_idx, ElementKind::Way, 1_000);
    let (non_way, non_way_text) = show(&in_non, ElementKind::Way, 1_000);
    assert!(idx_way, "way 1000 must be found on indexed fixture");
    assert!(non_way, "way 1000 must be found on non-indexed fixture");
    assert!(
        idx_way_text.starts_with("way/1000\n"),
        "got {idx_way_text:?}"
    );
    assert!(
        non_way_text.starts_with("way/1000\n"),
        "got {non_way_text:?}"
    );
}

// ---------------------------------------------------------------------------
// check --ids (verify_ids)
// ---------------------------------------------------------------------------
//
// Pins parity between indexed and non-indexed `check --ids --full`
// reports. An earlier regression fired spurious `TypeOrder` violations on
// non-indexed input, from offsets compared across per-kind schedules that
// each held every non-indexed blob. Type order is now judged from an
// indexed file's per-kind schedules and from a non-indexed file's decoded
// kinds, read in one pass.

#[cfg(feature = "commands")] // uses pbfhogg::check, gated behind `commands`
#[test]
fn check_ids_non_indexed_parity() {
    let dir = crate::common::test_scratch();
    let in_idx = dir.path().join("in_idx.osm.pbf");
    let in_non = dir.path().join("in_non.osm.pbf");
    write_both(&in_idx, &in_non);

    let opts = pbfhogg::check::verify_ids::VerifyIdsOptions {
        max_errors: 100,
        direct_io: false,
        full: true,
        type_filter: None,
    };
    let idx = pbfhogg::check::verify_ids::verify_ids(&in_idx, &opts, &crate::common::test_host())
        .expect("verify_ids indexed")
        .complete()
        .expect("complete");
    let non = pbfhogg::check::verify_ids::verify_ids(&in_non, &opts, &crate::common::test_host())
        .expect("verify_ids non-indexed")
        .complete()
        .expect("complete");

    // `indexed` field deliberately WILL differ - that's its whole point.
    // All other report fields must match.
    assert!(idx.indexed, "indexed fixture must self-report as indexed");
    assert!(
        !non.indexed,
        "non-indexed fixture must self-report as non-indexed"
    );

    assert_eq!(idx.header_sorted, non.header_sorted, "header_sorted parity");
    assert_eq!(idx.full, non.full, "full parity");
    assert_eq!(idx.node_count, non.node_count, "node_count parity");
    assert_eq!(idx.way_count, non.way_count, "way_count parity");
    assert_eq!(
        idx.relation_count, non.relation_count,
        "relation_count parity"
    );
    assert_eq!(
        idx.total_violations, non.total_violations,
        "total_violations parity"
    );
    assert_eq!(idx.passed, non.passed, "passed parity");
}

// ---------------------------------------------------------------------------
// derive_changes
// ---------------------------------------------------------------------------
//
// `derive_changes` and `diff` require sorted input and accept non-indexed.
// The sequential (`jobs=1`) block-pair merge runs when both inputs carry
// indexdata, the element-level stream when either lacks it; the two must
// print the same text, metadata included. Every element carries full
// metadata, and the old and new files use different block sizes, so the
// stream crosses block boundaries on one side while the other side's
// block is half consumed.

fn meta(version: i32) -> TestMeta {
    TestMeta {
        version,
        timestamp: 1_700_000_000 + i64::from(version),
        changeset: 9_000 + i64::from(version),
        uid: 42,
        user: "mapper & co",
        visible: true,
    }
}

fn derive_old_elements() -> (
    Vec<TestNode<'static>>,
    Vec<TestWay<'static>>,
    Vec<TestRelation<'static>>,
) {
    let mut nodes = generate_nodes(20, 1);
    for (i, n) in nodes.iter_mut().enumerate() {
        n.meta = Some(meta(1));
        if i % 3 == 0 {
            n.tags = vec![("amenity", "cafe")];
        }
    }
    let mut ways = generate_ways(6, 1_000, 3, 1);
    for w in &mut ways {
        w.tags = vec![("highway", "primary")];
        w.meta = Some(meta(2));
    }
    let relations = (0..3)
        .map(|i| TestRelation {
            id: 100 + i,
            members: vec![TestMember {
                id: MemberId::Way(1_000 + i),
                role: "outer",
            }],
            tags: vec![("type", "multipolygon")],
            meta: Some(meta(3)),
        })
        .collect();
    (nodes, ways, relations)
}

/// The old elements with every change kind applied to every element kind,
/// each changed element bumping its version.
fn derive_new_elements() -> (
    Vec<TestNode<'static>>,
    Vec<TestWay<'static>>,
    Vec<TestRelation<'static>>,
) {
    let (mut nodes, mut ways, mut relations) = derive_old_elements();
    nodes[1].tags = vec![("amenity", "restaurant")];
    nodes[1].meta = Some(meta(2));
    nodes[7].lat += 1_000;
    nodes[7].meta = Some(meta(2));
    nodes.retain(|n| n.id != 3 && n.id != 12);
    nodes.push(TestNode {
        id: 100,
        lat: 555_000_000,
        lon: 120_000_000,
        tags: vec![("name", "new\nline")],
        meta: Some(meta(1)),
    });
    ways[2].refs.push(1);
    ways[2].meta = Some(meta(3));
    ways.remove(4);
    ways.push(TestWay {
        id: 2_000,
        refs: vec![1, 2],
        tags: vec![("building", "yes")],
        meta: Some(meta(1)),
    });
    relations[0].members[0].role = "inner";
    relations[0].meta = Some(meta(4));
    relations.remove(2);
    relations.push(TestRelation {
        id: 200,
        members: vec![TestMember {
            id: MemberId::Node(1),
            role: "label",
        }],
        tags: vec![("type", "boundary")],
        meta: Some(meta(1)),
    });
    (nodes, ways, relations)
}

/// Write the old and new files, each once with indexdata and once without,
/// returning `(old_idx, old_non, new_idx, new_non)`.
fn write_derive_pair(dir: &Path) -> [std::path::PathBuf; 4] {
    let paths = ["old_idx", "old_non", "new_idx", "new_non"]
        .map(|name| dir.join(format!("{name}.osm.pbf")));
    let (nodes, ways, relations) = derive_old_elements();
    write_multi_block_test_pbf(&paths[0], &nodes, &ways, &relations, 3);
    write_multi_block_non_indexed_pbf(&paths[1], &nodes, &ways, &relations, 3);
    let (nodes, ways, relations) = derive_new_elements();
    write_multi_block_test_pbf(&paths[2], &nodes, &ways, &relations, 4);
    write_multi_block_non_indexed_pbf(&paths[3], &nodes, &ways, &relations, 4);
    assert_indexed(&paths[0]);
    assert_non_indexed(&paths[1]);
    assert_indexed(&paths[2]);
    assert_non_indexed(&paths[3]);
    paths
}

fn derive_text(dir: &Path, old: &Path, new: &Path, name: &str) -> String {
    let osc = dir.join(name);
    pbfhogg::diff::derive::derive_changes(
        old,
        new,
        crate::common::out(&osc),
        false,
        false,
        None,
        pbfhogg::Parallelism::from_jobs(1),
        &crate::common::test_host(),
        crate::common::scratch_in(dir),
    )
    .expect("derive_changes");
    std::fs::read_to_string(&osc).expect("read derived OSC")
}

fn diff_text(old: &Path, new: &Path) -> String {
    let mut out = Vec::new();
    pbfhogg::diff::diff(
        old,
        new,
        &mut out,
        &pbfhogg::diff::DiffOptions {
            suppress_common: false,
            verbose: true,
            type_filter: None,
            parallelism: pbfhogg::Parallelism::from_jobs(1),
            locations: false,
        },
        false,
        &crate::common::test_host(),
    )
    .expect("diff");
    String::from_utf8(out).expect("diff text is UTF-8")
}

/// The OSC derive prints does not depend on which sequential path ran: a
/// pair without indexdata on either side, or on one side only, prints the
/// indexed pair's text byte for byte, full metadata on creates and
/// modifies included.
#[test]
fn derive_changes_non_indexed_parity() {
    let dir = crate::common::test_scratch();
    let [old_idx, old_non, new_idx, new_non] = write_derive_pair(dir.path());

    let indexed = derive_text(dir.path(), &old_idx, &new_idx, "ii.osc");
    for (old, new, name) in [
        (&old_non, &new_non, "nn.osc"),
        (&old_idx, &new_non, "in.osc"),
        (&old_non, &new_idx, "ni.osc"),
    ] {
        let text = derive_text(dir.path(), old, new, name);
        assert_eq!(text, indexed, "{name} differs from the indexed derive");
    }

    // The fixture exercises every action, and every created and modified
    // element - each kind, dense nodes included - carries its full
    // metadata, so a writer that dropped it on both paths alike still fails.
    for section in ["<create>", "<modify>", "<delete>"] {
        assert!(indexed.contains(section), "no {section} in: {indexed}");
    }
    let (changed, _deletes) = indexed
        .split_once("<delete>")
        .expect("the delete section follows creates and modifies");
    let mut seen = Vec::new();
    for element in changed.split('<') {
        let Some(kind) = ["node ", "way ", "relation "]
            .into_iter()
            .find(|k| element.starts_with(k))
        else {
            continue;
        };
        seen.push(kind);
        for attr in [
            "version=\"",
            "timestamp=\"",
            "changeset=\"",
            "uid=\"42\"",
            "user=\"mapper &amp; co\"",
        ] {
            assert!(element.contains(attr), "no {attr} on <{element}");
        }
    }
    for kind in ["node ", "way ", "relation "] {
        assert!(
            seen.iter().filter(|&&k| k == kind).count() >= 2,
            "expected a created and a modified {kind}in: {indexed}"
        );
    }
    assert!(changed.contains("timestamp=\"2023-11-14T22:13:24Z\" changeset=\"9004\""));
}

/// A same-content pair whose visibility differs is a modify of the new
/// record on every derive route: a hide prints the new version with
/// `visible="false"` (apply's deletion, carrying the tombstone's version),
/// an unhide prints it without `visible`. A versionless dense hidden slot
/// counts too. The text diff still reports every such pair as common.
#[test]
fn derive_classifies_a_visibility_only_change_as_a_modify() {
    let dir = crate::common::test_scratch();
    let hidden = |version| TestMeta {
        visible: false,
        ..meta(version)
    };
    let mut nodes = generate_nodes(8, 1);
    for n in &mut nodes {
        n.meta = Some(meta(1));
    }
    let mut ways = generate_ways(2, 1_000, 3, 1);
    for w in &mut ways {
        w.meta = Some(meta(1));
    }
    let relations = vec![TestRelation {
        id: 100,
        members: vec![TestMember {
            id: MemberId::Way(1_000),
            role: "outer",
        }],
        tags: vec![("type", "multipolygon")],
        meta: Some(meta(1)),
    }];
    let mut old_nodes = nodes.clone();
    old_nodes[3].meta = Some(hidden(1));
    let mut new_nodes = nodes;
    new_nodes[1].meta = Some(hidden(5));
    new_nodes[3].meta = Some(meta(6));
    new_nodes[5].meta = Some(hidden(0));
    let mut new_ways = ways.clone();
    new_ways[0].meta = Some(hidden(5));
    let mut new_relations = relations.clone();
    new_relations[0].meta = Some(hidden(5));

    let paths = ["old_idx", "old_non", "new_idx", "new_non"]
        .map(|name| dir.path().join(format!("{name}.osm.pbf")));
    write_multi_block_test_pbf(&paths[0], &old_nodes, &ways, &relations, 3);
    write_multi_block_non_indexed_pbf(&paths[1], &old_nodes, &ways, &relations, 3);
    write_multi_block_test_pbf(&paths[2], &new_nodes, &new_ways, &new_relations, 3);
    write_multi_block_non_indexed_pbf(&paths[3], &new_nodes, &new_ways, &new_relations, 3);
    let [old_idx, old_non, new_idx, new_non] = paths;

    let indexed = derive_text(dir.path(), &old_idx, &new_idx, "ii.osc");
    for (old, new, name) in [
        (&old_non, &new_non, "nn.osc"),
        (&old_idx, &new_non, "in.osc"),
    ] {
        assert_eq!(derive_text(dir.path(), old, new, name), indexed, "{name}");
    }
    let (before, modify) = indexed.split_once("<modify>").expect("a modify section");
    let (modify, _) = modify.split_once("</modify>").expect("modify closes");
    assert!(
        !before.contains("<node ") && !before.contains("<way "),
        "{indexed}"
    );
    let entries: Vec<&str> = modify
        .split('<')
        .filter(|e| {
            ["node ", "way ", "relation "]
                .iter()
                .any(|k| e.starts_with(k))
        })
        .collect();
    assert_eq!(entries.len(), 5, "{indexed}");
    let entry = |prefix: &str| {
        *entries
            .iter()
            .find(|e| e.starts_with(prefix))
            .unwrap_or_else(|| panic!("no {prefix} in {indexed}"))
    };
    for (prefix, version) in [
        ("node id=\"2\"", Some(5)),
        ("way id=\"1000\"", Some(5)),
        ("relation id=\"100\"", Some(5)),
        ("node id=\"6\"", None),
    ] {
        let e = entry(prefix);
        assert!(e.contains("visible=\"false\""), "{e}");
        match version {
            Some(v) => assert!(e.contains(&format!("version=\"{v}\"")), "{e}"),
            None => assert!(!e.contains("version="), "{e}"),
        }
    }
    let unhide = entry("node id=\"4\"");
    assert!(
        unhide.contains("version=\"6\"") && !unhide.contains("visible="),
        "{unhide}"
    );
    let after_modify = indexed.split_once("</modify>").map_or("", |(_, rest)| rest);
    assert!(
        !after_modify.contains("id=\""),
        "no delete expected: {indexed}"
    );

    for (old, new) in [(&old_idx, &new_idx), (&old_non, &new_non)] {
        let text = diff_text(old, new);
        assert!(
            !text.lines().any(|l| l.starts_with(['*', '+', '-'])),
            "text diff must see only common pairs: {text}"
        );
    }
}

/// The same for the text diff, verbose details included.
#[test]
fn diff_non_indexed_parity() {
    let dir = crate::common::test_scratch();
    let [old_idx, old_non, new_idx, new_non] = write_derive_pair(dir.path());

    let indexed = diff_text(&old_idx, &new_idx);
    for (old, new) in [
        (&old_non, &new_non),
        (&old_idx, &new_non),
        (&old_non, &new_idx),
    ] {
        assert_eq!(diff_text(old, new), indexed);
    }
    for line in [
        "*n2 v1 -> v2",
        "  +\"amenity\"=\"restaurant\"",
        "-n3 v1",
        "+n100 v1",
    ] {
        assert!(indexed.contains(line), "no {line:?} in: {indexed}");
    }
}

/// A frame of unknown type whose body is no `Blob` message, spliced after
/// the first data blob, changes no diff: both arms pass it by its extent,
/// the unindexed element stream as the indexed cursor does.
#[test]
fn diff_passes_an_unknown_frame_on_both_arms() {
    let dir = crate::common::test_scratch();
    let [old_idx, old_non, new_idx, new_non] = write_derive_pair(dir.path());
    let indexed = diff_text(&old_idx, &new_idx);

    let frame = crate::common::adversarial::raw_frame("x-vendor", &[0xff; 16]);
    let spliced = |path: &Path| {
        let bytes = std::fs::read(path).expect("read the fixture");
        let blobs = crate::common::adversarial::locate_blobs(&bytes);
        let at = blobs[1].blob_end;
        let mut out = bytes[..at].to_vec();
        out.extend_from_slice(&frame);
        out.extend_from_slice(&bytes[at..]);
        let name = path.file_name().expect("a file name").to_string_lossy();
        let spliced = path.with_file_name(format!("vendor-{name}"));
        std::fs::write(&spliced, out).expect("write the spliced file");
        spliced
    };
    for (old, new) in [
        (&old_non, &new_non),
        (&old_idx, &new_idx),
        (&old_idx, &new_non),
    ] {
        assert_eq!(diff_text(&spliced(old), &spliced(new)), indexed);
    }
}

// ---------------------------------------------------------------------------
// renumber (external)
// ---------------------------------------------------------------------------
//
// Unlike the commands with a `force: true` bypass, `renumber_external`
// rejects non-indexed input outright - it schedules blobs from their
// indexdata and has no degraded fallback. Pin
// the error message so the contract is explicit and anyone removing
// the check sees this test break.

#[test]
fn renumber_external_rejects_non_indexed() {
    let dir = crate::common::test_scratch();
    let in_idx = dir.path().join("in_idx.osm.pbf");
    let in_non = dir.path().join("in_non.osm.pbf");
    let out_idx = dir.path().join("out_idx.osm.pbf");
    let out_non = dir.path().join("out_non.osm.pbf");
    write_both(&in_idx, &in_non);

    let opts = pbfhogg::commands::renumber::RenumberOptions {
        start_node_id: 1,
        start_way_id: 1,
        start_relation_id: 1,
    };

    // Indexed input proceeds normally.
    let stats_idx = pbfhogg::commands::renumber::renumber_external(
        &in_idx,
        crate::common::out(&out_idx),
        &opts,
        &pbfhogg::write::WriteOptions::default(),
        &pbfhogg::HeaderOverrides::default(),
        &crate::common::test_host(),
    )
    .expect("renumber must accept indexed input");
    assert!(
        stats_idx.nodes_written > 0,
        "sanity: indexed renumber produced nodes"
    );

    // Non-indexed input is rejected with an actionable error message.
    let err = pbfhogg::commands::renumber::renumber_external(
        &in_non,
        crate::common::out(&out_non),
        &opts,
        &pbfhogg::write::WriteOptions::default(),
        &pbfhogg::HeaderOverrides::default(),
        &crate::common::test_host(),
    )
    .expect_err("renumber must reject non-indexed input");
    let msg = err.to_string();
    assert!(
        msg.contains("indexdata") || msg.contains("indexed"),
        "error message must mention indexdata/indexed; got: {msg}"
    );
}

// ---------------------------------------------------------------------------
// extract_multi (CompleteWays strategy)
// ---------------------------------------------------------------------------
//
// Pins the non-indexed parity contract for `extract_multi` under
// the `CompleteWays` strategy. The earlier regression emitted an
// empty file because `collect_pass1_generic`'s sorted path only
// populated per-kind schedules from blobs with indexdata, so on
// a fully non-indexed input all three schedules stayed empty and
// the pass-2 writer emitted nothing. Non-indexed blobs now reach
// node classify, which observes the kinds each holds and routes it
// to the later phases of those kinds (see
// `smart.rs::collect_pass1_generic`).

#[cfg(feature = "commands")] // uses pbfhogg::extract, gated behind `commands`
#[test]
fn extract_multi_complete_ways_non_indexed_parity() {
    let dir = crate::common::test_scratch();
    let in_idx = dir.path().join("in_idx.osm.pbf");
    let in_non = dir.path().join("in_non.osm.pbf");
    write_both(&in_idx, &in_non);

    let regions = || {
        let bbox_a =
            pbfhogg::commands::extract::parse_bbox("0.0,0.0,0.0006,0.0006").expect("parse bbox a");
        let bbox_b =
            pbfhogg::commands::extract::parse_bbox("0.0,0.0,0.002,0.002").expect("parse bbox b");
        vec![
            pbfhogg::commands::extract::Region::Bbox(bbox_a),
            pbfhogg::commands::extract::Region::Bbox(bbox_b),
        ]
    };
    let outputs = |suffix: &str| {
        [
            dir.path().join(format!("a_{suffix}.osm.pbf")),
            dir.path().join(format!("b_{suffix}.osm.pbf")),
        ]
    };
    let outputs_idx = outputs("idx");
    let outputs_non = outputs("non");

    for (input, paths) in [(&in_idx, &outputs_idx), (&in_non, &outputs_non)] {
        pbfhogg::commands::extract::extract_multi(
            input,
            &regions(),
            pbfhogg::OutputSet::files(
                paths,
                pbfhogg::Overwrite::Refuse,
                &pbfhogg::host::Diagnostics::discard(),
            )
            .expect("stage outputs"),
            pbfhogg::commands::extract::ExtractStrategy::CompleteWays,
            true,
            &pbfhogg::cat::CleanAttrs::default(),
            &forced(),
            &pbfhogg::HeaderOverrides::default(),
            &crate::common::test_host(),
        )
        .expect("extract_multi");
    }

    assert_elements_equivalent(&outputs_idx[0], &outputs_non[0]);
    assert_elements_equivalent(&outputs_idx[1], &outputs_non[1]);
}

// Pins the non-indexed parity contract for `extract --strategy smart`
// under `force: true`, including smart's relation-member expansion.
// Shares a root cause with the CompleteWays case above - the sorted
// pass-1 scheduler dropped non-indexed blobs on the floor - and was
// fixed by the same change in `smart.rs::collect_pass1_generic`.
#[cfg(feature = "commands")] // uses pbfhogg::extract, gated behind `commands`
#[test]
fn extract_smart_non_indexed_parity() {
    let dir = crate::common::test_scratch();
    let in_idx = dir.path().join("in_idx.osm.pbf");
    let in_non = dir.path().join("in_non.osm.pbf");
    let out_idx = dir.path().join("out_idx.osm.pbf");
    let out_non = dir.path().join("out_non.osm.pbf");
    write_smart_both(&in_idx, &in_non);

    let bbox = pbfhogg::commands::extract::parse_bbox("12.4,55.6,12.7,55.8").expect("parse bbox");
    let region = pbfhogg::commands::extract::Region::Bbox(bbox);

    pbfhogg::commands::extract::extract(
        &in_idx,
        crate::common::out(&out_idx),
        &region,
        pbfhogg::commands::extract::ExtractStrategy::Smart,
        true,
        &pbfhogg::cat::CleanAttrs::default(),
        &forced(),
        &pbfhogg::HeaderOverrides::default(),
        &crate::common::test_host(),
    )
    .expect("extract indexed");
    pbfhogg::commands::extract::extract(
        &in_non,
        crate::common::out(&out_non),
        &region,
        pbfhogg::commands::extract::ExtractStrategy::Smart,
        true,
        &pbfhogg::cat::CleanAttrs::default(),
        &forced(),
        &pbfhogg::HeaderOverrides::default(),
        &crate::common::test_host(),
    )
    .expect("extract non-indexed");

    assert_elements_equivalent(&out_idx, &out_non);
}

// ---------------------------------------------------------------------------
// merge_pbf (cat --dedupe)
// ---------------------------------------------------------------------------
//
// `merge_pbf` merges N sorted PBFs into one with exact-duplicate
// dedup. `require_indexdata(.., force: true, ..)` gates the
// non-indexed fast-path but allows a slower full-decode fallback.
// Parity: merging (indexed, indexed) vs (non-indexed, non-indexed)
// must produce element-equivalent output. Use A + A as inputs so
// the dedup path fires on every element.

/// Write two disjoint sorted PBFs for merge_pbf. `path_a` contains
/// nodes 1..=5 only; `path_b` contains nodes 6..=10 plus ways 1000,
/// 1001 and relation 100. No overlap, so merge should produce the
/// union with zero duplicates removed.
fn write_disjoint_pair(path_a: &Path, path_b: &Path) {
    let a_nodes: Vec<TestNode> = (0_i32..5)
        .map(|i| TestNode {
            id: i64::from(i) + 1,
            lat: i * 1000,
            lon: i * 1000,
            tags: vec![],
            meta: None,
        })
        .collect();
    write_test_pbf_sorted(path_a, &a_nodes, &[], &[]);

    let b_nodes: Vec<TestNode> = (0_i32..5)
        .map(|i| TestNode {
            id: i64::from(i) + 6,
            lat: (i + 5) * 1000,
            lon: (i + 5) * 1000,
            tags: vec![],
            meta: None,
        })
        .collect();
    let b_ways = vec![
        TestWay {
            id: 1_000,
            refs: vec![6, 7],
            tags: vec![("highway", "primary")],
            meta: None,
        },
        TestWay {
            id: 1_001,
            refs: vec![8, 9, 10],
            tags: vec![("building", "yes")],
            meta: None,
        },
    ];
    let b_rels = vec![TestRelation {
        id: 100,
        members: vec![TestMember {
            id: MemberId::Way(1_000),
            role: "outer",
        }],
        tags: vec![("type", "multipolygon")],
        meta: None,
    }];
    write_test_pbf_sorted(path_b, &b_nodes, &b_ways, &b_rels);
}

#[test]
fn merge_pbf_non_indexed_parity() {
    let dir = crate::common::test_scratch();

    // Build indexed twins of a disjoint pair, then rebuild as
    // non-indexed twins via the non-indexed writer's helper by
    // writing custom fixtures. Reuse `write_disjoint_pair` for
    // indexed; inline a non-indexed variant below.
    let a_idx = dir.path().join("a_idx.osm.pbf");
    let b_idx = dir.path().join("b_idx.osm.pbf");
    let a_non = dir.path().join("a_non.osm.pbf");
    let b_non = dir.path().join("b_non.osm.pbf");
    write_disjoint_pair(&a_idx, &b_idx);

    // Rebuild the same content as non-indexed.
    let a_nodes: Vec<TestNode> = (0_i32..5)
        .map(|i| TestNode {
            id: i64::from(i) + 1,
            lat: i * 1000,
            lon: i * 1000,
            tags: vec![],
            meta: None,
        })
        .collect();
    let b_nodes: Vec<TestNode> = (0_i32..5)
        .map(|i| TestNode {
            id: i64::from(i) + 6,
            lat: (i + 5) * 1000,
            lon: (i + 5) * 1000,
            tags: vec![],
            meta: None,
        })
        .collect();
    let b_ways = vec![
        TestWay {
            id: 1_000,
            refs: vec![6, 7],
            tags: vec![("highway", "primary")],
            meta: None,
        },
        TestWay {
            id: 1_001,
            refs: vec![8, 9, 10],
            tags: vec![("building", "yes")],
            meta: None,
        },
    ];
    let b_rels = vec![TestRelation {
        id: 100,
        members: vec![TestMember {
            id: MemberId::Way(1_000),
            role: "outer",
        }],
        tags: vec![("type", "multipolygon")],
        meta: None,
    }];
    write_test_pbf_non_indexed(&a_non, &a_nodes, &[], &[]);
    write_test_pbf_non_indexed(&b_non, &b_nodes, &b_ways, &b_rels);

    let out_idx = dir.path().join("out_idx.osm.pbf");
    let out_non = dir.path().join("out_non.osm.pbf");

    let opts = pbfhogg::write::WriteOptions {
        force: true,
        ..Default::default()
    };
    let stats_idx = pbfhogg::cat::dedupe::merge_pbf(
        &[&a_idx, &b_idx],
        crate::common::out(&out_idx),
        &opts,
        &pbfhogg::HeaderOverrides::default(),
        &crate::common::test_host(),
    )
    .expect("merge_pbf indexed");
    let stats_non = pbfhogg::cat::dedupe::merge_pbf(
        &[&a_non, &b_non],
        crate::common::out(&out_non),
        &opts,
        &pbfhogg::HeaderOverrides::default(),
        &crate::common::test_host(),
    )
    .expect("merge_pbf non-indexed");

    // The indexed side copies its disjoint blobs through undecoded, so its
    // counts are indexdata claims; the non-indexed side scans every blob and
    // observes them. Parity holds on the total, not on the split.
    let total = |s: &pbfhogg::cat::dedupe::MergePbfStats| {
        s.nodes + s.ways + s.relations + s.passthrough_claimed
    };
    assert_eq!(total(&stats_idx), total(&stats_non), "element total parity");
    assert_eq!(
        stats_non.passthrough_claimed, 0,
        "non-indexed input claims nothing"
    );
    assert_eq!(
        stats_idx.duplicates_removed, stats_non.duplicates_removed,
        "duplicates_removed parity"
    );
    assert_elements_equivalent(&out_idx, &out_non);

    // Sanity: we produced an actual union (no silent passthrough bug).
    assert_eq!(
        stats_non.nodes, 10,
        "union must contain both disjoint node sets"
    );
    assert_eq!(stats_non.ways, 2, "union must contain b's ways");
    assert_eq!(stats_non.relations, 1, "union must contain b's relation");
    assert_eq!(
        stats_idx.duplicates_removed, 0,
        "no overlap -> no duplicates"
    );
}
