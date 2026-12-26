//! getid / removeid correctness tests.

use crate::common::{
    TestMeta, TestNode, TestRelation, TestWay, generate_nodes, generate_ways,
    node_ids_id_only as node_ids, read_all_elements_id_only as read_all_elements,
    relation_ids_id_only as relation_ids, way_ids_id_only as way_ids, write_multi_block_test_pbf,
    write_test_pbf,
};
use pbfhogg::ElementId;
use pbfhogg::subset::{
    ElementIds, References, RemoveByIdOptions, SelectByIdOptions, remove_by_id, select_by_id,
};

fn id(text: &str) -> ElementId {
    text.parse().expect("parse ID")
}

fn ids(texts: &[&str]) -> ElementIds {
    texts.iter().copied().map(id).collect()
}

/// `allow_unindexed` is set here and below: most fixtures are written without
/// indexdata.
fn default_opts() -> SelectByIdOptions {
    SelectByIdOptions {
        allow_unindexed: true,
        ..SelectByIdOptions::default()
    }
}

fn add_ref_opts() -> SelectByIdOptions {
    SelectByIdOptions {
        references: References::Include,
        ..default_opts()
    }
}

fn removal_opts() -> RemoveByIdOptions {
    RemoveByIdOptions {
        allow_unindexed: true,
        ..RemoveByIdOptions::default()
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct RawNodeMeta {
    id: i64,
    version: Option<i32>,
    changeset: Option<i64>,
    uid: Option<i32>,
    user: Option<String>,
    visible: Option<bool>,
}

type RawWayMeta = RawNodeMeta;

/// The stored metadata (timestamp aside) of every `kind` element, from the
/// independent decode: what getid wrote, which the claims cannot show for a
/// dense -1 rewritten as 0.
fn read_raw_kind_meta(path: &std::path::Path, kind: &str) -> Vec<RawNodeMeta> {
    crate::common::read_raw_meta(path)
        .into_iter()
        .filter(|e| e.kind == kind)
        .map(|e| {
            let raw = e
                .raw
                .unwrap_or_else(|| panic!("{kind} {} carries no metadata", e.id));
            RawNodeMeta {
                id: e.id,
                version: raw.version,
                changeset: raw.changeset,
                uid: raw.uid,
                user: raw.user,
                visible: raw.visible,
            }
        })
        .collect()
}

fn read_raw_node_meta(path: &std::path::Path) -> Vec<RawNodeMeta> {
    read_raw_kind_meta(path, "node")
}

fn read_raw_way_meta(path: &std::path::Path) -> Vec<RawWayMeta> {
    read_raw_kind_meta(path, "way")
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[test]
fn pbf_id_list_refuses_a_late_partial_index_after_workers_start() {
    use pbfhogg::write::{BlockBuilder, PbfWriter};
    use pbfhogg::{ByteOffset, Compression, ErrorKind};
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, Ordering};

    #[derive(Default)]
    struct PoolRan(AtomicBool);
    impl pbfhogg::debug::InstrumentSink for PoolRan {
        fn marker(&self, _: &str) {}

        fn counter(&self, name: &str, _: i64) {
            if name == "classify_unordered_result_recv_wait_ns" {
                self.0.store(true, Ordering::Relaxed);
            }
        }
    }

    let scratch = crate::common::test_scratch();
    let input = scratch.path().join("ids.pbf");
    // The tail is farther away than the producer and worker queues can hold.
    const NODE_BLOBS: usize = 2_048;
    crate::common::write_many_block_pbf(&input, NODE_BLOBS);
    let set = ElementIds::from_pbf(&input, &crate::common::test_host()).expect("read ID list");
    assert_eq!(set.len(), NODE_BLOBS as u64 * 3 + 3);
    let (nodes, others): (Vec<_>, Vec<_>) = set
        .iter()
        .partition(|id| id.kind == pbfhogg::ElementKind::Node);
    assert_eq!(nodes.len(), NODE_BLOBS * 3);
    assert_eq!(others, ["w1000", "w2000", "r5000"].map(id));

    let indexed = std::fs::read(&input).expect("read indexed fixture");
    let broken = crate::common::adversarial::mutate_blob_payload(&indexed, 2, |payload| {
        *payload = vec![0xff];
    });
    let run = |bytes: &[u8]| {
        std::fs::write(&input, bytes).expect("write fixture");
        let ran = Arc::new(PoolRan::default());
        let host = pbfhogg::host::Host {
            invocation: pbfhogg::host::Invocation::with_sink(Arc::clone(&ran) as Arc<_>),
            ..crate::common::test_host()
        };
        let Err(error) = ElementIds::from_pbf(&input, &host) else {
            panic!("accepted malformed ID list");
        };
        assert!(ran.0.load(Ordering::Relaxed));
        error
    };
    assert_eq!(run(&broken).blob_index(), Some(2));

    let tail_offset = broken.len() as u64;
    let mut writer = PbfWriter::new(broken, Compression::None);
    let mut tail = BlockBuilder::new();
    tail.add_node(1, 0, 0, [], None);
    writer
        .write_primitive_block_no_indexdata(tail.take().expect("build node").expect("node block"))
        .expect("write unindexed tail");
    let mixed = writer.into_inner().expect("mixed fixture");
    let error = run(&mixed);
    assert!(matches!(
        error.kind(),
        ErrorKind::MissingIndexdata { partial: true, .. }
    ));
    assert_eq!(error.source_path(), Some(input.as_path()));
    assert_eq!(error.blob_index(), Some(NODE_BLOBS as u64 + 3));
    assert_eq!(error.byte_offset(), Some(ByteOffset(tail_offset)));
}

/// `report_found` collects the requested IDs that were written, on the
/// write path. The set must be exactly the requested IDs present in the
/// input - not the requested set (which would hide misses) and not every
/// written element (which would report referenced nodes nobody asked
/// for). `None` when the caller did not ask, so "not requested" stays
/// distinguishable from "requested, found nothing".
#[test]
fn getid_reports_found_ids_without_rereading_output() {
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
        &[],
        &[],
    );

    // Not asked for: no set at all.
    let id_set = ids(&["n1"]);
    let stats = select_by_id(
        &input,
        crate::common::out_replace(&output),
        &id_set,
        &default_opts(),
        &crate::common::test_host(),
    )
    .expect("getid");
    assert!(
        stats.found.is_none(),
        "found must be None unless report_found was set",
    );

    // Asked for: n1 exists, n99 does not.
    let id_set = ids(&["n1", "n99"]);
    let opts = SelectByIdOptions {
        report_found: true,
        ..default_opts()
    };
    let stats = select_by_id(
        &input,
        crate::common::out_replace(&output),
        &id_set,
        &opts,
        &crate::common::test_host(),
    )
    .expect("getid");
    let found = stats.found.expect("report_found was set");
    assert!(
        found.contains(id("n1")),
        "n1 was written and must be reported"
    );
    assert!(
        !found.contains(id("n99")),
        "n99 is absent from the input and must not be reported as found",
    );
}

/// With `--add-referenced` the output also carries nodes pulled in by a
/// matched way. Those were never requested, so they must not appear in
/// the found set - otherwise the "did not find" report would go silent
/// on genuinely missing IDs. This path runs `process_block` on decode
/// worker threads, so it exercises the parallel collection route.
#[test]
fn getid_found_ids_exclude_referenced_pull_ins() {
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
            tags: vec![],
            meta: None,
        }],
        &[],
    );

    let id_set = ids(&["w10", "w11"]);
    let opts = SelectByIdOptions {
        report_found: true,
        ..add_ref_opts()
    };
    let stats = select_by_id(
        &input,
        crate::common::out(&output),
        &id_set,
        &opts,
        &crate::common::test_host(),
    )
    .expect("getid");
    let found = stats.found.expect("report_found was set");
    assert!(
        found.contains(id("w10")),
        "w10 was written and must be reported"
    );
    assert!(
        !found.contains(id("w11")),
        "w11 does not exist and must not be reported as found",
    );
    assert!(
        found.len() == 1,
        "referenced nodes 1 and 2 were pulled in, not requested, and must not be reported",
    );
}

#[test]
fn getid_nodes() {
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
            TestNode {
                id: 3,
                lat: 120_000_000,
                lon: 220_000_000,
                tags: vec![("name", "c")],
                meta: None,
            },
        ],
        &[],
        &[],
    );

    let id_set = ids(&["n1", "n3"]);
    let stats = select_by_id(
        &input,
        crate::common::out(&output),
        &id_set,
        &default_opts(),
        &crate::common::test_host(),
    )
    .expect("getid");
    let c = read_all_elements(&output);

    assert_eq!(node_ids(&c), vec![1, 3]);
    assert_eq!(stats.nodes_written, 2);
}

#[test]
fn getid_mixed_types() {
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
        &[
            TestWay {
                id: 10,
                refs: vec![1, 2],
                tags: vec![("highway", "primary")],
                meta: None,
            },
            TestWay {
                id: 11,
                refs: vec![1],
                tags: vec![],
                meta: None,
            },
        ],
        &[TestRelation {
            id: 100,
            members: vec![],
            tags: vec![("type", "route")],
            meta: None,
        }],
    );

    let id_set = ids(&["n2", "w10", "r100"]);
    let stats = select_by_id(
        &input,
        crate::common::out(&output),
        &id_set,
        &default_opts(),
        &crate::common::test_host(),
    )
    .expect("getid");
    let c = read_all_elements(&output);

    assert_eq!(node_ids(&c), vec![2]);
    assert_eq!(way_ids(&c), vec![10]);
    assert_eq!(relation_ids(&c), vec![100]);
    assert_eq!(stats.nodes_written, 1);
    assert_eq!(stats.ways_written, 1);
    assert_eq!(stats.relations_written, 1);
}

#[test]
fn getid_add_referenced() {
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
            TestNode {
                id: 3,
                lat: 120_000_000,
                lon: 220_000_000,
                tags: vec![],
                meta: None,
            },
            TestNode {
                id: 4,
                lat: 130_000_000,
                lon: 230_000_000,
                tags: vec![],
                meta: None,
            },
        ],
        &[TestWay {
            id: 10,
            refs: vec![1, 2, 3],
            tags: vec![("highway", "primary")],
            meta: None,
        }],
        &[],
    );

    // Without --add-referenced: only the way
    let id_set = ids(&["w10"]);
    let stats = select_by_id(
        &input,
        crate::common::out(&output),
        &id_set,
        &default_opts(),
        &crate::common::test_host(),
    )
    .expect("getid");
    let c = read_all_elements(&output);
    assert!(node_ids(&c).is_empty());
    assert_eq!(way_ids(&c), vec![10]);
    assert_eq!(stats.ways_written, 1);
    assert_eq!(stats.nodes_written, 0);

    // With --add-referenced: way + its referenced nodes
    let output2 = dir.path().join("output2.osm.pbf");
    let stats = select_by_id(
        &input,
        crate::common::out(&output2),
        &id_set,
        &add_ref_opts(),
        &crate::common::test_host(),
    )
    .expect("getid");
    let c = read_all_elements(&output2);
    assert_eq!(node_ids(&c), vec![1, 2, 3]);
    assert_eq!(way_ids(&c), vec![10]);
    assert_eq!(stats.nodes_written, 3);
    assert_eq!(stats.ways_written, 1);
}

#[test]
fn removeid_nodes() {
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
            TestNode {
                id: 3,
                lat: 120_000_000,
                lon: 220_000_000,
                tags: vec![],
                meta: None,
            },
        ],
        &[],
        &[],
    );

    let id_set = ids(&["n2"]);
    let stats = remove_by_id(
        &input,
        crate::common::out(&output),
        &id_set,
        &removal_opts(),
        &crate::common::test_host(),
    )
    .expect("removeid");
    let c = read_all_elements(&output);

    assert_eq!(node_ids(&c), vec![1, 3]);
    assert_eq!(stats.nodes_written, 2);
}

#[test]
fn removeid_mixed_types() {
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
        &[
            TestWay {
                id: 10,
                refs: vec![1, 2],
                tags: vec![],
                meta: None,
            },
            TestWay {
                id: 11,
                refs: vec![1],
                tags: vec![],
                meta: None,
            },
        ],
        &[
            TestRelation {
                id: 100,
                members: vec![],
                tags: vec![],
                meta: None,
            },
            TestRelation {
                id: 101,
                members: vec![],
                tags: vec![],
                meta: None,
            },
        ],
    );

    let id_set = ids(&["n1", "w11", "r100"]);
    let stats = remove_by_id(
        &input,
        crate::common::out(&output),
        &id_set,
        &removal_opts(),
        &crate::common::test_host(),
    )
    .expect("removeid");
    let c = read_all_elements(&output);

    assert_eq!(node_ids(&c), vec![2]);
    assert_eq!(way_ids(&c), vec![10]);
    assert_eq!(relation_ids(&c), vec![101]);
    assert_eq!(stats.nodes_written, 1);
    assert_eq!(stats.ways_written, 1);
    assert_eq!(stats.relations_written, 1);
}

#[test]
fn getid_empty_result() {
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
        &[],
        &[],
    );

    let id_set = ids(&["n999"]);
    let stats = select_by_id(
        &input,
        crate::common::out(&output),
        &id_set,
        &default_opts(),
        &crate::common::test_host(),
    )
    .expect("getid");
    let c = read_all_elements(&output);

    assert!(node_ids(&c).is_empty());
    assert_eq!(stats.nodes_written, 0);
}

#[test]
fn getid_preserves_tags() {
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
                tags: vec![("name", "test"), ("amenity", "bench")],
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
        &[],
        &[],
    );

    let id_set = ids(&["n1"]);
    select_by_id(
        &input,
        crate::common::out(&output),
        &id_set,
        &default_opts(),
        &crate::common::test_host(),
    )
    .expect("getid");
    let c = read_all_elements(&output);

    assert_eq!(c.nodes.len(), 1);
    let (id, ref tags) = c.nodes[0];
    assert_eq!(id, 1);
    assert_eq!(
        tags,
        &[
            ("name".to_string(), "test".to_string()),
            ("amenity".to_string(), "bench".to_string()),
        ]
    );
}

/// The Osmosis -1 version no longer drops the slot: it is written as
/// version 0 (libosmium's reading) with the other fields kept, so a real
/// timestamp, uid or user beside it survives.
#[test]
fn getid_keeps_a_dense_version_minus_one_slot_as_version_zero() {
    let dir = crate::common::test_scratch();
    let input = dir.path().join("input.osm.pbf");
    let output = dir.path().join("output.osm.pbf");

    write_test_pbf(
        &input,
        &[TestNode {
            id: 1,
            lat: 100_000_000,
            lon: 200_000_000,
            tags: vec![("name", "sentinel")],
            meta: Some(TestMeta {
                version: -1,
                timestamp: 0,
                changeset: -1,
                uid: 17,
                user: "osmosis",
                visible: true,
            }),
        }],
        &[],
        &[],
    );

    let id_set = ids(&["n1"]);
    select_by_id(
        &input,
        crate::common::out(&output),
        &id_set,
        &default_opts(),
        &crate::common::test_host(),
    )
    .expect("getid");

    let nodes = read_raw_node_meta(&output);
    assert_eq!(nodes.len(), 1);
    assert_eq!(
        nodes[0],
        RawNodeMeta {
            id: 1,
            version: Some(0),
            changeset: Some(0),
            uid: Some(17),
            user: Some("osmosis".to_string()),
            visible: Some(true),
        }
    );
}

#[test]
fn getid_normalizes_dense_node_changeset_minus_one_to_zero() {
    let dir = crate::common::test_scratch();
    let input = dir.path().join("input.osm.pbf");
    let output = dir.path().join("output.osm.pbf");

    write_test_pbf(
        &input,
        &[TestNode {
            id: 1,
            lat: 100_000_000,
            lon: 200_000_000,
            tags: vec![("name", "sentinel")],
            meta: Some(TestMeta {
                version: 7,
                timestamp: 1_700_000_000,
                changeset: -1,
                uid: 42,
                user: "mapper",
                visible: false,
            }),
        }],
        &[],
        &[],
    );

    let id_set = ids(&["n1"]);
    select_by_id(
        &input,
        crate::common::out(&output),
        &id_set,
        &default_opts(),
        &crate::common::test_host(),
    )
    .expect("getid");

    let nodes = read_raw_node_meta(&output);
    assert_eq!(nodes.len(), 1);
    assert_eq!(
        nodes[0],
        RawNodeMeta {
            id: 1,
            version: Some(7),
            changeset: Some(0),
            uid: Some(42),
            user: Some("mapper".to_string()),
            visible: Some(false),
        }
    );
}

#[test]
/// The Osmosis -1 sentinels mark their own fields absent, field by field as
/// libosmium reads them: the other fields the `Info` carries, explicit zeros
/// and the empty user included, are kept.
fn getid_normalizes_way_version_minus_one_to_absent_version() {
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
            tags: vec![("highway", "service")],
            meta: Some(TestMeta {
                version: -1,
                timestamp: 0,
                changeset: -1,
                uid: 0,
                user: "",
                visible: true,
            }),
        }],
        &[],
    );

    let id_set = ids(&["w10"]);
    select_by_id(
        &input,
        crate::common::out(&output),
        &id_set,
        &default_opts(),
        &crate::common::test_host(),
    )
    .expect("getid");

    let ways = read_raw_way_meta(&output);
    assert_eq!(ways.len(), 1);
    assert_eq!(
        ways[0],
        RawWayMeta {
            id: 10,
            version: None,
            changeset: None,
            uid: Some(0),
            user: Some(String::new()),
            // The writer omits a plain `visible` true.
            visible: None,
        }
    );
}

#[test]
fn getid_normalizes_way_changeset_minus_one_to_absent() {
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
            tags: vec![("highway", "service")],
            meta: Some(TestMeta {
                version: 4,
                timestamp: 1_700_000_000,
                changeset: -1,
                uid: 9,
                user: "osmosis",
                visible: false,
            }),
        }],
        &[],
    );

    let id_set = ids(&["w10"]);
    select_by_id(
        &input,
        crate::common::out(&output),
        &id_set,
        &default_opts(),
        &crate::common::test_host(),
    )
    .expect("getid");

    let ways = read_raw_way_meta(&output);
    assert_eq!(ways.len(), 1);
    assert_eq!(
        ways[0],
        RawWayMeta {
            id: 10,
            version: Some(4),
            changeset: None,
            uid: Some(9),
            user: Some("osmosis".to_string()),
            visible: Some(false),
        }
    );
}

/// A versionless `Info` keeps its real fields through re-encoding: before
/// presence was carried, the whole `Info` was dropped, losing the user and
/// turning the deleted way visible.
#[test]
fn getid_keeps_fields_of_versionless_way_info() {
    let dir = crate::common::test_scratch();
    let input = dir.path().join("input.osm.pbf");
    let output = dir.path().join("output.osm.pbf");

    write_test_pbf(
        &input,
        &[],
        &[TestWay {
            id: 10,
            refs: vec![1, 2],
            tags: vec![],
            meta: Some(TestMeta {
                version: -1,
                timestamp: 1_700_000_000,
                changeset: 5,
                uid: 9,
                user: "alice",
                visible: false,
            }),
        }],
        &[],
    );

    let id_set = ids(&["w10"]);
    select_by_id(
        &input,
        crate::common::out(&output),
        &id_set,
        &default_opts(),
        &crate::common::test_host(),
    )
    .expect("getid");

    let ways = read_raw_way_meta(&output);
    assert_eq!(
        ways,
        [RawWayMeta {
            id: 10,
            version: None,
            changeset: Some(5),
            uid: Some(9),
            user: Some("alice".to_string()),
            visible: Some(false),
        }]
    );
}

#[test]
fn getid_from_id_file() {
    let dir = crate::common::test_scratch();
    let input = dir.path().join("input.osm.pbf");
    let output = dir.path().join("output.osm.pbf");
    let id_file = dir.path().join("ids.txt");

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
            TestNode {
                id: 3,
                lat: 120_000_000,
                lon: 220_000_000,
                tags: vec![],
                meta: None,
            },
        ],
        &[TestWay {
            id: 10,
            refs: vec![1, 2],
            tags: vec![],
            meta: None,
        }],
        &[],
    );

    std::fs::write(&id_file, "# comment\nn1\nw10\n\nn3\n").expect("write id file");

    let id_set = pbfhogg::subset::read_id_file(&id_file, None).expect("parse file");
    let stats = select_by_id(
        &input,
        crate::common::out(&output),
        &id_set,
        &default_opts(),
        &crate::common::test_host(),
    )
    .expect("getid");
    let c = read_all_elements(&output);

    assert_eq!(node_ids(&c), vec![1, 3]);
    assert_eq!(way_ids(&c), vec![10]);
    assert_eq!(stats.nodes_written, 2);
    assert_eq!(stats.ways_written, 1);
}

#[test]
fn getid_add_referenced_plus_direct_node() {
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
            TestNode {
                id: 3,
                lat: 120_000_000,
                lon: 220_000_000,
                tags: vec![],
                meta: None,
            },
            TestNode {
                id: 4,
                lat: 130_000_000,
                lon: 230_000_000,
                tags: vec![],
                meta: None,
            },
        ],
        &[TestWay {
            id: 10,
            refs: vec![2, 3],
            tags: vec![],
            meta: None,
        }],
        &[],
    );

    // Request node 1 directly + way 10 with refs → should get nodes 1,2,3 + way 10
    let id_set = ids(&["n1", "w10"]);
    let stats = select_by_id(
        &input,
        crate::common::out(&output),
        &id_set,
        &add_ref_opts(),
        &crate::common::test_host(),
    )
    .expect("getid");
    let c = read_all_elements(&output);

    assert_eq!(node_ids(&c), vec![1, 2, 3]);
    assert_eq!(way_ids(&c), vec![10]);
    assert_eq!(stats.nodes_written, 3);
    assert_eq!(stats.ways_written, 1);
}

#[test]
fn getid_remove_tags_strips_referenced_nodes() {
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
                tags: vec![("name", "keep")],
                meta: None,
            },
            TestNode {
                id: 2,
                lat: 110_000_000,
                lon: 210_000_000,
                tags: vec![("name", "strip")],
                meta: None,
            },
            TestNode {
                id: 3,
                lat: 120_000_000,
                lon: 220_000_000,
                tags: vec![("name", "strip")],
                meta: None,
            },
        ],
        &[TestWay {
            id: 10,
            refs: vec![1, 2, 3],
            tags: vec![("highway", "primary")],
            meta: None,
        }],
        &[],
    );

    // Request n1 + w10 with --add-referenced --remove-tags.
    // Node 1 is explicitly requested → keep tags.
    // Nodes 2,3 are referenced-only → strip tags.
    let id_set = ids(&["n1", "w10"]);
    let opts = SelectByIdOptions {
        references: References::IncludeWithoutTags,
        ..default_opts()
    };
    let stats = select_by_id(
        &input,
        crate::common::out(&output),
        &id_set,
        &opts,
        &crate::common::test_host(),
    )
    .expect("getid");

    assert_eq!(stats.nodes_written, 3);
    assert_eq!(stats.ways_written, 1);

    let c = read_all_elements(&output);
    assert_eq!(c.nodes.len(), 3);

    // Node 1: explicitly requested, tags preserved
    let (id1, ref tags1) = c.nodes[0];
    assert_eq!(id1, 1);
    assert_eq!(tags1, &[("name".to_string(), "keep".to_string())]);

    // Nodes 2,3: referenced-only, tags stripped
    let (id2, ref tags2) = c.nodes[1];
    assert_eq!(id2, 2);
    assert!(
        tags2.is_empty(),
        "referenced-only node 2 should have no tags, got: {tags2:?}"
    );

    let (id3, ref tags3) = c.nodes[2];
    assert_eq!(id3, 3);
    assert!(
        tags3.is_empty(),
        "referenced-only node 3 should have no tags, got: {tags3:?}"
    );
}

/// Nodes 1..=9, ways 10 (nodes 1, 2), 11 (3, 4) and 12 (7, 8), and
/// relations: 100 holds n5, w10 and r101; 101 holds w11, r102 and the
/// absent r999; 102 holds n6 and r100 (a cycle back); 103 holds n7 and
/// 104 holds r100 (a parent of 100, which following members never reaches).
/// Every object is tagged, so stripping shows. Several blobs per kind, so
/// the reference phases merge across blobs.
fn write_relation_closure_fixture(path: &std::path::Path) {
    use crate::common::TestMember;
    use pbfhogg::MemberId;
    let tags = || vec![("name", "x")];
    let nodes: Vec<TestNode> = (1..=9)
        .map(|id| TestNode {
            id,
            lat: 100_000_000,
            lon: 200_000_000,
            tags: tags(),
            meta: None,
        })
        .collect();
    let way = |id, refs: Vec<i64>| TestWay {
        id,
        refs,
        tags: tags(),
        meta: None,
    };
    let member = |id| TestMember { id, role: "r" };
    let relation = |id, members: Vec<MemberId>| TestRelation {
        id,
        members: members.into_iter().map(member).collect(),
        tags: tags(),
        meta: None,
    };
    crate::common::write_test_pbf_impl(
        path,
        &nodes,
        &[
            way(10, vec![1, 2]),
            way(11, vec![3, 4]),
            way(12, vec![7, 8]),
        ],
        &[
            relation(
                100,
                vec![
                    MemberId::Node(5),
                    MemberId::Way(10),
                    MemberId::Relation(101),
                ],
            ),
            relation(
                101,
                vec![
                    MemberId::Way(11),
                    MemberId::Relation(102),
                    MemberId::Relation(999),
                ],
            ),
            relation(102, vec![MemberId::Node(6), MemberId::Relation(100)]),
            relation(103, vec![MemberId::Node(7)]),
            relation(104, vec![MemberId::Relation(100)]),
        ],
        true,
        Some(2),
    );
}

/// What a getid run wrote, by kind, each element with whether it kept tags.
fn written(path: &std::path::Path) -> Vec<(char, i64, bool)> {
    use crate::common::NormalizedElement;
    crate::common::read_in_file_order(path)
        .into_iter()
        .map(|e| match e {
            NormalizedElement::Node(n) => ('n', n.id, !n.tags.is_empty()),
            NormalizedElement::Way(w) => ('w', w.id, !w.tags.is_empty()),
            NormalizedElement::Relation(r) => ('r', r.id, !r.tags.is_empty()),
        })
        .collect()
}

/// `--add-referenced` follows relation members as osmium's `getid -r`
/// does: the relation members of a requested relation transitively,
/// through a cycle and past a member the file lacks, then the node and
/// way members of every relation reached, then the nodes of every way
/// requested or pulled in. Nothing that merely references a requested
/// object (r104), and nothing unreferenced (w12, r103, n7, n8, n9), comes
/// along. Requesting a relation the closure also reaches changes nothing.
#[test]
fn getid_add_referenced_follows_relation_members() {
    let dir = crate::common::test_scratch();
    let input = dir.path().join("input.osm.pbf");
    write_relation_closure_fixture(&input);
    let expected: Vec<(char, i64, bool)> = [
        ('n', 1),
        ('n', 2),
        ('n', 3),
        ('n', 4),
        ('n', 5),
        ('n', 6),
        ('w', 10),
        ('w', 11),
        ('r', 100),
        ('r', 101),
        ('r', 102),
    ]
    .into_iter()
    .map(|(kind, id)| (kind, id, true))
    .collect();
    for specs in [&["r100"][..], &["r100", "r102"][..], &["r100", "w10"][..]] {
        let output = dir.path().join(format!("{}.osm.pbf", specs.join("-")));
        run_getid(&input, &output, specs, &add_ref_opts()).expect("getid");
        assert_eq!(written(&output), expected, "{specs:?}");
    }

    // A relation with no relation members takes only the first relation
    // read: its node member and nothing else.
    let output = dir.path().join("r103.osm.pbf");
    run_getid(&input, &output, &["r103"], &add_ref_opts()).expect("getid");
    assert_eq!(written(&output), vec![('n', 7, true), ('r', 103, true)]);
}

/// `--remove-tags` strips every pulled-in object, of any kind, as osmium's
/// `-t` does, and only those: a requested object keeps its tags even where
/// the closure also reaches it (w11 here). The found set holds requested
/// IDs only, of every kind, so pulled-in ways and relations do not hide a
/// miss.
#[test]
fn getid_remove_tags_strips_every_pulled_in_kind() {
    let dir = crate::common::test_scratch();
    let input = dir.path().join("input.osm.pbf");
    let output = dir.path().join("output.osm.pbf");
    write_relation_closure_fixture(&input);
    let id_set = ids(&["r100", "w11", "n3", "r998"]);
    let opts = SelectByIdOptions {
        references: References::IncludeWithoutTags,
        report_found: true,
        ..SelectByIdOptions::default()
    };
    let stats = select_by_id(
        &input,
        crate::common::out(&output),
        &id_set,
        &opts,
        &crate::common::test_host(),
    )
    .expect("getid");
    assert_eq!(
        written(&output),
        vec![
            ('n', 1, false),
            ('n', 2, false),
            ('n', 3, true),
            ('n', 4, false),
            ('n', 5, false),
            ('n', 6, false),
            ('w', 10, false),
            ('w', 11, true),
            ('r', 100, true),
            ('r', 101, false),
            ('r', 102, false),
        ]
    );
    let found = stats.found.expect("report_found was set");
    assert_eq!(
        found.iter().collect::<Vec<_>>(),
        ["n3", "w11", "r100"].map(id)
    );
}

// ---------------------------------------------------------------------------
// Multi-blob raw passthrough for `removeid` (the --invert path)
// ---------------------------------------------------------------------------
//
// `remove_by_id` on input with indexdata takes the
// walker's raw-passthrough path for any OsmData blob whose ID range
// does not intersect the removal set.
// Blobs that DO intersect are decoded, filtered element-by-element,
// and re-emitted. With existing tests using single-blob fixtures, the
// raw-passthrough branch never fires under test - the intersection is
// always true because there's only one blob containing all ids.
//
// This test forces four node blobs, then removes ids confined to ONE
// blob. The three remaining blobs should pass through raw; the
// affected blob should be decoded, filtered, and re-emitted without
// the removed ids. `GetidStats` does not expose a passthrough counter,
// so the assertion is correctness-based: the non-removed ids in
// every blob must survive in file order, and the removed ids must be
// absent from the output.

#[test]
fn removeid_multi_blob_passthrough() {
    let dir = crate::common::test_scratch();
    let input = dir.path().join("input.osm.pbf");
    let output = dir.path().join("output.osm.pbf");

    // 40 nodes at block_size=10 -> 4 node blobs covering id ranges
    // 1-10, 11-20, 21-30, 31-40. Remove ids 11-20 (one blob's worth);
    // the other three blobs should take the raw-passthrough branch.
    let nodes = generate_nodes(40, 1);
    let ways = generate_ways(5, 1_000, 2, 1);
    write_multi_block_test_pbf(&input, &nodes, &ways, &[], 10);

    let id_set: ElementIds = (11..=20)
        .map(|id| ElementId {
            kind: pbfhogg::ElementKind::Node,
            id,
        })
        .collect();
    let stats = remove_by_id(
        &input,
        crate::common::out(&output),
        &id_set,
        &removal_opts(),
        &crate::common::test_host(),
    )
    .expect("removeid");

    let c = read_all_elements(&output);
    let want_nodes: Vec<i64> = (1..=10).chain(21..=40).collect();
    assert_eq!(
        node_ids(&c),
        want_nodes,
        "non-removed node ids must survive across all blobs"
    );
    // Ways untouched.
    assert_eq!(way_ids(&c), (1_000..1_005).collect::<Vec<_>>());
    // Every surviving element here rides through on the raw-passthrough
    // branch, which never decodes the blob - so `removeid` observed none of
    // them. The counts it can report are the ones its `BlobHeader.indexdata`
    // claims, and those are reported separately rather than folded into
    // "elements written", which used to present unverified metadata as an
    // observation. The output itself is checked element-by-element above, so
    // this is only about which number the command is entitled to print.
    assert_eq!(
        (
            stats.nodes_written,
            stats.ways_written,
            stats.relations_written
        ),
        (0, 0, 0),
        "nothing was decoded on the passthrough branch, so nothing is observed"
    );
    assert_eq!(
        stats.elements_copied_claimed, 35,
        "30 surviving nodes + 5 ways, per the indexdata of the blobs copied \
         through without decoding"
    );
}

/// A removal copies no blob on a claim that no blob can be true to: such a file
/// is partially indexed.
#[test]
fn removeid_takes_no_impossible_claim() {
    use crate::common::adversarial::forge_indexdata_range;
    let dir = crate::common::test_scratch();
    let input = dir.path().join("input.osm.pbf");
    let output = dir.path().join("output.osm.pbf");
    write_multi_block_test_pbf(&input, &generate_nodes(10, 1), &[], &[], 5);
    let bytes = std::fs::read(&input).expect("read");
    for impossible in [0, 1, u64::MAX] {
        let forged = forge_indexdata_range(&bytes, 2, 6, 10, Some(impossible));
        std::fs::write(&input, forged).expect("write");
        let err = remove_by_id(
            &input,
            crate::common::out(&output),
            &ElementIds::new(),
            &removal_opts(),
            &crate::common::test_host(),
        )
        .expect_err("the claim is false");
        assert!(
            matches!(
                err.kind(),
                pbfhogg::ErrorKind::MissingIndexdata { partial: true, .. }
            ),
            "{impossible}: {err:?}"
        );
        assert_eq!(err.source_path(), Some(input.as_path()), "{err}");
        assert_eq!(err.blob_index(), Some(2), "{err}");
        assert!(!output.exists());
    }
}

// ---------------------------------------------------------------------------
// Kind-claim refusal
// ---------------------------------------------------------------------------

/// Frame ordinals of the claim fixture: header, nodes, ways, relations.
const NODE_BLOB: usize = 1;
const WAY_BLOB: usize = 2;

/// A sorted, indexed file with one blob per kind: nodes 1 and 2, way 10
/// over them, relation 30 over the way.
fn write_claim_fixture(path: &std::path::Path) {
    let node = |id| TestNode {
        id,
        lat: 100_000_000,
        lon: 100_000_000,
        tags: vec![],
        meta: None,
    };
    crate::common::write_test_pbf_sorted(
        path,
        &[node(1), node(2)],
        &[TestWay {
            id: 10,
            refs: vec![1, 2],
            tags: vec![("highway", "primary")],
            meta: None,
        }],
        &[TestRelation {
            id: 30,
            members: vec![crate::common::TestMember {
                id: pbfhogg::MemberId::Way(10),
                role: "",
            }],
            tags: vec![],
            meta: None,
        }],
    );
}

/// The fixture with frame `blob`'s indexdata kind byte set to `kind`
/// (0 node, 1 way, 2 relation): a lie no producer writes.
fn forged_claim(dir: &std::path::Path, blob: usize, kind: u8) -> std::path::PathBuf {
    let honest = dir.join("honest.osm.pbf");
    write_claim_fixture(&honest);
    let bytes = std::fs::read(&honest).expect("read the fixture");
    let lying = crate::common::adversarial::mutate_blob_header_indexdata(&bytes, blob, |index| {
        index[1] = kind;
    });
    let path = dir.join(format!("blob-{blob}-claims-{kind}.osm.pbf"));
    std::fs::write(&path, lying).expect("write the forged file");
    path
}

fn assert_contradiction(
    err: &pbfhogg::Error,
    claimed: pbfhogg::ElementKind,
    found: pbfhogg::ElementKind,
    blob: usize,
    what: &str,
) {
    assert!(
        matches!(err.kind(), pbfhogg::ErrorKind::IndexdataMismatch { .. }),
        "{what}: {err:?}"
    );
    assert_eq!(
        err.kind_contradiction(),
        Some(pbfhogg::KindContradiction { claimed, found }),
        "{what}"
    );
    assert_eq!(err.blob_index(), Some(blob as u64), "{what}");
}

fn run_getid(
    input: &std::path::Path,
    output: &std::path::Path,
    specs: &[&str],
    opts: &SelectByIdOptions,
) -> pbfhogg::Result<()> {
    let id_set = ids(specs);
    select_by_id(
        input,
        crate::common::out(output),
        &id_set,
        &SelectByIdOptions {
            allow_unindexed: false,
            ..opts.clone()
        },
        &crate::common::test_host(),
    )
    .map(|_| ())
}

/// A way blob claiming nodes, decoded because a requested node ID falls in
/// its claimed range, is refused by the include walker. Before the
/// refusal the way was found by its real kind and written: a lie made
/// visible, not an answer changed.
#[test]
fn getid_include_refuses_a_way_blob_claiming_nodes() {
    let dir = crate::common::test_scratch();
    let input = forged_claim(dir.path(), WAY_BLOB, 0);
    let output = dir.path().join("out.osm.pbf");
    let err = run_getid(&input, &output, &["n10", "w10"], &default_opts())
        .expect_err("a lying claim must be refused");
    assert_contradiction(
        &err,
        pbfhogg::ElementKind::Node,
        pbfhogg::ElementKind::Way,
        WAY_BLOB,
        "include",
    );
    assert!(!output.exists(), "nothing is published on a refusal");
}

/// `--add-referenced` pass 2 refuses the same lie.
#[test]
fn getid_add_referenced_refuses_a_way_blob_claiming_nodes() {
    let dir = crate::common::test_scratch();
    let input = forged_claim(dir.path(), WAY_BLOB, 0);
    let output = dir.path().join("out.osm.pbf");
    let err = run_getid(&input, &output, &["n10", "w10"], &add_ref_opts())
        .expect_err("a lying claim must be refused");
    assert_contradiction(
        &err,
        pbfhogg::ElementKind::Node,
        pbfhogg::ElementKind::Way,
        WAY_BLOB,
        "add-referenced pass 2",
    );
    assert!(!output.exists(), "nothing is published on a refusal");
}

/// `--add-referenced` pass 1 schedules way blobs on the claim: a node blob
/// claiming ways is decoded there and refused. Before the refusal the
/// node blob was scanned as a way blob, found no ways, and the referenced
/// nodes of way 10 were silently never collected. Pass 1 reads a way blob
/// only when its claimed range holds a wanted way, so `w1` (inside the
/// forged blob's range 1..2) is requested to make the phase decode it.
#[test]
fn getid_add_referenced_pass1_refuses_a_node_blob_claiming_ways() {
    let dir = crate::common::test_scratch();
    let input = forged_claim(dir.path(), NODE_BLOB, 1);
    let output = dir.path().join("out.osm.pbf");
    let err = run_getid(&input, &output, &["w1", "w10"], &add_ref_opts())
        .expect_err("a lying claim must be refused");
    assert_contradiction(
        &err,
        pbfhogg::ElementKind::Way,
        pbfhogg::ElementKind::Node,
        NODE_BLOB,
        "add-referenced pass 1",
    );
    assert!(!output.exists(), "nothing is published on a refusal");
}

/// `--add-referenced`'s relation read schedules relation blobs on the
/// claim: a way blob claiming relations is decoded there and refused,
/// rather than read as a relation blob holding no relations.
#[test]
fn getid_add_referenced_relation_phase_refuses_a_way_blob_claiming_relations() {
    let dir = crate::common::test_scratch();
    let input = forged_claim(dir.path(), WAY_BLOB, 2);
    let output = dir.path().join("out.osm.pbf");
    let err = run_getid(&input, &output, &["r30"], &add_ref_opts())
        .expect_err("a lying claim must be refused");
    assert_contradiction(
        &err,
        pbfhogg::ElementKind::Relation,
        pbfhogg::ElementKind::Way,
        WAY_BLOB,
        "add-referenced relation phase",
    );
    assert!(!output.exists(), "nothing is published on a refusal");
}

/// `--add-referenced` selects relation blobs for its second relation read
/// and for pass 2 by their claimed ranges, so the first relation read,
/// which decodes every relation blob, holds each to its exact claim: a
/// relation blob claiming `31..31` while holding relation 30 is refused
/// there, not believed by the reads after it.
#[test]
fn getid_add_referenced_refuses_a_relation_blob_outside_its_claimed_range() {
    const RELATION_BLOB: usize = 3;
    let dir = crate::common::test_scratch();
    let honest = dir.path().join("honest.osm.pbf");
    write_claim_fixture(&honest);
    let bytes = std::fs::read(&honest).expect("read the fixture");
    let lying =
        crate::common::adversarial::forge_indexdata_range(&bytes, RELATION_BLOB, 31, 31, None);
    let input = dir.path().join("relation-range.osm.pbf");
    std::fs::write(&input, lying).expect("write the forged file");
    let output = dir.path().join("out.osm.pbf");
    let err = run_getid(&input, &output, &["r30"], &add_ref_opts())
        .expect_err("a false range on a decoded relation blob must be refused");
    assert!(
        matches!(err.kind(), pbfhogg::ErrorKind::IndexdataMismatch { .. }),
        "{err:?}"
    );
    assert_eq!(err.kind_contradiction(), None, "{err:?}");
    assert_eq!(err.blob_index(), Some(RELATION_BLOB as u64), "{err:?}");
    assert!(!output.exists(), "nothing is published on a refusal");
}

/// Each phase selects a blob by its own frame's claim, so a way stored in
/// two blobs is read from both: the way phase collects the refs of both
/// records and pass 2 writes both, while the way blob holding only an
/// unrequested way and the node blob holding only its node are skipped.
/// Forced on the same elements without indexdata, every blob is read and
/// each is written from once: the output is identical.
#[test]
fn getid_add_referenced_reads_every_blob_a_repeated_way_occupies() {
    let node = |id| TestNode {
        id,
        lat: 100_000_000,
        lon: 100_000_000,
        tags: vec![],
        meta: None,
    };
    let way = |id, refs: Vec<i64>| TestWay {
        id,
        refs,
        tags: vec![("highway", "primary")],
        meta: None,
    };
    let nodes = [node(1), node(2), node(3), node(4)];
    let ways = [way(10, vec![1, 2]), way(10, vec![3]), way(20, vec![4])];
    let expected = vec![
        ('n', 1, false),
        ('n', 2, false),
        ('n', 3, false),
        ('w', 10, true),
        ('w', 10, true),
    ];
    let dir = crate::common::test_scratch();
    for indexed in [true, false] {
        let input = dir.path().join(format!("repeated-{indexed}.osm.pbf"));
        let output = dir.path().join(format!("out-{indexed}.osm.pbf"));
        if indexed {
            crate::common::write_test_pbf_impl(&input, &nodes, &ways, &[], true, Some(1));
        } else {
            crate::common::write_multi_block_non_indexed_pbf(&input, &nodes, &ways, &[], 1);
        }
        let options = SelectByIdOptions {
            allow_unindexed: !indexed,
            ..add_ref_opts()
        };
        let id_set = ids(&["w10"]);
        select_by_id(
            &input,
            crate::common::out(&output),
            &id_set,
            &options,
            &crate::common::test_host(),
        )
        .expect("getid -r");
        assert_eq!(written(&output), expected, "indexed {indexed}");
    }
}

/// Forced unindexed input whose blobs mix kinds: the first full read (the
/// relation read when a relation is requested, else the way scan) observes
/// each blob's kinds and ID extents, and the later reads select by them. A
/// way ID (11) sits in two blobs, one also holding the requested relation,
/// so that blob is in two kind plans and pass 2 must still read it once:
/// every occurrence is written, none twice.
#[test]
fn getid_add_referenced_routes_mixed_unindexed_blobs_by_their_observed_kinds() {
    use crate::common::groups::{Field, block};
    let dir = crate::common::test_scratch();
    let input = dir.path().join("mixed.osm.pbf");
    crate::common::frame_fixture_blocks(
        &input,
        &[
            block(&[&[Field::Dense(&[1, 2, 3])]]),
            block(&[&[Field::Dense(&[4]), Field::Ways(&[10, 11])]]),
            block(&[&[Field::Ways(&[11, 12]), Field::Relations(&[20])]]),
            block(&[&[Field::Relations(&[21])]]),
        ],
        crate::common::FixtureFraming::NON_INDEXED,
    );
    for (request, expected) in [
        (
            &["w11", "r20"][..],
            vec![
                ('n', 1, false),
                ('w', 11, false),
                ('w', 11, false),
                ('r', 20, false),
            ],
        ),
        (
            &["w11"][..],
            vec![('n', 1, false), ('w', 11, false), ('w', 11, false)],
        ),
    ] {
        let output = dir.path().join(format!("out-{}.osm.pbf", request.len()));
        let id_set = ids(request);
        select_by_id(
            &input,
            crate::common::out(&output),
            &id_set,
            &add_ref_opts(),
            &crate::common::test_host(),
        )
        .expect("getid -r");
        assert_eq!(written(&output), expected, "request {request:?}");
    }
}

/// Counters an invocation emitted.
#[derive(Default)]
struct CounterSink(std::sync::Mutex<Vec<(String, i64)>>);

impl pbfhogg::debug::InstrumentSink for CounterSink {
    fn marker(&self, _name: &str) {}
    fn counter(&self, name: &str, value: i64) {
        self.0.lock().expect("sink").push((name.to_owned(), value));
    }
}

/// On forced unindexed input the way read encodes the selected ways of a
/// blob holding only ways, as on indexed input, from either first read: the
/// relation read (a relation requested) or the way read itself (none). A
/// mixed blob, whose node 3 is pulled in by its own way's reference, is
/// not prepared (its node selection is not final in the way read) and is
/// written by pass 2 in its file-order place.
#[test]
fn getid_add_referenced_prepares_way_only_blobs_of_unindexed_input() {
    use crate::common::groups::{Field, block};
    let dir = crate::common::test_scratch();
    let input = dir.path().join("prepare.osm.pbf");
    crate::common::frame_fixture_blocks(
        &input,
        &[
            block(&[&[Field::NodesAt(&[(1, 0, 0), (2, 0, 0)])]]),
            block(&[&[Field::WaysWithRefs(&[(10, &[1])])]]),
            block(&[&[Field::Dense(&[3]), Field::WaysWithRefs(&[(11, &[3])])]]),
            block(&[&[Field::RelationsWithMembers(&[(20, &[('w', 10)])])]]),
        ],
        crate::common::FixtureFraming::NON_INDEXED,
    );
    for (request, expected) in [
        (
            &["r20", "w11"][..],
            vec![
                ('n', 1, false),
                ('w', 10, false),
                ('n', 3, false),
                ('w', 11, false),
                ('r', 20, false),
            ],
        ),
        (
            &["w10", "w11"][..],
            vec![
                ('n', 1, false),
                ('w', 10, false),
                ('n', 3, false),
                ('w', 11, false),
            ],
        ),
    ] {
        let output = dir.path().join(format!("out-{}.osm.pbf", request[0]));
        let sink = std::sync::Arc::new(CounterSink::default());
        let mut host = crate::common::test_host();
        host.invocation = pbfhogg::host::Invocation::with_sink(
            std::sync::Arc::clone(&sink) as std::sync::Arc<dyn pbfhogg::debug::InstrumentSink>
        );
        let id_set = ids(request);
        select_by_id(
            &input,
            crate::common::out(&output),
            &id_set,
            &add_ref_opts(),
            &host,
        )
        .expect("getid -r");
        assert_eq!(written(&output), expected, "request {request:?}");
        let prepared = sink
            .0
            .lock()
            .expect("sink")
            .iter()
            .rev()
            .find(|(name, _)| name == "getid_prepared_way_blobs")
            .map(|(_, value)| *value);
        assert_eq!(prepared, Some(1), "request {request:?}");
    }
}

/// The second relation read on forced unindexed input selects its blobs by
/// the relation extents the first read observed: relation 30 (requested,
/// in a blob mixing nodes and relations) holds relation 31, which sits in
/// another mixed blob beside way 40, its member; way 40 refs node 1. The
/// closure reaches 31 only through the second read, then 40 and node 1.
#[test]
fn getid_add_referenced_reaches_a_nested_relation_in_an_unindexed_mixed_blob() {
    use crate::common::groups::{Field, block};
    let dir = crate::common::test_scratch();
    let input = dir.path().join("nested.osm.pbf");
    let output = dir.path().join("out.osm.pbf");
    crate::common::frame_fixture_blocks(
        &input,
        &[
            block(&[&[Field::NodesAt(&[(1, 0, 0), (2, 0, 0)])]]),
            block(&[&[
                Field::WaysWithRefs(&[(40, &[1])]),
                Field::RelationsWithMembers(&[(31, &[('w', 40)])]),
            ]]),
            block(&[&[
                Field::Dense(&[5]),
                Field::RelationsWithMembers(&[(30, &[('r', 31)])]),
            ]]),
        ],
        crate::common::FixtureFraming::NON_INDEXED,
    );
    let id_set = ids(&["r30"]);
    select_by_id(
        &input,
        crate::common::out(&output),
        &id_set,
        &add_ref_opts(),
        &crate::common::test_host(),
    )
    .expect("getid -r");
    assert_eq!(
        written(&output),
        [
            ('n', 1, false),
            ('w', 40, false),
            ('r', 31, false),
            ('r', 30, false)
        ]
    );
}

/// Invert mode (`removeid`): the way blob claiming nodes is decoded when a
/// removed node ID falls in its claimed range, and would be re-encoded
/// without regard to the way enrichment the output header carries. It is
/// refused first.
#[test]
fn removeid_refuses_a_way_blob_claiming_nodes() {
    let dir = crate::common::test_scratch();
    let input = forged_claim(dir.path(), WAY_BLOB, 0);
    let output = dir.path().join("out.osm.pbf");
    let id_set = ids(&["n10"]);
    let Err(err) = remove_by_id(
        &input,
        crate::common::out(&output),
        &id_set,
        &RemoveByIdOptions::default(),
        &crate::common::test_host(),
    ) else {
        panic!("a lying claim must be refused");
    };
    assert_contradiction(
        &err,
        pbfhogg::ElementKind::Node,
        pbfhogg::ElementKind::Way,
        WAY_BLOB,
        "removeid",
    );
    assert!(!output.exists(), "nothing is published on a refusal");
}

/// The honest fixture runs every one of those requests.
#[test]
fn getid_honest_claims_are_not_refused() {
    let dir = crate::common::test_scratch();
    let input = dir.path().join("honest.osm.pbf");
    write_claim_fixture(&input);
    for (name, specs, opts) in [
        ("include", &["n10", "w10"][..], default_opts()),
        ("add-referenced", &["n10", "w10"][..], add_ref_opts()),
        ("add-referenced-pass1", &["w10"][..], add_ref_opts()),
        ("add-referenced-relations", &["r30"][..], add_ref_opts()),
    ] {
        let output = dir.path().join(format!("{name}.osm.pbf"));
        run_getid(&input, &output, specs, &opts).unwrap_or_else(|e| panic!("{name}: {e:?}"));
        assert!(output.exists(), "{name}");
    }
    let output = dir.path().join("removeid.osm.pbf");
    let id_set = ids(&["n10"]);
    remove_by_id(
        &input,
        crate::common::out(&output),
        &id_set,
        &RemoveByIdOptions::default(),
        &crate::common::test_host(),
    )
    .expect("removeid");
    assert!(output.exists());
}

/// No IDs is a request like any other: the selection is empty and says so,
/// the removal writes every element.
#[test]
fn an_empty_set_selects_nothing_and_removes_nothing() {
    let dir = crate::common::test_scratch();
    let input = dir.path().join("input.osm.pbf");
    let (nodes, ways) = (generate_nodes(3, 1), generate_ways(1, 10, 2, 1));
    let none = ElementIds::new();
    for indexed in [true, false] {
        if indexed {
            write_test_pbf(&input, &nodes, &ways, &[]);
        } else {
            crate::common::write_multi_block_non_indexed_pbf(&input, &nodes, &ways, &[], 8);
        }
        for references in [References::Omit, References::Include] {
            let output = dir.path().join(format!("{references:?}-{indexed}.osm.pbf"));
            let stats = select_by_id(
                &input,
                crate::common::out(&output),
                &none,
                &SelectByIdOptions {
                    references,
                    report_found: true,
                    ..default_opts()
                },
                &crate::common::test_host(),
            )
            .expect("select_by_id");
            assert!(stats.found.expect("report_found was set").is_empty());
            assert!(written(&output).is_empty());
        }
        let output = dir.path().join(format!("rest-{indexed}.osm.pbf"));
        let stats = remove_by_id(
            &input,
            crate::common::out(&output),
            &none,
            &removal_opts(),
            &crate::common::test_host(),
        )
        .expect("remove_by_id");
        assert_eq!(written(&output).len(), 4);
        let counted = stats.nodes_written + stats.ways_written;
        assert_eq!(
            (counted, stats.elements_copied_claimed),
            if indexed { (0, 4) } else { (4, 0) }
        );
    }
}
