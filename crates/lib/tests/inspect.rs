use crate::common::{TestNode, TestRelation, TestWay, generate_nodes, write_multi_block_test_pbf};
use pbfhogg::Compression;
use pbfhogg::write::{BlockBuilder, PbfWriter};

/// The value of an `inspect --get` key.
fn get(
    path: &std::path::Path,
    key: &str,
    request: &pbfhogg::inspect::InspectRequest,
) -> pbfhogg::Result<Option<String>> {
    let key = pbfhogg::inspect::InspectGetKey::parse(key).expect("a key that exists");
    pbfhogg::inspect::inspect_get(path, key, request, &crate::common::test_host())
        .map(|found| found.text)
}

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
    let header = pbfhogg::write::HeaderBuilder::new()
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

fn inspect_opts(id_ranges: bool, distrust_blob_indexes: bool) -> pbfhogg::inspect::InspectRequest {
    pbfhogg::inspect::InspectRequest {
        id_ranges,
        distrust_blob_indexes,
        ..Default::default()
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
    let quoted = pbfhogg::inspect::inspect_report(
        &honest,
        &inspect_opts(false, false),
        &crate::common::test_host(),
    )
    .expect("inspect");
    let measured = pbfhogg::inspect::inspect_report(
        &honest,
        &inspect_opts(false, true),
        &crate::common::test_host(),
    )
    .expect("inspect");
    assert_eq!(quoted.to_json()["elements"]["nodes"], 3);
    assert_eq!(measured.to_json()["elements"]["nodes"], 3);
    // indexdata has no tag count: the fast path leaves it unmeasured (null),
    // the decode measures the fixture's one tagged node.
    assert!(quoted.to_json()["elements"]["tagged_nodes"].is_null());
    assert_eq!(measured.to_json()["elements"]["tagged_nodes"], 1);

    // The node blob, frame 1 after the header, claims a million nodes more
    // than its three; its ID range stays true.
    let bytes = std::fs::read(&honest).expect("read the honest file");
    let forged =
        crate::common::adversarial::forge_indexdata_range(&bytes, 1, 1, 3, Some(1_000_003));
    std::fs::write(&lying, forged).expect("write the lying file");

    let quoted = pbfhogg::inspect::inspect_report(
        &lying,
        &inspect_opts(false, false),
        &crate::common::test_host(),
    )
    .expect("inspect");
    assert_eq!(
        quoted.to_json()["elements"]["nodes"],
        1_000_003_u64,
        "the default fast path reports the file's own inflated claim as a measurement"
    );

    let measured = pbfhogg::inspect::inspect_report(
        &lying,
        &inspect_opts(false, true),
        &crate::common::test_host(),
    )
    .expect("inspect");
    let json = measured.to_json();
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
    let measured = pbfhogg::inspect::inspect_report(
        &input,
        &inspect_opts(false, true),
        &crate::common::test_host(),
    )
    .expect("inspect");
    assert_eq!(measured.to_json()["elements"]["tagged_nodes"], 0);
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

    let report = pbfhogg::inspect::inspect_report(
        &input,
        &pbfhogg::inspect::InspectRequest::default(),
        &crate::common::test_host(),
    )
    .expect("inspect");
    let json = report.to_json();

    // Schema version
    assert_eq!(json["schema_version"], 6);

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
    // The header is blob 0.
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

    // Optional fields are there, and null when not requested
    let keys = json.as_object().expect("an object");
    for key in ["id_ranges", "blocks_detail", "locations"] {
        assert!(keys.contains_key(key), "{key}");
    }
    assert!(!keys.contains_key("data") && !keys.contains_key("metadata"));
    assert!(json["id_ranges"].is_null());
    assert!(json["blocks_detail"].is_null());
    assert!(json["locations"].is_null());
}

#[test]
fn inspect_json_with_id_ranges() {
    let dir = crate::common::test_scratch();
    let input = dir.path().join("generated.osm.pbf");
    write_simple_pbf(&input);

    let report = pbfhogg::inspect::inspect_report(
        &input,
        &pbfhogg::inspect::InspectRequest {
            id_ranges: true,
            ..Default::default()
        },
        &crate::common::test_host(),
    )
    .expect("inspect");
    let json = report.to_json();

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
    let decoded = pbfhogg::inspect::inspect_report(
        &input,
        &pbfhogg::inspect::InspectRequest {
            id_ranges: true,
            distrust_blob_indexes: true,
            ..Default::default()
        },
        &crate::common::test_host(),
    )
    .expect("inspect")
    .to_json();
    for kind in ["nodes", "ways", "relations"] {
        assert_eq!(decoded["id_ranges"][kind]["monotonic"], true, "{kind}");
    }
}

#[test]
fn inspect_json_with_blocks() {
    let dir = crate::common::test_scratch();
    let input = dir.path().join("generated.osm.pbf");
    write_simple_pbf(&input);

    let report = pbfhogg::inspect::inspect_report(
        &input,
        &pbfhogg::inspect::InspectRequest {
            blocks: Some(pbfhogg::inspect::BlockDetail::All),
            ..Default::default()
        },
        &crate::common::test_host(),
    )
    .expect("inspect");
    let json = report.to_json();

    // blocks_detail should be an array, not null
    assert!(json["blocks_detail"].is_array());
    let detail = json["blocks_detail"].as_array().expect("value");
    assert!(!detail.is_empty());

    // Each block has the expected fields, and the two sizes are the ones that
    // their names say: a frame is the length, the header and the body.
    let bytes = std::fs::read(&input).expect("read");
    let frames = crate::common::adversarial::locate_blobs(&bytes);
    assert_eq!(detail.len() + 1, frames.len(), "the header is not listed");
    let mut text = Vec::new();
    report.write_report(&mut text).expect("write to memory");
    let text = String::from_utf8(text).expect("utf8");
    assert!(!json.to_string().contains("compressed_bytes"));
    assert!(
        text.lines().any(|line| line
            .split_whitespace()
            .eq(["Block", "Type", "Elements", "Body"])),
        "{text}"
    );
    for (row, frame) in detail.iter().zip(&frames[1..]) {
        assert!(row["number"].is_u64());
        assert!(row["elements"].is_u64());
        let whole = frame.blob_end - frame.frame_start;
        let header = u32::from_be_bytes(
            bytes[frame.frame_start..][..4]
                .try_into()
                .expect("four bytes"),
        ) as usize;
        let body = whole - 4 - header;
        assert_eq!(row["body_bytes"], body, "{row}");
        // One blob for each kind.
        let kind = row["type"].as_str().expect("a kind");
        assert_eq!(json["blocks"][kind]["frame_bytes"], whole, "{kind}");
        assert!(text.contains(&format!("({whole} B in the file)")), "{text}");
        assert!(
            text.contains(&format!("body bytes/block: {body} B\n")),
            "{text}"
        );
    }
}

#[test]
fn inspect_json_blocks_limit_honored() {
    let dir = crate::common::test_scratch();
    let input = dir.path().join("generated.osm.pbf");
    write_simple_pbf(&input);

    let report = pbfhogg::inspect::inspect_report(
        &input,
        &pbfhogg::inspect::InspectRequest {
            blocks: Some(pbfhogg::inspect::BlockDetail::All),
            ..Default::default()
        },
        &crate::common::test_host(),
    )
    .expect("inspect");

    let json_all = report.to_json();
    let total = json_all["blocks_detail"].as_array().expect("value").len();

    assert_eq!(total, 3, "one blob for each kind");

    // One from each end.
    let request = pbfhogg::inspect::InspectRequest {
        blocks: Some(pbfhogg::inspect::BlockDetail::Ends(
            std::num::NonZeroUsize::MIN,
        )),
        ..Default::default()
    };
    let limited = pbfhogg::inspect::inspect_report(&input, &request, &crate::common::test_host())
        .expect("inspect")
        .to_json();
    let detail = limited["blocks_detail"].as_array().expect("value");
    assert_eq!(detail.len(), 2);
    assert_eq!(
        (&detail[0]["type"], &detail[1]["type"]),
        (&"nodes".into(), &"relations".into())
    );
}

#[test]
fn inspect_json_combined_flags() {
    let dir = crate::common::test_scratch();
    let input = dir.path().join("generated.osm.pbf");
    write_simple_pbf(&input);

    let report = pbfhogg::inspect::inspect_report(
        &input,
        &pbfhogg::inspect::InspectRequest {
            blocks: Some(pbfhogg::inspect::BlockDetail::All),
            id_ranges: true,
            ..Default::default()
        },
        &crate::common::test_host(),
    )
    .expect("inspect");
    let json = report.to_json();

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

    let report = pbfhogg::inspect::inspect_report(
        &input,
        &pbfhogg::inspect::InspectRequest {
            blocks: Some(pbfhogg::inspect::BlockDetail::Anomalies),
            ..Default::default()
        },
        &crate::common::test_host(),
    )
    .expect("inspect");
    let json = report.to_json();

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
    let report = pbfhogg::inspect::inspect_report(
        &input,
        &pbfhogg::inspect::InspectRequest {
            extended: true,
            ..Default::default()
        },
        &crate::common::test_host(),
    )
    .expect("inspect");
    let json = report.to_json();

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
    let report = pbfhogg::inspect::inspect_report(&input, &opts, &crate::common::test_host())
        .expect("inspect");
    let json = report.to_json();
    for field in ["version", "timestamp", "changeset", "uid", "user"] {
        let all = field == "version";
        assert_eq!(json["metadata"]["all_objects"][field], all, "all {field}");
        assert_eq!(
            json["metadata"]["some_objects"][field], true,
            "some {field}"
        );
        let yes_no = |b: bool| Some(if b { "yes" } else { "no" }.to_string());
        assert_eq!(
            get(&input, &format!("metadata.all_objects.{field}"), &opts).expect("get"),
            yes_no(all)
        );
        assert_eq!(
            get(&input, &format!("metadata.some_objects.{field}"), &opts).expect("get"),
            yes_no(true)
        );
    }
}

#[test]
fn inspect_narrow_get_values_match_the_extended_report() {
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

    let opts = inspect_opts(false, false);
    let mut extended_opts = inspect_opts(false, false);
    extended_opts.extended = true;

    let compare = |key: &str| {
        assert_eq!(
            get(&input, key, &opts).expect("narrow"),
            get(&input, key, &extended_opts).expect("extended"),
            "{key}"
        );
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

    let mut request = inspect_opts(false, false);
    for extended in [false, true] {
        request.extended = extended;
        let value = |key| get(&input, key, &request).expect("inspect");
        assert_eq!(value("file.name").as_deref(), Some("generated.osm.pbf"));
        assert_eq!(value("file.format").as_deref(), Some("PBF"));
        assert_eq!(value("elements.total").as_deref(), Some("6"));
        assert_eq!(value("elements.nodes").as_deref(), Some("3"));
        assert_eq!(value("indexed").as_deref(), Some("true"));
        assert_eq!(value("data.objects_ordered").as_deref(), Some("yes"));
        // No node has metadata: no timestamp, which is not a missing value.
        assert_eq!(value("data.timestamp.first").as_deref(), Some(""));
        assert_eq!(value("metadata.all_objects.version").as_deref(), Some("no"));
        // The header has no box, so there is no value.
        assert_eq!(value("header.bbox"), None);
    }

    assert!(pbfhogg::inspect::InspectGetKey::parse("nonexistent.key").is_none());
}

// ---------------------------------------------------------------------------
// inspect::summarize and inspect::summarize_blob_indexes
// ---------------------------------------------------------------------------

use pbfhogg::inspect::{
    BlobIndexSummary, BlobRunKind, FileSummary, SummarizeBlobIndexesOptions, SummarizeOptions,
};

fn summarize_all(input: &std::path::Path) -> FileSummary {
    let options = SummarizeOptions {
        list_blobs: true,
        ids: true,
        metadata: true,
        node_bounds: true,
        way_locations: true,
        ..Default::default()
    };
    pbfhogg::inspect::summarize(input, &options, &crate::common::test_host()).expect("summarize")
}

fn summarize_claims(input: &std::path::Path) -> pbfhogg::Result<Option<BlobIndexSummary>> {
    let options = SummarizeBlobIndexesOptions { list_blobs: true };
    pbfhogg::inspect::summarize_blob_indexes(input, &options, &crate::common::test_host())
}

/// The decode counts the elements, the walk adds up what the blobs claim. On an
/// honest file they agree, and only the decode knows what claims cannot say.
#[test]
fn both_summaries_of_an_honest_file_agree() {
    let dir = crate::common::test_scratch();
    let input = dir.path().join("in.osm.pbf");
    write_indexed_simple_pbf(&input);
    let counted = summarize_all(&input);
    let claims = summarize_claims(&input)
        .expect("walk")
        .expect("every blob has indexdata");

    assert_eq!((counted.nodes, counted.ways, counted.relations), (3, 2, 1));
    assert_eq!((counted.tagged_nodes, counted.elements()), (1, 6));
    assert_eq!((counted.blobs(), counted.indexed_blobs), (3, 3));
    assert_eq!(claims.nodes.elements_claimed, 3);
    assert_eq!(claims.ways.elements_claimed, 2);
    assert_eq!(claims.relations.elements_claimed, 1);
    assert_eq!((claims.elements_claimed(), claims.blobs()), (6, 3));
    assert_eq!(claims.file_size, counted.file_size);

    assert_eq!(claims.order_claimed, counted.blob_order);
    assert!(counted.blob_order.is_standard());
    let runs: Vec<_> = counted
        .blob_order
        .first_runs
        .iter()
        .map(|run| (run.kind, run.first_blob, run.last_blob))
        .collect();
    assert_eq!(
        runs,
        [
            (BlobRunKind::Nodes, 1, 1),
            (BlobRunKind::Ways, 2, 2),
            (BlobRunKind::Relations, 3, 3),
        ]
    );

    let ids = counted.ids.expect("asked for");
    let nodes = ids.nodes.expect("there are nodes");
    assert_eq!(
        (nodes.min, nodes.max, nodes.strictly_ascending),
        (1, 3, true)
    );
    assert!(ids.in_canonical_order && !ids.has_negative());
    let claimed = claims.nodes.ids_claimed.expect("nodes are claimed");
    assert_eq!((claimed.min, claimed.max), (1, 3));
    assert_eq!(claimed.strictly_ascending, None, "three IDs in one blob");

    let bounds = counted.node_bounds.expect("there are nodes");
    assert_eq!(
        (bounds.min_lat_nano, bounds.max_lat_nano),
        (51_000_000_000, 53_000_000_000)
    );
    assert_eq!(
        (bounds.min_lon_nano, bounds.max_lon_nano),
        (-300_000_000, -100_000_000)
    );
    let metadata = counted.metadata.expect("asked for");
    assert_eq!((metadata.with_version, metadata.timestamps), (0, None));
    // Neither way carries locations.
    let locations = counted.locations_per_way.expect("asked for");
    assert_eq!(locations.into_iter().collect::<Vec<_>>(), [(0, 2)]);

    let blobs = counted.blob_list.expect("asked for");
    let entries = claims.blob_list.expect("asked for");
    assert_eq!((blobs.len(), entries.len()), (3, 3));
    for (blob, entry) in blobs.iter().zip(&entries) {
        assert_eq!(blob.number, entry.number);
        assert_eq!(blob.kinds.single(), Some(entry.kind_claimed));
        assert_eq!(blob.elements, entry.elements_claimed);
        assert_eq!(blob.frame_bytes, entry.frame_bytes);
        assert_eq!(blob.body_bytes, entry.body_bytes);
        assert!(blob.indexed && blob.body_bytes < blob.frame_bytes);
    }
}

/// By default only the counts are there.
#[test]
fn summarize_gives_only_what_it_was_asked_for() {
    let dir = crate::common::test_scratch();
    let input = dir.path().join("in.osm.pbf");
    write_indexed_simple_pbf(&input);
    let host = crate::common::test_host();
    let summary = pbfhogg::inspect::summarize(&input, &Default::default(), &host).expect("ok");
    assert_eq!((summary.elements(), summary.tagged_nodes), (6, 1));
    assert!(summary.blob_list.is_none() && summary.ids.is_none());
    assert!(summary.metadata.is_none() && summary.node_bounds.is_none());
    assert!(summary.locations_per_way.is_none());
}

/// A blob without indexdata has no claims to add up, wherever it is. A file with
/// only a header has no such blob. The decode takes them all.
#[test]
fn a_blob_without_indexdata_leaves_no_claims_to_summarize() {
    let dir = crate::common::test_scratch();
    let input = dir.path().join("in.osm.pbf");
    write_indexed_simple_pbf(&input);
    let indexed = std::fs::read(&input).expect("read");
    write_simple_unindexed(&input);
    let unindexed = std::fs::read(&input).expect("read");
    assert!(summarize_claims(&input).expect("walk").is_none());
    assert_eq!(summarize_all(&input).indexed_blobs, 0);

    // The data blobs of both files behind one header, in either order.
    let header = first_frame_len(&indexed);
    let other = &unindexed[first_frame_len(&unindexed)..];
    for parts in [[&indexed[header..], other], [other, &indexed[header..]]] {
        let bytes = [&indexed[..header], parts[0], parts[1]].concat();
        std::fs::write(&input, bytes).expect("write");
        assert!(summarize_claims(&input).expect("walk").is_none());
        let summary = summarize_all(&input);
        assert_eq!((summary.blobs(), summary.indexed_blobs), (6, 3));
        assert_eq!(summary.elements(), 12);
        assert!(!summary.blob_order.is_standard());
    }

    std::fs::write(&input, &indexed[..header]).expect("write");
    let claims = summarize_claims(&input).expect("walk").expect("no blob");
    assert_eq!((claims.blobs(), claims.elements_claimed()), (0, 0));
    assert!(claims.nodes.ids_claimed.is_none() && claims.order_claimed.is_standard());
    let summary = summarize_all(&input);
    assert_eq!((summary.blobs(), summary.elements()), (0, 0));
    assert_eq!(summary.node_bounds, None);
}

fn write_simple_unindexed(path: &std::path::Path) {
    let way = TestWay {
        id: 10,
        refs: vec![1, 2],
        tags: vec![],
        meta: None,
    };
    let relation = TestRelation {
        id: 100,
        members: vec![],
        tags: vec![],
        meta: None,
    };
    let nodes = generate_nodes(4, 1);
    crate::common::write_test_pbf_non_indexed(path, &nodes, &[way], &[relation]);
}

/// A claim that no blob can be true to is no claim, so there are none to add up,
/// and the command line decodes. The largest count that is taken for a claim is
/// the most bytes that a blob can hold.
#[test]
fn an_impossible_claim_leaves_no_claims_to_summarize() {
    use crate::common::adversarial::forge_indexdata_range;
    let dir = crate::common::test_scratch();
    let input = dir.path().join("in.osm.pbf");
    write_indexed_simple_pbf(&input);
    let bytes = std::fs::read(&input).expect("read");
    let most = pbfhogg::MAX_BLOB_MESSAGE_SIZE;
    let write = |count| {
        let forged = forge_indexdata_range(&bytes, 1, 1, 3, Some(count));
        std::fs::write(&input, forged).expect("write");
    };
    for impossible in [0, 1, most + 1, u64::MAX] {
        write(impossible);
        assert!(summarize_claims(&input).expect("walk").is_none());
        assert_eq!(
            get(&input, "elements.total", &Default::default()).expect("decoded"),
            Some("6".to_string()),
            "{impossible}"
        );
    }
    write(most);
    let claims = summarize_claims(&input).expect("walk").expect("indexed");
    assert_eq!(claims.nodes.elements_claimed, most);
}

/// Indexdata that pbfhogg cannot read, of a version it does not know or cut
/// short, leaves the blob without a claim, as no indexdata does.
#[test]
fn unreadable_indexdata_leaves_no_claims_to_summarize() {
    use crate::common::adversarial::mutate_blob_header_indexdata;
    let dir = crate::common::test_scratch();
    let input = dir.path().join("in.osm.pbf");
    write_indexed_simple_pbf(&input);
    let bytes = std::fs::read(&input).expect("read");
    for blob in 1..=3 {
        for (what, change) in [
            (
                "version 0",
                &(|index: &mut Vec<u8>| index[0] = 0) as &dyn Fn(&mut Vec<u8>),
            ),
            ("version 255", &|index| index[0] = 0xff),
            ("one byte", &|index| index.truncate(1)),
        ] {
            let bytes = mutate_blob_header_indexdata(&bytes, blob, |index| {
                assert!(index.len() >= 26, "blob {blob} has indexdata");
                change(index);
            });
            std::fs::write(&input, bytes).expect("write");
            assert!(
                summarize_claims(&input).expect("walk").is_none(),
                "blob {blob}, {what}"
            );
            let summary = summarize_all(&input);
            assert_eq!(
                (summary.elements(), summary.indexed_blobs),
                (6, 2),
                "blob {blob}, {what}"
            );
        }
    }
}

/// The numbers that the report prints are places in the file, also behind
/// frames of unknown type, from the claims and from the decode alike.
#[test]
fn the_report_numbers_blobs_by_their_place_behind_unknown_frames() {
    use crate::common::adversarial::locate_blobs;
    let dir = crate::common::test_scratch();
    let input = dir.path().join("in.osm.pbf");
    write_indexed_simple_pbf(&input);
    let bytes = std::fs::read(&input).expect("read");
    let frames: Vec<&[u8]> = locate_blobs(&bytes)
        .iter()
        .map(|blob| &bytes[blob.frame_start..blob.blob_end])
        .collect();
    let unknown = raw_frame("x-vendor", &[0xff; 4]);
    let [header, nodes, ways, relations] = frames[..] else {
        panic!("one blob for each kind");
    };
    // Ways first, as only a file out of order has its numbers in the text's
    // list of runs.
    let bytes = [header, &unknown, ways, &unknown, nodes, relations].concat();
    std::fs::write(&input, bytes).expect("write");

    for extended in [false, true] {
        let request = pbfhogg::inspect::InspectRequest {
            blocks: Some(pbfhogg::inspect::BlockDetail::All),
            extended,
            ..Default::default()
        };
        let report =
            pbfhogg::inspect::inspect_report(&input, &request, &crate::common::test_host())
                .expect("inspect");
        let json = report.to_json();
        let numbers = |list: &serde_json::Value, key: &str| -> Vec<u64> {
            let list = list.as_array().expect("a list");
            list.iter()
                .map(|v| v[key].as_u64().expect("a number"))
                .collect()
        };
        let runs = &json["ordering"]["segments_head"];
        assert_eq!(numbers(runs, "first_block"), [2, 4, 5], "{json}");
        assert_eq!(numbers(runs, "last_block"), [2, 4, 5], "{json}");
        assert_eq!(
            numbers(&json["blocks_detail"], "number"),
            [2, 4, 5],
            "{json}"
        );

        let mut text = Vec::new();
        report.write_report(&mut text).expect("write to memory");
        let text = String::from_utf8(text).expect("utf8");
        assert!(text.contains("block 2  block 4  block 5\n"), "{text}");
        let rows: Vec<_> = text
            .lines()
            .skip_while(|line| !line.trim_start().starts_with("Block  Type"))
            .skip(1)
            .take(3)
            .map(|line| line.split_whitespace().take(2).collect::<Vec<_>>())
            .collect();
        assert_eq!(
            rows,
            [["2", "Ways:"], ["4", "Nodes:"], ["5", "Relations:"]],
            "{text}"
        );
    }
}

/// A blob's number is its place in the file, so a frame of unknown type counts
/// for the number and for nothing else.
#[test]
fn an_unknown_frame_takes_a_number() {
    let dir = crate::common::test_scratch();
    let input = dir.path().join("in.osm.pbf");
    write_indexed_simple_pbf(&input);
    let bytes = std::fs::read(&input).expect("read");
    let header = first_frame_len(&bytes);
    let unknown = raw_frame("x-vendor", &[0xff; 4]);
    let bytes = [&bytes[..header], &unknown[..], &bytes[header..]].concat();
    std::fs::write(&input, bytes).expect("write");

    let counted = summarize_all(&input);
    let claims = summarize_claims(&input).expect("walk").expect("indexed");
    assert_eq!((counted.blobs(), claims.blobs()), (3, 3));
    assert_eq!(counted.blob_order.first_runs[0].first_blob, 2);
    assert_eq!(claims.order_claimed, counted.blob_order);
    let numbers: Vec<u64> = counted
        .blob_list
        .iter()
        .flatten()
        .map(|blob| blob.number)
        .collect();
    assert_eq!(numbers, [2, 3, 4]);
    let numbers: Vec<u64> = claims
        .blob_list
        .iter()
        .flatten()
        .map(|entry| entry.number)
        .collect();
    assert_eq!(numbers, [2, 3, 4]);
}

/// The five sorts of blob and the elements by kind add up to the same, a blob
/// without elements ends no run, and one that claims a kind counts as that.
#[test]
fn summarize_tells_the_sorts_of_blobs_apart() {
    use crate::common::adversarial::mutate_blob_payload;
    let dir = crate::common::test_scratch();
    let input = dir.path().join("in.osm.pbf");
    // Nodes, nodes, nodes, ways, relations.
    let way = TestWay {
        id: 10,
        refs: vec![1, 2],
        tags: vec![],
        meta: None,
    };
    let relation = TestRelation {
        id: 100,
        members: vec![],
        tags: vec![],
        meta: None,
    };
    write_multi_block_test_pbf(&input, &generate_nodes(6, 1), &[way], &[relation], 2);
    let bytes = std::fs::read(&input).expect("read");
    // The second blob has no elements, only a string table, and claims two. The
    // fourth has the groups of the first behind its own.
    let mut nodes = Vec::new();
    let bytes = mutate_blob_payload(&bytes, 1, |payload| nodes = payload.clone());
    let bytes = mutate_blob_payload(&bytes, 2, |payload| {
        *payload = vec![0x0a, 2, 0x0a, 0];
    });
    // Neither blob has tags or metadata, so the string tables are both empty and
    // appending a whole block merges the two.
    let bytes = mutate_blob_payload(&bytes, 4, |payload| {
        payload.extend_from_slice(&nodes[4..]);
    });
    std::fs::write(&input, bytes).expect("write");

    let summary = summarize_all(&input);
    let totals = [
        summary.node_blobs,
        summary.way_blobs,
        summary.relation_blobs,
        summary.mixed_blobs,
        summary.empty_blobs,
    ];
    assert_eq!(totals.map(|t| t.blobs), [2, 0, 1, 1, 1]);
    assert_eq!(totals.map(|t| t.elements), [4, 0, 1, 3, 0]);
    assert_eq!((summary.nodes, summary.ways, summary.relations), (6, 1, 1));
    assert_eq!(summary.elements(), 8);
    let runs: Vec<_> = summary
        .blob_order
        .first_runs
        .iter()
        .map(|run| (run.kind, run.first_blob, run.last_blob))
        .collect();
    assert_eq!(
        runs,
        [
            (BlobRunKind::Nodes, 1, 3),
            (BlobRunKind::Mixed, 4, 4),
            (BlobRunKind::Relations, 5, 5),
        ]
    );
    assert!(!summary.blob_order.is_standard());

    let claims = summarize_claims(&input).expect("walk").expect("indexed");
    assert_eq!((claims.nodes.blobs, claims.nodes.elements_claimed), (3, 6));
    assert!(claims.order_claimed.is_standard(), "by the claims");
}

/// `node_bounds` refuses a coordinate that does not fit, at its blob, and nothing
/// else asks for one.
#[test]
fn summarize_refuses_a_coordinate_only_for_the_bounds() {
    let dir = crate::common::test_scratch();
    let input = dir.path().join("far.osm.pbf");
    write_far_nodes(&input);
    let run = |node_bounds| {
        let options = SummarizeOptions {
            node_bounds,
            ids: true,
            metadata: true,
            ..Default::default()
        };
        pbfhogg::inspect::summarize(&input, &options, &crate::common::test_host())
    };
    assert_eq!(run(false).expect("no coordinate is read").nodes, 4);
    let err = run(true).expect_err("the coordinate does not fit");
    assert!(
        matches!(err.kind(), pbfhogg::ErrorKind::WireFormat { msg } if msg.contains("does not fit in an i32 decimicrodegree")),
        "{err:?}"
    );
    assert_eq!(err.blob_index(), Some(2), "{err}");

    let key = |key| get(&input, key, &Default::default());
    assert_eq!(
        key("data.count.nodes").expect("counts").as_deref(),
        Some("4")
    );
    let err = key("data.bbox").expect_err("the coordinate does not fit");
    assert_eq!(err.blob_index(), Some(2), "{err}");
}

/// A pipe serves the decode. The claims need a file.
#[cfg(unix)]
#[test]
fn only_the_decode_reads_a_fifo() {
    let _bound = pbfhogg_test_scratch::HangBound::arm(
        pbfhogg::TEST_HANG_BOUND,
        pbfhogg::TEST_HANG_REPORT_GRACE,
        "the FIFO run or its feeder did not end",
    );
    let dir = crate::common::test_scratch();
    let input = dir.path().join("in.osm.pbf");
    write_indexed_simple_pbf(&input);
    let fifo = crate::common::make_fifo(dir.path(), "in.fifo");
    let err = summarize_claims(&fifo).expect_err("not a regular file");
    assert!(
        matches!(err.kind(), pbfhogg::ErrorKind::InvalidArgument { .. }),
        "{err:?}"
    );
    let bytes = std::fs::read(&input).expect("read");
    let feeder = crate::common::FifoFeeder::start(&fifo, bytes);
    let summary = summarize_all(&fifo);
    drop(feeder.finish());
    assert_eq!((summary.elements(), summary.file_size), (6, 0));
}

/// How many ways carry how many locations, those without any as 0.
#[test]
fn summarize_counts_locations_per_way() {
    let dir = crate::common::test_scratch();
    let input = dir.path().join("located.osm.pbf");
    let header = pbfhogg::write::HeaderBuilder::new()
        .build()
        .expect("header");
    let mut writer = PbfWriter::to_path(
        &input,
        Compression::default(),
        &header,
        crate::common::test_executor(),
    )
    .expect("writer");
    let mut bb = BlockBuilder::new();
    let at = [(10, 20), (30, 40), (50, 60)];
    for (id, count) in [(1, 3_usize), (2, 2), (3, 3)] {
        let refs = &[7, 8, 9][..count];
        bb.add_way_with_locations(id, [], refs, &at[..count], None);
    }
    bb.add_way(4, [], &[7, 8], None);
    let bytes = bb.take().expect("take").expect("a block");
    writer.write_primitive_block(bytes).expect("write");
    writer.flush().expect("flush");

    let locations = summarize_all(&input).locations_per_way.expect("asked for");
    assert_eq!(
        locations.into_iter().collect::<Vec<_>>(),
        [(0, 1), (2, 1), (3, 2)]
    );
    // The printed distribution is of the ways that have some.
    let request = pbfhogg::inspect::InspectRequest {
        way_locations: true,
        ..Default::default()
    };
    let json = pbfhogg::inspect::inspect_report(&input, &request, &crate::common::test_host())
        .expect("inspect")
        .to_json();
    assert_eq!(json["locations"]["without_locations"], 1);
    assert_eq!(json["locations"]["with_locations"], 3);
    assert_eq!(json["locations"]["coords_per_way"]["min"], 2);
}

/// The report from the claims shows ID ranges only on request, although the claims
/// always have them.
#[test]
fn id_ranges_are_shown_only_on_request() {
    let dir = crate::common::test_scratch();
    let input = dir.path().join("in.osm.pbf");
    write_indexed_simple_pbf(&input);
    for asked in [false, true] {
        let report = pbfhogg::inspect::inspect_report(
            &input,
            &inspect_opts(asked, false),
            &crate::common::test_host(),
        )
        .expect("inspect");
        assert_eq!(report.to_json()["id_ranges"].is_null(), !asked);
        let mut text = Vec::new();
        report.write_report(&mut text).expect("write to memory");
        let text = String::from_utf8(text).expect("utf8");
        assert_eq!(text.contains("monotonic"), asked, "{text}");
    }
}

// ---------------------------------------------------------------------------
// inspect::measure_node_coordinates
// ---------------------------------------------------------------------------
//
// It scans node blobs on the classify pool with a `jobs`
// override (jobs=0 -> auto, jobs>0 -> exact worker count). Blocks
// close at every blob boundary, so the whole report, histograms
// included, is independent of which worker read which blob.

use pbfhogg::inspect::{MeasureNodeCoordinatesOptions, NodeCoordinateStats};

fn node_stats_at(input: &std::path::Path, jobs: usize) -> NodeCoordinateStats {
    pbfhogg::inspect::measure_node_coordinates(
        input,
        &MeasureNodeCoordinatesOptions {
            parallelism: pbfhogg::Parallelism::from_jobs(jobs),
            allow_unindexed: true,
            ..Default::default()
        },
        &crate::common::test_host(),
    )
    .expect("measure_node_coordinates")
}

/// A histogram with these numbers of blocks at these widths.
fn widths(counts: &[(usize, u64)]) -> [u64; 33] {
    let mut all = [0; 33];
    for &(width, count) in counts {
        all[width] = count;
    }
    all
}

/// The lowest and the highest value of an axis.
fn range(axis: &pbfhogg::inspect::AxisStats) -> Option<(i32, i32)> {
    axis.range.map(|range| (range.min, range.max))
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
        for (stats, axis) in [(&r.latitude, "lat"), (&r.longitude, "lon")] {
            assert_eq!(stats.blocks(), 2, "{axis} at -j {jobs}");
            assert_eq!(stats.bit_widths, widths(&[(0, 2)]), "{axis} at -j {jobs}");
            assert_eq!(stats.packed_bytes, 8, "{axis} at -j {jobs}");
        }
        assert_eq!(range(&r.latitude), Some((0, 900_000_000)));
        assert_eq!(range(&r.longitude), Some((0, 0)));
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
    assert_eq!(r.latitude.bit_widths, widths(&[(0, 1), (5, 1)]));
    assert_eq!(r.latitude.packed_bytes, 4 + (2 + 4));
    assert_eq!(r.longitude.bit_widths, widths(&[(0, 1), (1, 1)]));
    assert_eq!(r.longitude.packed_bytes, 4 + (1 + 4));

    // The mean is per block, however short: by node it would be 0.08 and 0.02.
    let mut out = Vec::new();
    r.write_report(&mut out).expect("write to memory");
    let text = String::from_utf8(out).expect("utf8");
    assert!(
        text.contains("Mean bit-width per block:\n  lat: 2.50 bits\n  lon: 0.50 bits\n"),
        "{text}"
    );
}

/// A file without nodes has no range, and the command line makes none up.
#[test]
fn node_stats_of_a_file_without_nodes_have_no_range() {
    let dir = crate::common::test_scratch();
    let input = dir.path().join("ways.osm.pbf");
    let way = TestWay {
        id: 10,
        refs: vec![1, 2],
        tags: vec![],
        meta: None,
    };
    write_multi_block_test_pbf(&input, &[], &[way], &[], 10);
    let r = node_stats_at(&input, 1);
    assert_eq!(r.nodes, 0);
    for axis in [&r.latitude, &r.longitude] {
        assert_eq!(
            (range(axis), axis.blocks(), axis.packed_bytes),
            (None, 0, 0)
        );
    }
    let mut out = Vec::new();
    r.write_report(&mut out).expect("write to memory");
    assert_eq!(String::from_utf8(out).expect("utf8"), "Node count: 0\n");
}

/// The command line's report, whole: the rows sum the widths they span.
#[test]
fn node_stats_report_text() {
    let dir = crate::common::test_scratch();
    let input = dir.path().join("in.osm.pbf");
    // Widths 0 and 5, then 9 and 32 by the ends of the i32 range.
    let nodes = [
        node_at(1, 0, 7),
        node_at(2, 0, 7),
        node_at(3, 16, 0),
        node_at(4, 0, 256),
        node_at(5, i32::MIN, 1),
        node_at(6, i32::MAX, 1),
    ];
    write_multi_block_test_pbf(&input, &nodes, &[], &[], 2);
    let r = node_stats_at(&input, 2);
    assert_eq!(r.latitude.bit_widths, widths(&[(0, 1), (5, 1), (32, 1)]));
    assert_eq!(r.longitude.bit_widths, widths(&[(0, 2), (9, 1)]));
    let mut out = Vec::new();
    r.write_report(&mut out).expect("write to memory");
    let expected = "\
Node count: 6

Coordinate ranges (e7):
  lat: -2147483648 .. 2147483647
  lon: 0 .. 256

FOR block bit-width distribution (block size = 128):

  lat:
     0-8  bits:          2 blocks ( 66.7%)
     9-16 bits:          0 blocks (  0.0%)
    17-20 bits:          0 blocks (  0.0%)
    21-24 bits:          0 blocks (  0.0%)
    25-28 bits:          0 blocks (  0.0%)
    29-32 bits:          1 blocks ( 33.3%)

  lon:
     0-8  bits:          2 blocks ( 66.7%)
     9-16 bits:          1 blocks ( 33.3%)
    17-20 bits:          0 blocks (  0.0%)
    21-24 bits:          0 blocks (  0.0%)
    25-28 bits:          0 blocks (  0.0%)
    29-32 bits:          0 blocks (  0.0%)

Mean bit-width per block:
  lat: 12.33 bits
  lon: 3.00 bits

Estimated FOR coordinate bytes (packed offsets + 4-byte base per block and axis):
  0.00 GiB (3 blocks x (7.3 + 5.0) bytes/block)
  vs 0.00 GiB uncompressed (6 nodes x 8 bytes)
  ratio: 77.1%
";
    assert_eq!(String::from_utf8(out).expect("utf8"), expected);
}

/// Every record counts, a deleted one at the undefined location that some
/// programs write too: it is a value to store like the others.
#[test]
fn node_stats_count_deleted_nodes_at_the_undefined_location() {
    let dir = crate::common::test_scratch();
    let input = dir.path().join("deleted.osm.pbf");
    let deleted = TestNode {
        meta: Some(crate::common::TestMeta {
            visible: false,
            ..Default::default()
        }),
        ..node_at(2, i32::MAX, i32::MAX)
    };
    write_multi_block_test_pbf(&input, &[node_at(1, 0, i32::MAX), deleted], &[], &[], 10);
    let r = node_stats_at(&input, 1);
    assert_eq!(r.nodes, 2);
    assert_eq!(range(&r.latitude), Some((0, i32::MAX)));
    assert_eq!(range(&r.longitude), Some((i32::MAX, i32::MAX)));
    assert_eq!(r.latitude.bit_widths, widths(&[(31, 1)]));
    assert_eq!(r.longitude.bit_widths, widths(&[(0, 1)]));
}

/// Four nodes in two blobs, the second at a latitude that does not fit.
fn write_far_nodes(input: &std::path::Path) {
    write_multi_block_test_pbf(input, &generate_nodes(4, 1), &[], &[], 2);
    let bytes = std::fs::read(input).expect("read the fixture");
    let forged = crate::common::adversarial::mutate_blob_payload(&bytes, 2, |payload| {
        // PrimitiveBlock.lat_offset (field 19): 429.4967296 degrees, which is
        // 2^32 decimicrodegrees and wraps to 0.
        payload.extend_from_slice(&[0x98, 0x01]);
        let mut offset: u64 = 429_496_729_600;
        while offset >= 0x80 {
            payload.push(offset.to_le_bytes()[0] | 0x80);
            offset >>= 7;
        }
        payload.push(offset.to_le_bytes()[0]);
    });
    std::fs::write(input, forged).expect("write the forged file");
}

/// A coordinate that does not fit is refused at its blob, not wrapped to a
/// place in the range.
#[test]
fn node_stats_refuse_a_coordinate_that_does_not_fit() {
    let dir = crate::common::test_scratch();
    let input = dir.path().join("wrapping.osm.pbf");
    write_far_nodes(&input);
    let err = pbfhogg::inspect::measure_node_coordinates(
        &input,
        &Default::default(),
        &crate::common::test_host(),
    )
    .expect_err("the coordinate does not fit");
    assert!(
        matches!(err.kind(), pbfhogg::ErrorKind::WireFormat { msg } if msg.contains("does not fit in an i32 decimicrodegree")),
        "{err:?}"
    );
    assert_eq!(err.blob_index(), Some(2), "{err}");
}

/// Nodes in a blob that claims ways are missing by default, and there when
/// the indexdata is distrusted, which needs no permission for unindexed input
/// and still refuses a partial index.
#[test]
fn node_stats_can_distrust_the_index() {
    use pbfhogg::ErrorKind;
    let dir = crate::common::test_scratch();
    let input = dir.path().join("in.osm.pbf");
    let way = || TestWay {
        id: 10,
        refs: vec![1, 2],
        tags: vec![],
        meta: None,
    };
    let run = |distrust_blob_indexes, allow_unindexed| {
        pbfhogg::inspect::measure_node_coordinates(
            &input,
            &MeasureNodeCoordinatesOptions {
                distrust_blob_indexes,
                allow_unindexed,
                ..Default::default()
            },
            &crate::common::test_host(),
        )
    };
    write_multi_block_test_pbf(&input, &generate_nodes(4, 1), &[way()], &[], 2);
    let honest = run(false, false).expect("the honest file");
    assert_eq!(honest.nodes, 4);
    assert_eq!(run(true, false).expect("the honest file"), honest);

    // A node blob claims ways, and the way blob claims nodes: the first is
    // missed, the second refused.
    let bytes = std::fs::read(&input).expect("read the fixture");
    let claim = |bytes: &[u8], blob, kind| {
        crate::common::adversarial::mutate_blob_header_indexdata(bytes, blob, |index| {
            index[1] = kind;
        })
    };
    let hidden = claim(&bytes, 2, 1);
    std::fs::write(&input, &hidden).expect("write the forged file");
    assert_eq!(run(false, false).expect("a hidden blob").nodes, 2);
    assert_eq!(run(true, false).expect("a hidden blob"), honest);
    std::fs::write(&input, claim(&hidden, 3, 0)).expect("write the forged file");
    let err = run(false, false).expect_err("ways in a blob claiming nodes");
    assert!(
        matches!(err.kind(), ErrorKind::IndexdataMismatch { .. }),
        "{err:?}"
    );
    assert_eq!(run(true, false).expect("two false claims"), honest);

    let mut writer = PbfWriter::new(bytes, Compression::None);
    let mut block = BlockBuilder::new();
    block.add_node(100, 0, 0, [], None);
    writer
        .write_primitive_block_no_indexdata(block.take().expect("build").expect("node block"))
        .expect("write block");
    std::fs::write(&input, writer.into_inner().expect("bytes")).expect("write the mixed file");
    for distrust in [false, true] {
        let err = run(distrust, true).expect_err("a partially indexed file");
        assert!(
            matches!(
                err.kind(),
                ErrorKind::MissingIndexdata { partial: true, .. }
            ),
            "{err:?}"
        );
    }

    crate::common::write_test_pbf_non_indexed(&input, &generate_nodes(4, 1), &[way()], &[]);
    let err = run(false, false).expect_err("an unindexed file without permission");
    assert!(
        matches!(
            err.kind(),
            ErrorKind::MissingIndexdata { partial: false, .. }
        ),
        "{err:?}"
    );
    assert_eq!(run(false, true).expect("permitted").nodes, 4);
    assert_eq!(run(true, false).expect("distrusted").nodes, 4);
}

#[test]
fn node_stats_parallel_classify_parity() {
    let dir = crate::common::test_scratch();
    let input = dir.path().join("input.osm.pbf");

    // 40 sequential nodes at block_size=10 -> 4 node blobs. No ways,
    // no relations.
    let nodes = generate_nodes(40, 1);
    write_multi_block_test_pbf(&input, &nodes, &[], &[], 10);

    let seq = node_stats_at(&input, 1);
    let par = node_stats_at(&input, 4);

    // If workers double-count or drop a blob, these diverge.
    assert_eq!(seq, par, "the answer at any number of threads");
    assert_eq!(seq.nodes, 40, "sanity: all 40 nodes scanned");
    assert_eq!(seq.latitude.blocks(), 4, "one partial block per blob");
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
        .write_header(
            &pbfhogg::write::HeaderBuilder::new()
                .build()
                .expect("header"),
        )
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
    assert_eq!(node_stats_at(&input, 1).nodes, 2_048);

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
        let Err(error) = pbfhogg::inspect::measure_node_coordinates(
            &input,
            &MeasureNodeCoordinatesOptions {
                parallelism: Parallelism::from_jobs(1),
                allow_unindexed: true,
                ..Default::default()
            },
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
        .write_header(
            &pbfhogg::write::HeaderBuilder::new()
                .build()
                .expect("header"),
        )
        .expect("write header");
    // The tail lies beyond both bounded queues.
    for _ in 0..2_048 {
        writer
            .write_primitive_block(block)
            .expect("indexed node blob");
    }
    let bytes = writer.into_inner().expect("indexed fixture");
    std::fs::write(&input, &bytes).expect("indexed fixture");
    assert_eq!(node_stats_at(&input, 1).nodes, 2_048);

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
        let Err(error) = pbfhogg::inspect::measure_node_coordinates(
            &input,
            &MeasureNodeCoordinatesOptions {
                parallelism: Parallelism::from_jobs(1),
                ..Default::default()
            },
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
        pbfhogg::inspect::measure_node_coordinates(
            path,
            &MeasureNodeCoordinatesOptions {
                parallelism: pbfhogg::Parallelism::from_jobs(1),
                ..Default::default()
            },
            &crate::common::test_host(),
        )
    };
    assert_eq!(run(&honest).expect("honest claims run").nodes, 4);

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

/// Look an element up, believing indexdata or not.
fn find(
    path: &std::path::Path,
    kind: pbfhogg::ElementKind,
    id: i64,
    distrust_blob_indexes: bool,
) -> pbfhogg::Result<Option<pbfhogg::inspect::FoundElement>> {
    pbfhogg::inspect::find_element(
        path,
        pbfhogg::ElementId { kind, id },
        &pbfhogg::inspect::FindElementOptions {
            distrust_blob_indexes,
            ..Default::default()
        },
        &crate::common::test_host(),
    )
}

/// What the command line prints for an element, `None` where there is none.
fn show(path: &std::path::Path, kind: pbfhogg::ElementKind, id: i64) -> Option<String> {
    let found = find(path, kind, id, false).expect("find_element")?;
    assert_eq!((found.element().kind(), found.element().id()), (kind, id));
    let mut out = Vec::new();
    found.write_report(&mut out).expect("write to memory");
    Some(String::from_utf8(out).expect("utf8 output"))
}

/// Which version of node 7 a lookup finds, or `None`.
fn version_of_7(path: &std::path::Path, distrust: bool) -> Option<i32> {
    let found = find(path, pbfhogg::ElementKind::Node, 7, distrust).expect("find_element")?;
    match found.element() {
        pbfhogg::Element::DenseNode(node) => node.info().map(pbfhogg::DenseNodeInfo::version),
        other => panic!("the fixture has dense nodes: {other:?}"),
    }
}

/// The first of several versions is the answer, a deleted one too, and a false
/// range hides it: then the default finds a later version, or none, and
/// only a lookup that distrusts the indexdata finds the first.
#[test]
fn find_element_takes_the_first_version_and_can_distrust_the_index() {
    use crate::common::TestMeta;
    let dir = crate::common::test_scratch();
    let honest = dir.path().join("history.osm.pbf");
    let version = |version, visible| TestNode {
        meta: Some(TestMeta {
            version,
            visible,
            ..TestMeta::default()
        }),
        ..node_at(7, 0, 0)
    };
    write_multi_block_test_pbf(&honest, &[version(1, false), version(2, true)], &[], &[], 1);
    assert_eq!(version_of_7(&honest, false), Some(1));
    assert_eq!(version_of_7(&honest, true), Some(1));

    let bytes = std::fs::read(&honest).expect("read the fixture");
    let hidden = dir.path().join("hidden.osm.pbf");
    let first = crate::common::adversarial::forge_indexdata_range(&bytes, 1, 8, 8, None);
    std::fs::write(&hidden, &first).expect("write the forged file");
    assert_eq!(version_of_7(&hidden, false), Some(2));
    assert_eq!(version_of_7(&hidden, true), Some(1));

    // The second blob claims ways instead.
    let both = crate::common::adversarial::mutate_blob_header_indexdata(&first, 2, |index| {
        index[1] = 1;
    });
    std::fs::write(&hidden, both).expect("write the forged file");
    assert_eq!(version_of_7(&hidden, false), None);
    assert_eq!(version_of_7(&hidden, true), Some(1));
}

/// A blob is searched because its indexdata claims the kind, so a decoded one
/// that holds another kind is refused, whether the element is in it or not.
/// Which blobs are passed over, and a blob without a claim, are no error; and
/// a lookup that distrusts the indexdata searches every blob.
#[test]
fn find_element_refuses_a_decoded_blob_with_a_false_kind_claim() {
    use crate::common::groups::{Field, block};
    use pbfhogg::ElementKind::{Node, Way};
    let dir = crate::common::test_scratch();
    let honest = dir.path().join("honest.osm.pbf");
    // One blob claiming nodes 1 to 10.
    write_multi_block_test_pbf(&honest, &generate_nodes(10, 1), &[], &[], 10);
    let bytes = std::fs::read(&honest).expect("read the fixture");
    let forged = |groups: &[&[Field<'_>]], claimed: Option<u8>| {
        let payload = block(groups);
        let file = crate::common::adversarial::mutate_blob_payload(&bytes, 1, |p| *p = payload);
        crate::common::adversarial::mutate_blob_header_indexdata(&file, 1, |index| match claimed {
            Some(kind) => index[1] = kind,
            None => index.clear(),
        })
    };
    let mixed: &[&[Field<'_>]] = &[&[Field::Dense(&[7])], &[Field::Ways(&[8])]];
    // The groups, the claimed kind, the lookup, and its answer with the claim
    // believed (an error is the kind found) and distrusted.
    let cases = [
        (mixed, Some(0), (Node, 7), Err(Way), true),
        (mixed, Some(0), (Node, 9), Err(Way), false),
        (mixed, Some(1), (Way, 8), Err(Node), true),
        (
            &[&[Field::Ways(&[8])][..]],
            Some(0),
            (Node, 8),
            Err(Way),
            false,
        ),
        // Passed over by the claim, unread.
        (
            &[&[Field::Dense(&[7])]],
            Some(1),
            (Node, 7),
            Ok(false),
            true,
        ),
        (mixed, None, (Node, 7), Ok(true), true),
        // A false range or count of the right kind is not looked for.
        (
            &[&[Field::Dense(&[7, 11])]],
            Some(0),
            (Node, 7),
            Ok(true),
            true,
        ),
    ];
    let input = dir.path().join("forged.osm.pbf");
    for (i, (groups, claimed, (kind, id), believed, distrusted)) in cases.into_iter().enumerate() {
        std::fs::write(&input, forged(groups, claimed)).expect("write the forged file");
        let answer = find(&input, kind, id, false);
        match (answer, believed) {
            (Ok(found), Ok(there)) => assert_eq!(found.is_some(), there, "case {i}"),
            (Err(err), Err(found)) => {
                assert!(
                    matches!(err.kind(), pbfhogg::ErrorKind::IndexdataMismatch { .. }),
                    "case {i}: {err:?}"
                );
                let contradiction = err.kind_contradiction().map(|c| (c.claimed, c.found));
                assert_eq!(contradiction, Some((kind, found)), "case {i}");
                assert_eq!(err.blob_index(), Some(1), "case {i}");
                assert_eq!(err.source_path(), Some(input.as_path()), "case {i}");
            }
            (answer, _) => panic!("case {i}: {answer:?}"),
        }
        let answer = find(&input, kind, id, true).expect("no claim is believed");
        assert_eq!(answer.is_some(), distrusted, "case {i}");
    }
}

/// Indexdata on only some blobs is no reason to refuse a lookup, whether it is
/// believed or not: each blob is passed over on its own.
#[test]
fn find_element_takes_a_partially_indexed_file() {
    let dir = crate::common::test_scratch();
    let input = dir.path().join("partial.osm.pbf");
    let mut writer = PbfWriter::new(Vec::new(), Compression::None);
    writer
        .write_header(
            &pbfhogg::write::HeaderBuilder::new()
                .build()
                .expect("header"),
        )
        .expect("write header");
    let mut block = BlockBuilder::new();
    for id in [1, 2, 3] {
        block.add_node(id, 0, 0, [], None);
        let bytes = block.take().expect("build").expect("node block");
        if id == 2 {
            writer.write_primitive_block_no_indexdata(bytes)
        } else {
            writer.write_primitive_block(bytes)
        }
        .expect("write block");
    }
    std::fs::write(&input, writer.into_inner().expect("bytes")).expect("write fixture");
    for distrust in [false, true] {
        for (id, there) in [(1, true), (2, true), (3, true), (4, false)] {
            let found = find(&input, pbfhogg::ElementKind::Node, id, distrust);
            assert_eq!(found.expect("find_element").is_some(), there, "node {id}");
        }
    }
}

/// A blob that cannot be decoded is named in the error, and only a lookup that
/// decodes it meets it.
#[test]
fn find_element_locates_a_damaged_blob_it_decodes() {
    let dir = crate::common::test_scratch();
    let input = dir.path().join("damaged.osm.pbf");
    write_multi_block_test_pbf(&input, &generate_nodes(6, 1), &[], &[], 2);
    let bytes = std::fs::read(&input).expect("read the fixture");
    let damaged = crate::common::adversarial::mutate_blob_payload(&bytes, 2, |payload| {
        *payload = vec![0xff];
    });
    let start = crate::common::adversarial::locate_blobs(&damaged)[2].frame_start as u64;
    std::fs::write(&input, damaged).expect("write the damaged file");

    let node = |id, distrust| find(&input, pbfhogg::ElementKind::Node, id, distrust);
    let check = |err: pbfhogg::Error| {
        assert_eq!(err.blob_index(), Some(2), "{err}");
        assert_eq!(err.byte_offset(), Some(pbfhogg::ByteOffset(start)), "{err}");
        assert_eq!(err.source_path(), Some(input.as_path()), "{err}");
    };
    check(node(3, false).expect_err("the damaged blob holds node 3"));
    assert!(
        node(5, false)
            .expect("the damaged blob is passed over")
            .is_some()
    );
    check(node(5, true).expect_err("every blob up to node 5 is decoded"));

    // The same for a blob that cannot be decompressed: the end of its
    // compressed data, checksum included, is overwritten.
    let mut damaged = bytes.clone();
    let blob = crate::common::adversarial::locate_blobs(&bytes)[2];
    assert_eq!(blob.frame_start as u64, start);
    damaged[blob.blob_end - 12..blob.blob_end].fill(0xff);
    std::fs::write(&input, damaged).expect("write the damaged file");
    check(node(3, false).expect_err("the damaged blob holds node 3"));

    // And for the header, which every lookup decodes.
    let damaged = crate::common::adversarial::mutate_blob_payload(&bytes, 0, |payload| {
        *payload = vec![0xff];
    });
    std::fs::write(&input, damaged).expect("write the damaged file");
    let err = node(5, false).expect_err("the header is damaged");
    assert_eq!(err.blob_index(), Some(0), "{err}");
    assert_eq!(err.byte_offset(), Some(pbfhogg::ByteOffset(0)), "{err}");
    assert_eq!(err.source_path(), Some(input.as_path()), "{err}");
}

/// What a lookup returns is the caller's own: the invocation can end while it
/// is kept, and it can be read after that.
#[test]
fn a_found_element_outlives_the_invocation() {
    let dir = crate::common::test_scratch();
    let input = dir.path().join("in.osm.pbf");
    write_simple_pbf(&input);
    let host = crate::common::test_host();
    let found = pbfhogg::inspect::find_element(
        &input,
        "w10".parse().expect("an element ID"),
        &Default::default(),
        &host,
    )
    .expect("find_element")
    .expect("way 10 is there");
    let outcome = host.invocation.seal();
    assert!(
        matches!(outcome, pbfhogg::host::SealOutcome::Sealed(_)),
        "{outcome:?}"
    );
    let pbfhogg::Element::Way(way) = found.element() else {
        panic!("a way was asked for: {found:?}");
    };
    assert_eq!(way.refs().collect::<Vec<_>>(), [1, 2, 3]);
}

/// Regression: a lookup never stops early on `idx.min_id > target_id`,
/// with or without a `Sort.Type_then_ID` header. A later same-kind blob can
/// have a smaller `min_id` than an earlier one: legitimately on an unsorted
/// file, and on a file whose sorted stamp is false. The stamp is believed
/// rather than checked, so stopping on it reported a present element absent.
///
/// Fixture layout (blobs out of order, exact indexdata), written once
/// without the stamp and once with it:
///   blob 1: nodes 100, 101 (min=100)
///   blob 2: nodes  50,  51 (min= 50, precedes blob 1)
/// Target: node 51, in the second blob.
#[test]
fn find_element_finds_target_in_later_lower_blob() {
    find_element_finds_target_in_later_lower_blob_with(false);
    find_element_finds_target_in_later_lower_blob_with(true);
}

fn find_element_finds_target_in_later_lower_blob_with(sorted_stamp: bool) {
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
    let text = show(&input, ElementKind::Node, 51);
    let text = text.unwrap_or_else(|| {
        panic!("node 51 lives in the second blob; must be found (sorted stamp {sorted_stamp})")
    });
    assert!(text.starts_with("node/51\n"), "unexpected output: {text:?}");

    // Sanity: also find 100 (first blob).
    let text100 = show(&input, ElementKind::Node, 100).expect("node 100 is in the first blob");
    assert!(
        text100.starts_with("node/100\n"),
        "unexpected output: {text100:?}"
    );

    // Miss path still works: id 999 doesn't exist anywhere.
    assert_eq!(show(&input, ElementKind::Node, 999), None);
}

/// A miss walks every frame, skipping the payloads indexdata rules out, so a
/// truncated last blob that cannot hold the target is still refused rather
/// than read past as a clean "not found". A hit in an earlier blob stops
/// before it.
#[test]
fn find_element_miss_refuses_a_truncated_skipped_blob() {
    let dir = crate::common::test_scratch();
    let input = dir.path().join("cut.osm.pbf");
    crate::common::write_test_pbf_impl(&input, &generate_nodes(6, 1), &[], &[], true, Some(2));
    let bytes = std::fs::read(&input).expect("read fixture");
    std::fs::write(&input, &bytes[..bytes.len() - 3]).expect("truncate fixture");

    use pbfhogg::ElementKind;
    // Past every blob's range, so the truncated one is skipped, not decoded.
    let err = find(&input, ElementKind::Node, 1_000_000, false)
        .expect_err("a truncated frame on the walk is refused");
    assert!(err.byte_offset().is_some(), "the refusal is located: {err}");

    let first_id = generate_nodes(6, 1)[0].id;
    let found = find(&input, ElementKind::Node, first_id, false);
    assert!(
        found.expect("a hit before the truncated blob").is_some(),
        "node {first_id} is there"
    );
}

/// The report's header lines print the file name and each header feature
/// as a quoted literal: a newline in a file name cannot forge a label line.
#[test]
fn report_header_quotes_file_name_and_features() {
    let dir = crate::common::test_scratch();
    let input = dir.path().join("x\nProgram:  forged.osm.pbf");
    crate::common::write_test_pbf_impl(&input, &generate_nodes(2, 1), &[], &[], true, None);

    let report = pbfhogg::inspect::inspect_report(
        &input,
        &pbfhogg::inspect::InspectRequest::default(),
        &crate::common::test_host(),
    )
    .expect("inspect");
    let mut out: Vec<u8> = Vec::new();
    report.write_report(&mut out).expect("write_report");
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
        get(&input, "file.name", &Default::default())
            .expect("get")
            .as_deref(),
        Some("x\nProgram:  forged.osm.pbf")
    );
}

/// `--show` prints every key, value, user and role as a quoted, escaped
/// literal, so a newline, tab or quote in string-table text cannot split a
/// line or forge another one.
#[test]
fn find_element_quotes_and_escapes_text() {
    use crate::common::{TestMember, TestMeta};
    use pbfhogg::{ElementKind, MemberId};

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

    let show = |kind, id| show(&input, kind, id).expect("the element is found");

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
fn find_element_prints_present_zeros_and_visibility() {
    use crate::common::{TestMeta, TestWay};
    use pbfhogg::ElementKind;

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

    let show = |kind, id| show(&input, kind, id).expect("the element is found");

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

/// A coordinate prints as the file holds it, dense and plain alike: with seven
/// decimals where these are exact, else with nine, each axis for itself. Nothing
/// is rounded or cut, and what no other reader takes prints all the same.
#[test]
fn find_element_prints_coordinates_exactly() {
    use crate::common::groups::{framed_node_block, write_unindexed_blocks};
    let dir = crate::common::test_scratch();
    let input = dir.path().join("in.osm.pbf");
    for (raw_lat, granularity, lat_offset, want) in [
        (556_000_001, None, 0, "55.6000001"),
        (-556_000_001, None, 0, "-55.6000001"),
        // Rounded to seven decimals this was 1.2345679, and 0.0000000 below.
        (1_234_567_890, Some(1), 0, "1.234567890"),
        (1_234_567_800, Some(1), 0, "1.2345678"),
        (-1, Some(1), 0, "-0.000000001"),
        (0, None, -50, "-0.000000050"),
        (10_000_000, None, 99, "1.000000099"),
        // Past 64 bits of nanodegrees.
        (1, Some(1), i64::MAX, "9223372036.854775808"),
        (0, None, i64::MIN, "-9223372036.854775808"),
    ] {
        for plain in [false, true] {
            let block = framed_node_block(7, plain, raw_lat, granularity, lat_offset);
            write_unindexed_blocks(&input, &[block]);
            assert_eq!(
                show(&input, pbfhogg::ElementKind::Node, 7).as_deref(),
                Some(&*format!("node/7\n  lat: {want}\n  lon: 0.0000000\n")),
                "plain: {plain}"
            );
        }
    }
}

/// A timestamp whose scaling to milliseconds overflows `i64` prints the
/// `<invalid>` marker, dense and plain alike. Wrapped, 2^61 seconds at the
/// default granularity is 0 ms and printed `timestamp: 0`, a false epoch.
#[test]
fn find_element_marks_a_timestamp_whose_scaling_overflows() {
    use crate::common::{TestMeta, TestWay};
    use pbfhogg::ElementKind;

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
        let text = show(&input, kind, id).expect("the element is found");
        assert!(
            text.contains("\n  timestamp: <invalid>\n"),
            "unexpected output: {text:?}"
        );
    }
}

use crate::common::adversarial::raw_frame;

fn full_decode_opts(extended: bool) -> pbfhogg::inspect::InspectRequest {
    pbfhogg::inspect::InspectRequest {
        blocks: Some(pbfhogg::inspect::BlockDetail::All),
        id_ranges: true,
        extended,
        distrust_blob_indexes: true,
        ..Default::default()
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
        let json = pbfhogg::inspect::inspect_report(
            &input,
            &full_decode_opts(extended),
            &crate::common::test_host(),
        )
        .expect("inspect")
        .to_json();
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
        let Err(err) = pbfhogg::inspect::inspect_report(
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
        let result = pbfhogg::inspect::inspect_report(&input, &opts, &host);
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
    let header = pbfhogg::write::HeaderBuilder::new()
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
        let json = pbfhogg::inspect::inspect_report(
            &input,
            &full_decode_opts(true),
            &crate::common::test_host(),
        )
        .expect("inspect")
        .to_json();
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
    let header = pbfhogg::write::HeaderBuilder::new()
        .build()
        .expect("header");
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
        opts.way_locations = mode == 2;
        opts.blocks = Some(pbfhogg::inspect::BlockDetail::Anomalies);
        let report = pbfhogg::inspect::inspect_report(&path, &opts, &crate::common::test_host())
            .expect("inspect");
        let json = report.to_json();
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
