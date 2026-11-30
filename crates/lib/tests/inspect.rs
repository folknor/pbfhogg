use crate::common::{TestNode, TestRelation, TestWay, generate_nodes, write_multi_block_test_pbf};
use pbfhogg::block_builder::{self, BlockBuilder};
use pbfhogg::writer::{Compression, PbfWriter};

fn write_simple_pbf(path: &std::path::Path) {
    crate::common::write_test_pbf(
        path,
        &[
            TestNode {
                id: 1,
                lat: 510_000_000,
                lon: -1_000_000,
                tags: vec![],
                meta: None,
            },
            TestNode {
                id: 2,
                lat: 520_000_000,
                lon: -2_000_000,
                tags: vec![("name", "foo")],
                meta: None,
            },
            TestNode {
                id: 3,
                lat: 530_000_000,
                lon: -3_000_000,
                tags: vec![],
                meta: None,
            },
        ],
        &[
            TestWay {
                id: 10,
                refs: vec![1, 2, 3],
                tags: vec![("highway", "residential")],
                meta: None,
            },
            TestWay {
                id: 11,
                refs: vec![2, 3],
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
}

fn write_nodes_blocks(path: &std::path::Path, blocks: &[usize]) {
    let header = block_builder::HeaderBuilder::new()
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
    let mut next_id: i64 = 1;
    for &count in blocks {
        for _ in 0..count {
            bb.add_node(
                next_id,
                500_000_000,
                100_000_000,
                std::iter::empty::<(&str, &str)>(),
                None,
            );
            next_id += 1;
        }
        if let Some(bytes) = bb.take().expect("take") {
            writer.write_primitive_block(bytes).expect("write block");
        }
    }
    writer.flush().expect("flush");
}

fn inspect_opts(show_id_ranges: bool, distrust_metadata: bool) -> pbfhogg::inspect::InspectOptions {
    pbfhogg::inspect::InspectOptions {
        show_blocks: false,
        show_id_ranges,
        show_locations: false,
        extended: false,
        distrust_metadata,
        direct_io: false,
    }
}

/// `inspect` is the tool you reach for when a file is suspect, and its
/// index-only fast path answers counts and ID ranges out of that same suspect
/// file's `indexdata` without decoding a single element. On a file whose index
/// lies, the report is a transcription of the lie. `--distrust-metadata` is
/// the way to make it measure instead.
#[test]
fn inspect_distrust_metadata_measures_instead_of_quoting_the_index() {
    let dir = crate::common::test_scratch();
    let honest = dir.path().join("honest.osm.pbf");
    let lying = dir.path().join("lying.osm.pbf");

    // Three nodes, two ways, one relation, written through the pipelined
    // writer so every blob carries indexdata.
    write_indexed_simple_pbf(&honest);

    // Honest file: both modes agree, which is the counterpart that keeps the
    // divergence below meaningful.
    let quoted = pbfhogg::inspect::inspect(
        &honest,
        &inspect_opts(false, false),
        &crate::common::test_host(),
    )
    .expect("inspect");
    let measured = pbfhogg::inspect::inspect(
        &honest,
        &inspect_opts(false, true),
        &crate::common::test_host(),
    )
    .expect("inspect");
    assert_eq!(quoted.to_json(None)["elements"]["nodes"], 3);
    assert_eq!(measured.to_json(None)["elements"]["nodes"], 3);
    // indexdata has no tag count: the fast path leaves it unmeasured (null),
    // the decode measures the fixture's one tagged node.
    assert!(quoted.to_json(None)["elements"]["tagged_nodes"].is_null());
    assert_eq!(measured.to_json(None)["elements"]["tagged_nodes"], 1);

    pbfhogg::degrade::degrade(
        &honest,
        crate::common::out(&lying),
        pbfhogg::degrade::DegradeFlags {
            corrupt_indexdata: true,
            ..Default::default()
        },
        &pbfhogg::write::WriteOptions::default(),
        &pbfhogg::HeaderOverrides::default(),
        &crate::common::test_host(),
    )
    .expect("degrade --corrupt-indexdata");

    let quoted = pbfhogg::inspect::inspect(
        &lying,
        &inspect_opts(false, false),
        &crate::common::test_host(),
    )
    .expect("inspect");
    assert_eq!(
        quoted.to_json(None)["elements"]["nodes"],
        1_000_003_u64,
        "the default fast path reports the file's own inflated claim as a measurement"
    );

    let measured = pbfhogg::inspect::inspect(
        &lying,
        &inspect_opts(false, true),
        &crate::common::test_host(),
    )
    .expect("inspect");
    let json = measured.to_json(None);
    assert_eq!(
        json["elements"]["nodes"], 3,
        "--distrust-metadata must decode and count, not read the index"
    );
    assert_eq!(json["elements"]["ways"], 2);
    assert_eq!(json["elements"]["relations"], 1);
}

/// A decoded file without tagged nodes reports a measured zero, a number,
/// distinct from the index-only walk's null.
#[test]
fn inspect_decoded_untagged_nodes_report_a_measured_zero() {
    let dir = crate::common::test_scratch();
    let input = dir.path().join("untagged.osm.pbf");
    write_nodes_blocks(&input, &[3]);
    let measured = pbfhogg::inspect::inspect(
        &input,
        &inspect_opts(false, true),
        &crate::common::test_host(),
    )
    .expect("inspect");
    assert_eq!(measured.to_json(None)["elements"]["tagged_nodes"], 0);
}

fn write_indexed_simple_pbf(path: &std::path::Path) {
    crate::common::write_indexed_pbf(
        path,
        &[
            TestNode {
                id: 1,
                lat: 510_000_000,
                lon: -1_000_000,
                tags: vec![],
                meta: None,
            },
            TestNode {
                id: 2,
                lat: 520_000_000,
                lon: -2_000_000,
                tags: vec![("name", "foo")],
                meta: None,
            },
            TestNode {
                id: 3,
                lat: 530_000_000,
                lon: -3_000_000,
                tags: vec![],
                meta: None,
            },
        ],
        &[
            TestWay {
                id: 10,
                refs: vec![1, 2, 3],
                tags: vec![("highway", "residential")],
                meta: None,
            },
            TestWay {
                id: 11,
                refs: vec![2, 3],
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
}

#[test]
fn inspect_json_base() {
    let dir = crate::common::test_scratch();
    let input = dir.path().join("generated.osm.pbf");
    write_simple_pbf(&input);

    let report = pbfhogg::inspect::inspect(
        &input,
        &pbfhogg::inspect::InspectOptions {
            show_blocks: false,
            show_id_ranges: false,
            show_locations: false,
            extended: false,
            distrust_metadata: false,
            direct_io: false,
        },
        &crate::common::test_host(),
    )
    .expect("inspect");
    let json = report.to_json(None);

    // Schema version
    assert_eq!(json["schema_version"], 5);

    // File metadata
    assert!(
        json["file"]
            .as_str()
            .expect("value")
            .contains("generated.osm.pbf")
    );
    assert!(json["file_size"].as_u64().expect("value") > 0);

    // Header
    assert!(!json["header"].is_null());
    assert!(json["header"]["required_features"].is_array());
    assert!(json["header"]["optional_features"].is_array());

    // Elements
    assert_eq!(json["elements"]["nodes"], 3);
    // indexdata carries no tag count, so the index-only walk publishes the
    // key as null (unmeasured), never as a measured zero; the fixture holds
    // one tagged node.
    assert!(json["elements"].get("tagged_nodes").is_some());
    assert!(json["elements"]["tagged_nodes"].is_null());
    assert_eq!(json["elements"]["ways"], 2);
    assert_eq!(json["elements"]["relations"], 1);
    assert_eq!(json["elements"]["total"], 6);

    // Indexed
    assert!(json["indexed"].is_boolean());

    // Blocks
    assert!(json["blocks"]["total"].as_u64().expect("value") > 0);

    // Ordering
    // generated.osm.pbf is canonical: one segment per kind, each listed whole.
    assert_eq!(json["ordering"]["standard"], true);
    assert_eq!(json["ordering"]["segment_count"], 3);
    let head = json["ordering"]["segments_head"]
        .as_array()
        .expect("segments_head");
    let kinds: Vec<&str> = head
        .iter()
        .map(|s| s["kind"].as_str().expect("kind"))
        .collect();
    assert_eq!(kinds, ["nodes", "ways", "relations"]);
    assert_eq!(head[0]["first_block"], 1);
    assert!(json["ordering"].get("sequence").is_none());

    // Optional fields should be null when not requested
    assert!(json["id_ranges"].is_null());
    assert!(json["blocks_detail"].is_null());
    assert!(json["locations"].is_null());
}

#[test]
fn inspect_json_with_id_ranges() {
    let dir = crate::common::test_scratch();
    let input = dir.path().join("generated.osm.pbf");
    write_simple_pbf(&input);

    let report = pbfhogg::inspect::inspect(
        &input,
        &pbfhogg::inspect::InspectOptions {
            show_blocks: false,
            show_id_ranges: true,
            show_locations: false,
            extended: false,
            distrust_metadata: false,
            direct_io: false,
        },
        &crate::common::test_host(),
    )
    .expect("inspect");
    let json = report.to_json(None);

    // id_ranges should be an object, not null
    assert!(!json["id_ranges"].is_null());

    let nodes = &json["id_ranges"]["nodes"];
    assert_eq!(nodes["min"], 1);
    assert_eq!(nodes["max"], 3);
    assert_eq!(nodes["count"], 3);
    // Three nodes in one indexed blob: the claimed range cannot say in what
    // order they come, so the index-only report leaves it undecided.
    assert!(nodes["monotonic"].is_null());

    let ways = &json["id_ranges"]["ways"];
    assert_eq!(ways["min"], 10);
    assert_eq!(ways["max"], 11);
    assert_eq!(ways["count"], 2);

    let rels = &json["id_ranges"]["relations"];
    assert_eq!(rels["min"], 100);
    assert_eq!(rels["max"], 100);
    assert_eq!(rels["count"], 1);
    // One relation claimed: its single ID is ordered by itself.
    assert_eq!(rels["monotonic"], true);

    // Decoded, the order inside each blob is seen.
    let decoded = pbfhogg::inspect::inspect(
        &input,
        &pbfhogg::inspect::InspectOptions {
            show_blocks: false,
            show_id_ranges: true,
            show_locations: false,
            extended: false,
            distrust_metadata: true,
            direct_io: false,
        },
        &crate::common::test_host(),
    )
    .expect("inspect")
    .to_json(None);
    for kind in ["nodes", "ways", "relations"] {
        assert_eq!(decoded["id_ranges"][kind]["monotonic"], true, "{kind}");
    }
}

#[test]
fn inspect_json_with_blocks() {
    let dir = crate::common::test_scratch();
    let input = dir.path().join("generated.osm.pbf");
    write_simple_pbf(&input);

    let report = pbfhogg::inspect::inspect(
        &input,
        &pbfhogg::inspect::InspectOptions {
            show_blocks: true,
            show_id_ranges: false,
            show_locations: false,
            extended: false,
            distrust_metadata: false,
            direct_io: false,
        },
        &crate::common::test_host(),
    )
    .expect("inspect");
    let json = report.to_json(Some(0));

    // blocks_detail should be an array, not null
    assert!(json["blocks_detail"].is_array());
    let detail = json["blocks_detail"].as_array().expect("value");
    assert!(!detail.is_empty());

    // Each block has the expected fields
    let first = &detail[0];
    assert!(first["number"].is_u64());
    assert!(first["type"].is_string());
    assert!(first["elements"].is_u64());
    assert!(first["compressed_bytes"].is_u64());
}

#[test]
fn inspect_json_blocks_limit_honored() {
    let dir = crate::common::test_scratch();
    let input = dir.path().join("generated.osm.pbf");
    write_simple_pbf(&input);

    let report = pbfhogg::inspect::inspect(
        &input,
        &pbfhogg::inspect::InspectOptions {
            show_blocks: true,
            show_id_ranges: false,
            show_locations: false,
            extended: false,
            distrust_metadata: false,
            direct_io: false,
        },
        &crate::common::test_host(),
    )
    .expect("inspect");

    let json_all = report.to_json(Some(0));
    let total = json_all["blocks_detail"].as_array().expect("value").len();

    // With limit=1, if total > 2, should get first 1 + last 1 = 2
    if total > 2 {
        let json_limited = report.to_json(Some(1));
        let limited = json_limited["blocks_detail"]
            .as_array()
            .expect("value")
            .len();
        assert_eq!(limited, 2);
    }
}

#[test]
fn inspect_json_combined_flags() {
    let dir = crate::common::test_scratch();
    let input = dir.path().join("generated.osm.pbf");
    write_simple_pbf(&input);

    let report = pbfhogg::inspect::inspect(
        &input,
        &pbfhogg::inspect::InspectOptions {
            show_blocks: true,
            show_id_ranges: true,
            show_locations: false,
            extended: false,
            distrust_metadata: false,
            direct_io: false,
        },
        &crate::common::test_host(),
    )
    .expect("inspect");
    let json = report.to_json(Some(0));

    // All optional fields should be present
    assert!(!json["id_ranges"].is_null());
    assert!(json["blocks_detail"].is_array());
    // locations still null (not requested)
    assert!(json["locations"].is_null());

    // Verify deterministic key set - all top-level keys present
    let obj = json.as_object().expect("value");
    for key in &[
        "schema_version",
        "file",
        "file_size",
        "header",
        "indexed",
        "blocks",
        "elements",
        "ordering",
        "id_ranges",
        "anomalies_only",
        "blocks_detail",
        "locations",
    ] {
        assert!(obj.contains_key(*key), "missing key: {key}");
    }
}

#[test]
fn inspect_json_blocks_anomalies_only() {
    let dir = crate::common::test_scratch();
    let input = dir.path().join("anomalies.osm.pbf");
    // Three node blocks with element counts [100, 100, 10].
    // Median=100, so the 10-element block is anomalously small (<50% of median).
    write_nodes_blocks(&input, &[100, 100, 10]);

    let report = pbfhogg::inspect::inspect(
        &input,
        &pbfhogg::inspect::InspectOptions {
            show_blocks: true,
            show_id_ranges: false,
            show_locations: false,
            extended: false,
            distrust_metadata: false,
            direct_io: false,
        },
        &crate::common::test_host(),
    )
    .expect("inspect");
    let json = report.to_json_filtered(Some(0), true);

    assert!(json["anomalies_only"].as_bool().expect("bool"));
    assert!(json["blocks_detail"].is_array());
    let detail = json["blocks_detail"].as_array().expect("value");
    assert_eq!(detail.len(), 1);
    assert_eq!(detail[0]["type"], "nodes");
    assert_eq!(detail[0]["elements"], 10);
    assert_eq!(detail[0]["anomaly"], "small");
}

#[test]
fn inspect_extended() {
    let dir = crate::common::test_scratch();
    let input = dir.path().join("generated.osm.pbf");
    write_simple_pbf(&input);

    // extended=true forces full decode and collects timestamps, bbox, metadata
    let report = pbfhogg::inspect::inspect(
        &input,
        &pbfhogg::inspect::InspectOptions {
            show_blocks: false,
            show_id_ranges: false,
            show_locations: false,
            extended: true,
            distrust_metadata: false,
            direct_io: false,
        },
        &crate::common::test_host(),
    )
    .expect("inspect");
    let json = report.to_json(None);

    // Extended automatically enables id_ranges
    assert!(!json["id_ranges"].is_null());

    // data section should be present
    assert!(!json["data"].is_null());
    assert!(json["data"]["objects_ordered"].is_boolean());
    // bbox should be present (we have nodes with coordinates)
    assert!(json["data"]["bbox"].is_array());
    // metadata section
    assert!(!json["metadata"].is_null());
    assert!(json["metadata"]["all_objects"]["version"].is_boolean());
    assert!(json["metadata"]["some_objects"]["version"].is_boolean());
}

/// The metadata census reports fields carrying a value, the way
/// `osmium fileinfo -e` does: a node written with version 1 and an empty
/// user, zero uid and zero changeset has a version and nothing else, so only
/// the way's values make "some" true, and JSON and `-g` agree.
#[test]
fn inspect_extended_metadata_counts_values() {
    use crate::common::TestMeta;
    let dir = crate::common::test_scratch();
    let input = dir.path().join("meta.osm.pbf");
    crate::common::write_test_pbf(
        &input,
        &[TestNode {
            id: 1,
            lat: 0,
            lon: 0,
            tags: vec![],
            meta: Some(TestMeta::default()),
        }],
        &[TestWay {
            id: 2,
            refs: vec![1],
            tags: vec![],
            meta: Some(TestMeta {
                timestamp: 1_700_000_000,
                changeset: 5,
                uid: 7,
                user: "erin",
                ..TestMeta::default()
            }),
        }],
        &[],
    );
    let mut opts = inspect_opts(false, false);
    opts.extended = true;
    let report =
        pbfhogg::inspect::inspect(&input, &opts, &crate::common::test_host()).expect("inspect");
    let json = report.to_json(None);
    for field in ["version", "timestamp", "changeset", "uid", "user"] {
        let all = field == "version";
        assert_eq!(json["metadata"]["all_objects"][field], all, "all {field}");
        assert_eq!(
            json["metadata"]["some_objects"][field], true,
            "some {field}"
        );
        let yes_no = |b: bool| Some(if b { "yes" } else { "no" }.to_string());
        assert_eq!(
            report.get_value(&format!("metadata.all_objects.{field}")),
            yes_no(all)
        );
        assert_eq!(
            report.get_value(&format!("metadata.some_objects.{field}")),
            yes_no(true)
        );
    }
}

#[test]
fn inspect_narrow_get_values_match_the_extended_report() {
    use pbfhogg::inspect::{inspect, inspect_get_lookup, inspect_with_get};

    let dir = crate::common::test_scratch();
    let input = dir.path().join("get-values.osm.pbf");
    crate::common::write_test_pbf(
        &input,
        &[TestNode {
            id: -1,
            lat: 123,
            lon: -456,
            tags: vec![("name", "test")],
            meta: Some(crate::common::TestMeta {
                timestamp: 1_700_000_000,
                changeset: 5,
                uid: 7,
                user: "erin",
                ..Default::default()
            }),
        }],
        &[TestWay {
            id: 2,
            refs: vec![-1],
            tags: vec![],
            meta: None,
        }],
        &[],
    );

    let host = crate::common::test_host();
    let opts = inspect_opts(false, false);
    let mut extended_opts = inspect_opts(false, false);
    extended_opts.extended = true;
    let extended = inspect(&input, &extended_opts, &host).expect("extended report");

    let compare = |key: &str| {
        let get = inspect_get_lookup(key);
        let narrow = inspect_with_get(&input, &opts, Some(get), &host).expect("get report");
        assert_eq!(narrow.get_value(key), extended.get_value(key), "{key}");
    };
    for key in [
        "indexed",
        "blocks.total",
        "elements.total",
        "data.objects_ordered",
        "data.has_negative_ids",
        "data.timestamp.first",
        "data.timestamp.last",
        "data.bbox",
        "data.count.nodes",
        "data.count.ways",
        "data.count.relations",
    ] {
        compare(key);
    }
    for scope in ["all_objects", "some_objects"] {
        for field in ["version", "timestamp", "changeset", "uid", "user"] {
            compare(&format!("metadata.{scope}.{field}"));
        }
    }
}

#[test]
fn inspect_get_value() {
    let dir = crate::common::test_scratch();
    let input = dir.path().join("generated.osm.pbf");
    write_simple_pbf(&input);

    let report = pbfhogg::inspect::inspect(
        &input,
        &pbfhogg::inspect::InspectOptions {
            show_blocks: false,
            show_id_ranges: false,
            show_locations: false,
            extended: true,
            distrust_metadata: false,
            direct_io: false,
        },
        &crate::common::test_host(),
    )
    .expect("inspect");

    // Basic keys
    assert_eq!(report.get_value("file.format"), Some("PBF".to_string()));
    assert_eq!(report.get_value("elements.total"), Some("6".to_string()));
    assert_eq!(report.get_value("elements.nodes"), Some("3".to_string()));
    assert_eq!(report.get_value("indexed"), Some("true".to_string()));

    // Extended keys
    assert!(report.get_value("data.objects_ordered").is_some());
    assert!(report.get_value("metadata.all_objects.version").is_some());

    // Unknown key
    assert!(report.get_value("nonexistent.key").is_none());
}

// ---------------------------------------------------------------------------
// Parallel classify parity for inspect::node_stats
// ---------------------------------------------------------------------------
//
// `node_stats` scans node blobs on the classify pool with a `jobs`
// override (jobs=0 -> auto, jobs>0 -> exact worker count). FOR windows
// close at every blob boundary, so the whole report, histograms
// included, is independent of which worker read which blob.

fn node_stats_at(
    input: &std::path::Path,
    jobs: usize,
) -> pbfhogg::inspect::node_stats::NodeStatsReport {
    pbfhogg::inspect::node_stats::node_stats(
        input,
        false,
        true,
        pbfhogg::Parallelism::from_jobs(jobs),
        &crate::common::test_host(),
    )
    .expect("node_stats")
}

fn assert_coord_stats_eq(
    a: &pbfhogg::inspect::node_stats::CoordStats,
    b: &pbfhogg::inspect::node_stats::CoordStats,
    what: &str,
) {
    assert_eq!(a.bucket_counts, b.bucket_counts, "{what} buckets");
    assert_eq!(a.total_blocks, b.total_blocks, "{what} blocks");
    assert_eq!(a.total_bits_weighted, b.total_bits_weighted, "{what} bits");
    assert_eq!(a.packed_bytes, b.packed_bytes, "{what} bytes");
}

fn node_at(id: i64, lat: i32, lon: i32) -> TestNode<'static> {
    TestNode {
        id,
        lat,
        lon,
        tags: vec![],
        meta: None,
    }
}

/// Two 64-node blobs, each constant, at latitudes 0 and 90 degrees: in
/// file order across the boundary they would make one 30-bit window, but
/// windows close per blob, so every worker count reports two zero-width
/// windows.
#[test]
fn node_stats_windows_close_at_blob_boundaries() {
    let dir = crate::common::test_scratch();
    let input = dir.path().join("input.osm.pbf");
    let nodes: Vec<_> = (1..=128)
        .map(|id| node_at(id, if id <= 64 { 0 } else { 900_000_000 }, 0))
        .collect();
    write_multi_block_test_pbf(&input, &nodes, &[], &[], 64);
    for jobs in [1, 2] {
        let r = node_stats_at(&input, jobs);
        for (stats, axis) in [(&r.lat_stats, "lat"), (&r.lon_stats, "lon")] {
            assert_eq!(stats.total_blocks, 2, "{axis} at -j {jobs}");
            assert_eq!(
                stats.bucket_counts,
                [2, 0, 0, 0, 0, 0],
                "{axis} at -j {jobs}"
            );
            assert_eq!(stats.total_bits_weighted, 0, "{axis} at -j {jobs}");
            assert_eq!(stats.packed_bytes, 8, "{axis} at -j {jobs}");
        }
    }
}

/// A partial window pays for the values it holds: 128 constant nodes then
/// a two-node tail with a latitude range of 16 (5 bits, 10 bits packed, 2
/// bytes) and a longitude range of 1 (1 bit, 2 bits packed, 1 byte).
#[test]
fn node_stats_packs_a_partial_window_by_its_length() {
    let dir = crate::common::test_scratch();
    let input = dir.path().join("input.osm.pbf");
    let mut nodes: Vec<_> = (1..=128).map(|id| node_at(id, 0, 0)).collect();
    nodes.push(node_at(129, 0, 0));
    nodes.push(node_at(130, 16, 1));
    write_multi_block_test_pbf(&input, &nodes, &[], &[], 8000);
    let r = node_stats_at(&input, 1);
    assert_eq!(r.lat_stats.total_blocks, 2);
    assert_eq!(r.lat_stats.total_bits_weighted, 5);
    assert_eq!(r.lat_stats.packed_bytes, 4 + (2 + 4));
    assert_eq!(r.lon_stats.total_bits_weighted, 1);
    assert_eq!(r.lon_stats.packed_bytes, 4 + (1 + 4));
}

#[test]
fn node_stats_parallel_classify_parity() {
    let dir = crate::common::test_scratch();
    let input = dir.path().join("input.osm.pbf");

    // 40 sequential nodes at block_size=10 -> 4 node blobs. No ways,
    // no relations (node_stats only looks at node blobs).
    let nodes = generate_nodes(40, 1);
    write_multi_block_test_pbf(&input, &nodes, &[], &[], 10);

    let seq = node_stats_at(&input, 1);
    let par = node_stats_at(&input, 4);

    // Raw totals must match exactly. These are simple sums /
    // min-reductions over blobs; if workers double-count or drop a
    // blob, these will diverge first.
    assert_eq!(seq.node_count, par.node_count, "node_count parity");
    assert_eq!(seq.min_lat, par.min_lat, "min_lat parity");
    assert_eq!(seq.max_lat, par.max_lat, "max_lat parity");
    assert_eq!(seq.min_lon, par.min_lon, "min_lon parity");
    assert_eq!(seq.max_lon, par.max_lon, "max_lon parity");
    assert_eq!(seq.node_count, 40, "sanity: all 40 nodes scanned");

    assert_coord_stats_eq(&seq.lat_stats, &par.lat_stats, "lat");
    assert_coord_stats_eq(&seq.lon_stats, &par.lon_stats, "lon");
    assert_eq!(seq.lat_stats.total_blocks, 4, "one partial window per blob");
}

#[test]
fn forced_node_stats_refuses_a_late_partial_index_after_workers_start() {
    use pbfhogg::{ByteOffset, ErrorKind, Parallelism};
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, Ordering};

    #[derive(Default)]
    struct AccumulateRan(AtomicBool);
    impl pbfhogg::debug::InstrumentSink for AccumulateRan {
        fn marker(&self, _: &str) {}

        fn counter(&self, name: &str, _: i64) {
            if name == "classify_unordered_dispatch_send_wait_ns" {
                self.0.store(true, Ordering::Relaxed);
            }
        }
    }

    let dir = crate::common::test_scratch();
    let input = dir.path().join("late-index.osm.pbf");
    let mut block = BlockBuilder::new();
    block.add_node(1, 0, 0, [], None);
    let block = block.take().expect("build node block").expect("node block");

    let mut writer = PbfWriter::new(Vec::new(), Compression::None);
    writer
        .write_header(&block_builder::HeaderBuilder::new().build().expect("header"))
        .expect("write header");
    let header = writer.into_inner().expect("header bytes");
    let first = header.len() as u64;
    let mut writer = PbfWriter::new(Vec::new(), Compression::None);
    writer
        .write_primitive_block_no_indexdata(block)
        .expect("unindexed node blob");
    let raw = writer.into_inner().expect("unindexed frame");
    let second = first + raw.len() as u64;
    let mut bytes = header;
    // The tail lies beyond both bounded queues, so discovering it requires
    // handing blobs to the pool or seeing that its receiver has gone away.
    for _ in 0..2_048 {
        bytes.extend_from_slice(&raw);
    }
    std::fs::write(&input, &bytes).expect("raw fixture");
    assert_eq!(node_stats_at(&input, 1).node_count, 2_048);

    let broken = crate::common::adversarial::mutate_blob_payload(&bytes, 2, |payload| {
        *payload = vec![0xff];
    });
    let run = |bytes: &[u8]| {
        std::fs::write(&input, bytes).expect("write fixture");
        let ran = Arc::new(AccumulateRan::default());
        let host = pbfhogg::host::Host {
            invocation: pbfhogg::host::Invocation::with_sink(Arc::clone(&ran) as Arc<_>),
            ..crate::common::test_host()
        };
        let Err(error) = pbfhogg::inspect::node_stats::node_stats(
            &input,
            false,
            true,
            Parallelism::from_jobs(1),
            &host,
        ) else {
            panic!("node stats accepted the malformed fixture");
        };
        assert!(ran.0.load(Ordering::Relaxed));
        error
    };
    assert_eq!(run(&broken).byte_offset(), Some(ByteOffset(second)));

    let mut writer = PbfWriter::new(broken, Compression::None);
    writer.write_primitive_block(block).expect("indexed tail");
    let mixed = writer.into_inner().expect("mixed fixture");
    let error = run(&mixed);
    assert!(matches!(
        error.kind(),
        ErrorKind::MissingIndexdata { partial: true, .. }
    ));
    assert_eq!(error.source_path(), Some(input.as_path()));
    assert_eq!(error.blob_index(), Some(1));
    assert_eq!(error.byte_offset(), Some(ByteOffset(first)));
}

/// Indexed `inspect --nodes` streams its node-claimed blobs to the pool too:
/// an unindexed tail found after the workers failed on an early payload is
/// still the refusal, located at the tail.
#[test]
fn indexed_node_stats_refuses_a_late_partial_index_after_workers_start() {
    use pbfhogg::{ByteOffset, ErrorKind, Parallelism};
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, Ordering};

    #[derive(Default)]
    struct AccumulateRan(AtomicBool);
    impl pbfhogg::debug::InstrumentSink for AccumulateRan {
        fn marker(&self, _: &str) {}

        fn counter(&self, name: &str, _: i64) {
            if name == "classify_unordered_dispatch_send_wait_ns" {
                self.0.store(true, Ordering::Relaxed);
            }
        }
    }

    let dir = crate::common::test_scratch();
    let input = dir.path().join("late-unindexed.osm.pbf");
    let mut block = BlockBuilder::new();
    block.add_node(1, 0, 0, [], None);
    let block = block.take().expect("build node block").expect("node block");

    let mut writer = PbfWriter::new(Vec::new(), Compression::None);
    writer
        .write_header(&block_builder::HeaderBuilder::new().build().expect("header"))
        .expect("write header");
    // The tail lies beyond both bounded queues.
    for _ in 0..2_048 {
        writer
            .write_primitive_block(block)
            .expect("indexed node blob");
    }
    let bytes = writer.into_inner().expect("indexed fixture");
    std::fs::write(&input, &bytes).expect("indexed fixture");
    assert_eq!(node_stats_at(&input, 1).node_count, 2_048);

    let broken = crate::common::adversarial::mutate_blob_payload(&bytes, 2, |payload| {
        *payload = vec![0xff];
    });
    let run = |bytes: &[u8]| {
        std::fs::write(&input, bytes).expect("write fixture");
        let ran = Arc::new(AccumulateRan::default());
        let host = pbfhogg::host::Host {
            invocation: pbfhogg::host::Invocation::with_sink(Arc::clone(&ran) as Arc<_>),
            ..crate::common::test_host()
        };
        let Err(error) = pbfhogg::inspect::node_stats::node_stats(
            &input,
            false,
            false,
            Parallelism::from_jobs(1),
            &host,
        ) else {
            panic!("node stats accepted the malformed fixture");
        };
        assert!(ran.0.load(Ordering::Relaxed));
        error
    };
    assert!(run(&broken).byte_offset().is_some());

    let tail = broken.len() as u64;
    let mut writer = PbfWriter::new(broken, Compression::None);
    writer
        .write_primitive_block_no_indexdata(block)
        .expect("unindexed tail");
    let error = run(&writer.into_inner().expect("mixed fixture"));
    assert!(matches!(
        error.kind(),
        ErrorKind::MissingIndexdata { partial: true, .. }
    ));
    assert_eq!(error.source_path(), Some(input.as_path()));
    assert_eq!(error.blob_index(), Some(2_049));
    assert_eq!(error.byte_offset(), Some(ByteOffset(tail)));
}

/// `inspect --nodes` schedules node blobs on the claim, so a way blob
/// claiming nodes is decoded and refused (its ways were skipped by kind
/// before: the lie is made visible, the node statistics are unchanged).
/// The honest file runs.
#[test]
fn node_stats_refuses_a_way_blob_claiming_nodes() {
    const WAY_BLOB: usize = 2; // header, nodes, ways
    let dir = crate::common::test_scratch();
    let honest = dir.path().join("honest.osm.pbf");
    crate::common::write_test_pbf_sorted(
        &honest,
        &generate_nodes(4, 1),
        &[TestWay {
            id: 10,
            refs: vec![1, 2],
            tags: vec![],
            meta: None,
        }],
        &[],
    );
    let run = |path: &std::path::Path| {
        pbfhogg::inspect::node_stats::node_stats(
            path,
            false,
            false,
            pbfhogg::Parallelism::from_jobs(1),
            &crate::common::test_host(),
        )
    };
    assert_eq!(run(&honest).expect("honest claims run").node_count, 4);

    let bytes = std::fs::read(&honest).expect("read the fixture");
    let lying =
        crate::common::adversarial::mutate_blob_header_indexdata(&bytes, WAY_BLOB, |index| {
            assert_eq!(index[1], 1, "frame {WAY_BLOB} is the way blob");
            index[1] = 0;
        });
    let forged = dir.path().join("forged.osm.pbf");
    std::fs::write(&forged, lying).expect("write the forged file");
    let Err(err) = run(&forged) else {
        panic!("a lying claim must be refused");
    };
    assert!(
        matches!(err.kind(), pbfhogg::ErrorKind::IndexdataMismatch { .. }),
        "{err:?}"
    );
    assert_eq!(
        err.kind_contradiction(),
        Some(pbfhogg::KindContradiction {
            claimed: pbfhogg::ElementKind::Node,
            found: pbfhogg::ElementKind::Way,
        })
    );
    assert_eq!(err.blob_index(), Some(WAY_BLOB as u64));
}

/// Regression: `show_element` never stops early on `idx.min_id > target_id`,
/// with or without a `Sort.Type_then_ID` header. A later same-kind blob can
/// have a smaller `min_id` than an earlier one: legitimately on an unsorted
/// file, and on a file whose sorted stamp is false. The stamp is believed
/// rather than checked, so stopping on it reported a present element absent.
///
/// Fixture layout (blobs out of order, exact indexdata), written once
/// without the stamp and once with it:
///   blob 0: nodes 100, 101 (min=100)
///   blob 1: nodes  50,  51 (min= 50, precedes blob 0)
/// Target: node 51, in the second blob.
#[test]
fn show_element_finds_target_in_later_lower_blob() {
    show_element_finds_target_in_later_lower_blob_with(false);
    show_element_finds_target_in_later_lower_blob_with(true);
}

fn show_element_finds_target_in_later_lower_blob_with(sorted_stamp: bool) {
    let dir = crate::common::test_scratch();
    let input = dir.path().join("out-of-order.osm.pbf");

    // Emit nodes in order 100, 101, 50, 51 with block_size=2, so the
    // writer produces two 2-node blobs in that order.
    let nodes = vec![
        TestNode {
            id: 100,
            lat: 0,
            lon: 0,
            tags: vec![],
            meta: None,
        },
        TestNode {
            id: 101,
            lat: 0,
            lon: 0,
            tags: vec![],
            meta: None,
        },
        TestNode {
            id: 50,
            lat: 0,
            lon: 0,
            tags: vec![],
            meta: None,
        },
        TestNode {
            id: 51,
            lat: 0,
            lon: 0,
            tags: vec![],
            meta: None,
        },
    ];
    crate::common::write_test_pbf_impl(&input, &nodes, &[], &[], sorted_stamp, Some(2));
    let sorted_read = pbfhogg::ElementReader::from_path(&input)
        .expect("open fixture")
        .header()
        .is_sorted();
    assert_eq!(sorted_read, sorted_stamp, "fixture header stamp");

    use pbfhogg::ElementKind;
    use pbfhogg::inspect::show_element_to;
    let mut out: Vec<u8> = Vec::new();
    let found = show_element_to(
        &input,
        ElementKind::Node,
        51,
        false,
        &mut out,
        &crate::common::test_host(),
    )
    .expect("show_element");
    assert!(
        found,
        "node 51 lives in the second blob; must be found (sorted stamp {sorted_stamp})"
    );
    let text = String::from_utf8(out).expect("utf8 output");
    assert!(text.starts_with("node/51\n"), "unexpected output: {text:?}");

    // Sanity: also find 100 (first blob).
    let mut out100: Vec<u8> = Vec::new();
    let found100 = show_element_to(
        &input,
        ElementKind::Node,
        100,
        false,
        &mut out100,
        &crate::common::test_host(),
    )
    .expect("show_element 100");
    assert!(found100, "node 100 is in the first blob");
    let text100 = String::from_utf8(out100).expect("utf8 output");
    assert!(
        text100.starts_with("node/100\n"),
        "unexpected output: {text100:?}"
    );

    // Miss path still works: id 999 doesn't exist anywhere.
    let mut out_miss: Vec<u8> = Vec::new();
    let miss = show_element_to(
        &input,
        ElementKind::Node,
        999,
        false,
        &mut out_miss,
        &crate::common::test_host(),
    )
    .expect("show miss");
    assert!(!miss, "node 999 shouldn't exist");
    assert!(out_miss.is_empty(), "a miss must write nothing");
}

/// A miss walks every frame, skipping the payloads indexdata rules out, so a
/// truncated last blob that cannot hold the target is still refused rather
/// than read past as a clean "not found". A hit in an earlier blob stops
/// before it.
#[test]
fn show_element_miss_refuses_a_truncated_skipped_blob() {
    let dir = crate::common::test_scratch();
    let input = dir.path().join("cut.osm.pbf");
    crate::common::write_test_pbf_impl(&input, &generate_nodes(6, 1), &[], &[], true, Some(2));
    let bytes = std::fs::read(&input).expect("read fixture");
    std::fs::write(&input, &bytes[..bytes.len() - 3]).expect("truncate fixture");

    use pbfhogg::ElementKind;
    use pbfhogg::inspect::show_element_to;
    let host = crate::common::test_host();
    let mut out: Vec<u8> = Vec::new();
    // Past every blob's range, so the truncated one is skipped, not decoded.
    let err = show_element_to(&input, ElementKind::Node, 1_000_000, false, &mut out, &host)
        .expect_err("a truncated frame on the walk is refused");
    assert!(out.is_empty(), "a refusal writes nothing");
    assert!(err.byte_offset().is_some(), "the refusal is located: {err}");

    let mut hit: Vec<u8> = Vec::new();
    let first_id = generate_nodes(6, 1)[0].id;
    let found = show_element_to(&input, ElementKind::Node, first_id, false, &mut hit, &host)
        .expect("a hit before the truncated blob");
    assert!(found);
}

/// The report's header lines print the file name and each header feature
/// as a quoted literal: a newline in a file name cannot forge a label line.
#[test]
fn report_header_quotes_file_name_and_features() {
    let dir = crate::common::test_scratch();
    let input = dir.path().join("x\nProgram:  forged.osm.pbf");
    crate::common::write_test_pbf_impl(&input, &generate_nodes(2, 1), &[], &[], true, None);

    let mut report = pbfhogg::inspect::inspect(
        &input,
        &pbfhogg::inspect::InspectOptions {
            show_blocks: false,
            show_id_ranges: false,
            show_locations: false,
            extended: false,
            distrust_metadata: false,
            direct_io: false,
        },
        &crate::common::test_host(),
    )
    .expect("inspect");
    let mut out: Vec<u8> = Vec::new();
    report.write_report(&mut out, None).expect("write_report");
    let text = String::from_utf8(out).expect("utf8 output");
    assert!(
        text.starts_with("File:     \"x\\nProgram:  forged.osm.pbf\" ("),
        "unexpected output: {text:?}"
    );
    assert!(
        !text.contains("\nProgram:  forged"),
        "forged line: {text:?}"
    );
    assert!(
        text.contains("\nFeatures: \"Sort.Type_then_ID\""),
        "unexpected output: {text:?}"
    );
    // `--get` stays the raw value: a scripting interface, not framed text.
    assert_eq!(
        report.get_value("file.name").as_deref(),
        Some("x\nProgram:  forged.osm.pbf")
    );
}

/// `--show` prints every key, value, user and role as a quoted, escaped
/// literal, so a newline, tab or quote in string-table text cannot split a
/// line or forge another one.
#[test]
fn show_element_quotes_and_escapes_text() {
    use crate::common::{TestMember, TestMeta};
    use pbfhogg::ElementKind;
    use pbfhogg::MemberId;
    use pbfhogg::inspect::show_element_to;

    let dir = crate::common::test_scratch();
    let input = dir.path().join("text.osm.pbf");
    let meta = TestMeta {
        user: "a\nuser: forged",
        ..TestMeta::default()
    };
    crate::common::write_test_pbf(
        &input,
        &[TestNode {
            id: 1,
            lat: 0,
            lon: 0,
            tags: vec![("k\t=", "v\n  refs: (9 nodes)\u{202e}\"\\")],
            meta: Some(meta),
        }],
        &[],
        &[TestRelation {
            id: 7,
            members: vec![
                TestMember {
                    id: MemberId::Way(5),
                    role: "in) \nner",
                },
                TestMember {
                    id: MemberId::Node(1),
                    role: "",
                },
            ],
            tags: vec![("type", "multipolygon")],
            meta: Some(meta),
        }],
    );

    let show = |kind, id| {
        let mut out: Vec<u8> = Vec::new();
        let found = show_element_to(
            &input,
            kind,
            id,
            false,
            &mut out,
            &crate::common::test_host(),
        )
        .expect("show_element");
        assert!(found);
        String::from_utf8(out).expect("utf8 output")
    };

    let node = show(ElementKind::Node, 1);
    assert!(
        node.contains("\n  user: \"a\\nuser: forged\"\n"),
        "unexpected output: {node:?}"
    );
    assert!(
        node.contains("\n    \"k\\t=\"=\"v\\n  refs: (9 nodes)\\u202e\\\"\\\\\"\n"),
        "unexpected output: {node:?}"
    );
    assert!(!node.contains("\n  refs:"), "forged line: {node:?}");

    let rel = show(ElementKind::Relation, 7);
    assert!(
        rel.contains("\n    way/5 \"in) \\nner\"\n    node/1 \"\"\n"),
        "unexpected output: {rel:?}"
    );
    assert!(
        rel.contains("\n    \"type\"=\"multipolygon\"\n"),
        "unexpected output: {rel:?}"
    );
}

/// Present zero metadata, an empty user and `visible=false` all print; an
/// element without metadata prints no metadata line at all.
#[test]
fn show_element_prints_present_zeros_and_visibility() {
    use crate::common::{TestMeta, TestWay};
    use pbfhogg::ElementKind;
    use pbfhogg::inspect::show_element_to;

    let dir = crate::common::test_scratch();
    let input = dir.path().join("meta.osm.pbf");
    let deleted = TestMeta {
        visible: false,
        ..TestMeta::default()
    };
    crate::common::write_test_pbf(
        &input,
        &[
            TestNode {
                id: 1,
                lat: 0,
                lon: 0,
                tags: vec![],
                meta: Some(deleted),
            },
            TestNode {
                id: 2,
                lat: 0,
                lon: 0,
                tags: vec![],
                meta: None,
            },
        ],
        &[TestWay {
            id: 3,
            refs: vec![1, 2],
            tags: vec![],
            meta: Some(deleted),
        }],
        &[],
    );

    let show = |kind, id| {
        let mut out: Vec<u8> = Vec::new();
        let found = show_element_to(
            &input,
            kind,
            id,
            false,
            &mut out,
            &crate::common::test_host(),
        )
        .expect("show_element");
        assert!(found);
        String::from_utf8(out).expect("utf8 output")
    };

    let meta =
        "  version: 1\n  timestamp: 0\n  changeset: 0\n  uid: 0\n  user: \"\"\n  visible: false\n";
    let node = show(ElementKind::Node, 1);
    assert_eq!(
        node,
        format!("node/1\n  lat: 0.0000000\n  lon: 0.0000000\n{meta}")
    );
    let way = show(ElementKind::Way, 3);
    assert!(
        way.starts_with(&format!("way/3\n{meta}")),
        "unexpected output: {way:?}"
    );
    let bare = show(ElementKind::Node, 2);
    assert_eq!(bare, "node/2\n  lat: 0.0000000\n  lon: 0.0000000\n");
}

/// A timestamp whose scaling to milliseconds overflows `i64` prints the
/// `<invalid>` marker, dense and plain alike. Wrapped, 2^61 seconds at the
/// default granularity is 0 ms and printed `timestamp: 0`, a false epoch.
#[test]
fn show_element_marks_a_timestamp_whose_scaling_overflows() {
    use crate::common::{TestMeta, TestWay};
    use pbfhogg::ElementKind;
    use pbfhogg::inspect::show_element_to;

    let dir = crate::common::test_scratch();
    let input = dir.path().join("overflow.osm.pbf");
    let far = TestMeta {
        timestamp: 1 << 61,
        ..TestMeta::default()
    };
    crate::common::write_test_pbf(
        &input,
        &[TestNode {
            id: 1,
            lat: 0,
            lon: 0,
            tags: vec![],
            meta: Some(far),
        }],
        &[TestWay {
            id: 3,
            refs: vec![1],
            tags: vec![],
            meta: Some(far),
        }],
        &[],
    );
    for (kind, id) in [(ElementKind::Node, 1), (ElementKind::Way, 3)] {
        let mut out: Vec<u8> = Vec::new();
        let found = show_element_to(
            &input,
            kind,
            id,
            false,
            &mut out,
            &crate::common::test_host(),
        )
        .expect("show_element");
        assert!(found);
        let text = String::from_utf8(out).expect("utf8 output");
        assert!(
            text.contains("\n  timestamp: <invalid>\n"),
            "unexpected output: {text:?}"
        );
    }
}

/// One raw frame: length prefix, a `BlobHeader` naming `blob_type` and
/// declaring the body's size, then `body` verbatim.
fn raw_frame(blob_type: &str, body: &[u8]) -> Vec<u8> {
    assert!(
        blob_type.len() < 128 && body.len() < 128,
        "single-byte varints only"
    );
    let mut header = vec![0x0a, u8::try_from(blob_type.len()).expect("len")];
    header.extend_from_slice(blob_type.as_bytes());
    header.extend_from_slice(&[0x18, u8::try_from(body.len()).expect("len")]);
    let mut frame = u32::try_from(header.len())
        .expect("len")
        .to_be_bytes()
        .to_vec();
    frame.extend_from_slice(&header);
    frame.extend_from_slice(body);
    frame
}

fn full_decode_opts(extended: bool) -> pbfhogg::inspect::InspectOptions {
    pbfhogg::inspect::InspectOptions {
        show_blocks: true,
        show_id_ranges: true,
        show_locations: false,
        extended,
        distrust_metadata: true,
        direct_io: false,
    }
}

/// The length of a PBF's first frame, read from its `BlobHeader`'s
/// datasize field.
fn first_frame_len(bytes: &[u8]) -> usize {
    let header_len = u32::from_be_bytes(bytes[..4].try_into().expect("prefix")) as usize;
    let header = &bytes[4..4 + header_len];
    let mut pos = 0;
    let mut datasize = None;
    while pos < header.len() {
        let tag = header[pos];
        pos += 1;
        let mut value = 0usize;
        let mut shift = 0;
        loop {
            let b = header[pos];
            pos += 1;
            value |= usize::from(b & 0x7f) << shift;
            shift += 7;
            if b & 0x80 == 0 {
                break;
            }
        }
        match tag & 7 {
            0 if tag >> 3 == 3 => datasize = Some(value),
            0 => {}
            2 => pos += value,
            other => panic!("unexpected wire type {other}"),
        }
    }
    4 + header_len + datasize.expect("datasize")
}

/// The full-decode scan describes the file as it is: an unknown frame is
/// skipped opaque, so a body that is not a `Blob` message does not fail it.
#[test]
fn full_decode_skips_an_unknown_frame_without_parsing_its_body() {
    let dir = crate::common::test_scratch();
    let clean = dir.path().join("clean.osm.pbf");
    write_simple_pbf(&clean);
    let bytes = std::fs::read(&clean).expect("read");
    let split = first_frame_len(&bytes);
    let mut spliced = bytes[..split].to_vec();
    spliced.extend(raw_frame("x-vendor", &[0xff, 0xff, 0xff, 0xff]));
    spliced.extend_from_slice(&bytes[split..]);
    let input = dir.path().join("spliced.osm.pbf");
    std::fs::write(&input, spliced).expect("write");

    for extended in [false, true] {
        let json = pbfhogg::inspect::inspect(
            &input,
            &full_decode_opts(extended),
            &crate::common::test_host(),
        )
        .expect("inspect")
        .to_json(None);
        assert_eq!(json["elements"]["nodes"], 3, "extended {extended}");
        assert_eq!(json["elements"]["ways"], 2);
        assert_eq!(json["elements"]["relations"], 1);
    }
}

/// A file opening with a data frame is header-less, whatever that frame's
/// body holds: the type is judged before the body is parsed or decoded.
#[test]
fn full_decode_refuses_a_corrupt_leading_data_frame_as_header_less() {
    let dir = crate::common::test_scratch();
    let input = dir.path().join("headless.osm.pbf");
    std::fs::write(&input, raw_frame("OSMData", &[0xff, 0xff, 0xff])).expect("write");
    for extended in [false, true] {
        let Err(err) = pbfhogg::inspect::inspect(
            &input,
            &full_decode_opts(extended),
            &crate::common::test_host(),
        ) else {
            panic!("extended {extended}: a header-less file was described");
        };
        assert!(
            matches!(err.kind(), pbfhogg::ErrorKind::MissingHeader),
            "extended {extended}: {err}"
        );
    }
}

/// A raw projection still checks the Blob's declared decompressed length.
#[test]
fn inspect_extended_checks_raw_size_before_projecting() {
    let dir = crate::common::test_scratch();
    let clean = dir.path().join("clean.osm.pbf");
    write_simple_pbf(&clean);
    let bytes = std::fs::read(clean).expect("read");
    let header = &bytes[..first_frame_len(&bytes)];
    let input = dir.path().join("raw.osm.pbf");
    let opts = full_decode_opts(true);
    let host = crate::common::test_host();
    for declared in [4, 3] {
        // The raw block has only a string table with an empty first entry.
        let body = [0x0a, 4, 0x0a, 2, 0x0a, 0, 0x10, declared];
        let mut file = header.to_vec();
        file.extend(raw_frame("OSMData", &body));
        std::fs::write(&input, file).expect("write");
        let result = pbfhogg::inspect::inspect(&input, &opts, &host);
        if declared == 4 {
            result.expect("correct raw_size");
        } else {
            let Err(err) = result else {
                panic!("wrong raw_size was accepted");
            };
            assert!(err.to_string().contains("Blob raw_size disagrees"), "{err}");
        }
    }
}

/// Node blocks with the given IDs, one block per slice.
fn write_node_id_blocks(path: &std::path::Path, blocks: &[&[i64]]) {
    let header = block_builder::HeaderBuilder::new()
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
    for ids in blocks {
        for &id in *ids {
            bb.add_node(id, 1_000, 2_000, std::iter::empty::<(&str, &str)>(), None);
        }
        if let Some(bytes) = bb.take().expect("take") {
            writer.write_primitive_block(bytes).expect("write block");
        }
    }
    writer.flush().expect("flush");
}

/// Blobs summarized apart and folded in order give the serial answer: ID
/// order is judged across blob boundaries (a repeated ID at a boundary
/// breaks it), and blocks are numbered in file order.
#[test]
fn full_decode_judges_id_order_across_blob_boundaries() {
    let dir = crate::common::test_scratch();
    let cases: [(&[&[i64]], bool); 4] = [
        (&[&[1, 2], &[3, 4], &[5]], true),
        (&[&[1, 2], &[2, 3]], false),
        (&[&[1, 5], &[3, 9]], false),
        (&[&[2, 1], &[3]], false),
    ];
    for (i, (blocks, ordered)) in cases.iter().enumerate() {
        let input = dir.path().join(format!("case{i}.osm.pbf"));
        write_node_id_blocks(&input, blocks);
        let json =
            pbfhogg::inspect::inspect(&input, &full_decode_opts(true), &crate::common::test_host())
                .expect("inspect")
                .to_json(Some(0));
        let count: usize = blocks.iter().map(|b| b.len()).sum();
        assert_eq!(json["elements"]["nodes"], count, "case {i}");
        assert_eq!(
            json["data"]["objects_ordered"], *ordered,
            "case {i}: {json}"
        );
        let detail = json["blocks_detail"].as_array().expect("detail");
        assert_eq!(detail.len(), blocks.len(), "case {i}");
        for (n, block) in detail.iter().enumerate() {
            assert_eq!(block["number"], n + 1, "case {i}");
            assert_eq!(block["elements"], blocks[n].len(), "case {i}");
        }
    }
}

#[test]
fn inspect_empty_payload_is_visible_but_neutral_to_ordering() {
    let dir = crate::common::test_scratch();
    let path = dir.path().join("empty-block.osm.pbf");
    let header = block_builder::HeaderBuilder::new().build().expect("header");
    let mut writer = PbfWriter::to_path(
        &path,
        Compression::default(),
        &header,
        crate::common::test_executor(),
    )
    .expect("writer");
    // A string table with its required empty entry, and no primitive groups.
    writer
        .write_primitive_block_no_indexdata(&[0x0a, 2, 0x0a, 0])
        .expect("empty block");
    writer.flush().expect("flush");
    for mode in 0..3 {
        let mut opts = inspect_opts(true, mode == 0);
        opts.extended = mode == 1;
        opts.show_locations = mode == 2;
        opts.show_blocks = true;
        let report =
            pbfhogg::inspect::inspect(&path, &opts, &crate::common::test_host()).expect("inspect");
        let json = report.to_json_filtered(Some(0), true);
        assert_eq!(json["blocks"]["total"], 1);
        assert_eq!(json["blocks"]["empty"]["count"], 1);
        assert_eq!(json["blocks"]["mixed"]["count"], 0);
        assert_eq!(json["ordering"]["standard"], true);
        assert_eq!(json["ordering"]["segment_count"], 0);
        assert_eq!(json["blocks_detail"][0]["type"], "empty");
        assert_eq!(json["blocks_detail"][0]["anomaly"], "empty");
        if opts.extended {
            assert_eq!(json["data"]["objects_ordered"], true);
        }
    }
}
