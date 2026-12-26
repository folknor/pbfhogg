//! CLI coverage for streaming GeoJSON export.

#![allow(clippy::unwrap_used)]

use std::path::Path;

use crate::invoker::CliInvoker;
use crate::invoker::EXIT_FAILED;
use pbfhogg::block_builder::{BlockBuilder, HeaderBuilder, Metadata};
use pbfhogg::writer::{Compression, PbfWriter};

fn write_block<W: std::io::Write>(writer: &mut PbfWriter<W>, builder: &mut BlockBuilder) {
    if let Some(bytes) = builder.take().unwrap() {
        writer.write_primitive_block(bytes).unwrap();
    }
}

fn write_fixture(path: &Path, locations_on_ways: bool) {
    let file = std::fs::File::create(path).unwrap();
    let mut writer = PbfWriter::new(std::io::BufWriter::new(file), Compression::default());
    let mut header = HeaderBuilder::new();
    if locations_on_ways {
        header = header.optional_feature("LocationsOnWays");
    }
    writer.write_header(&header.build().unwrap()).unwrap();

    let metadata = Metadata {
        version: 3,
        timestamp: 1_700_000_000,
        changeset: 42,
        uid: 7,
        user: "mapper",
        visible: true,
    };
    let mut builder = BlockBuilder::new();
    builder.add_node(
        1,
        557_000_000,
        125_000_000,
        [
            ("name", "quoted \"value\" \\ path"),
            ("name", "later duplicate"),
            ("amenity", "cafe"),
            ("@id", "source-id"),
            ("@type", "source-type"),
        ],
        Some(&metadata),
    );
    builder.add_node(2, 540_000_000, 140_000_000, [], None);
    builder.add_node(3, 540_000_000, 140_000_000, [("name", "outside")], None);
    write_block(&mut writer, &mut builder);

    if locations_on_ways {
        builder.add_way_with_locations(
            10,
            [("highway", "primary"), ("name", "main")],
            &[1, 2],
            &[(557_000_000, 125_000_000), (558_000_000, 126_000_000)],
            None,
        );
        builder.add_way_with_locations(
            11,
            [("building", "yes")],
            &[3, 4, 5, 3],
            &[(0, 0), (10_000_000, 0), (0, 10_000_000), (0, 0)],
            None,
        );
        builder.add_way_with_locations(
            12,
            [("building", "yes"), ("area", "no")],
            &[3, 4, 5, 3],
            &[(0, 0), (10_000_000, 0), (0, 10_000_000), (0, 0)],
            None,
        );
        builder.add_way_with_locations(
            13,
            [("area", "yes")],
            &[3, 4, 5, 3],
            &[(0, 0), (10_000_000, 0), (0, 10_000_000), (0, 0)],
            None,
        );
        builder.add_way_with_locations(
            14,
            [("highway", "service")],
            &[3, 4, 5, 3],
            &[(0, 0), (10_000_000, 0), (0, 10_000_000), (0, 0)],
            None,
        );
        builder.add_way(15, [("building", "yes")], &[20, 21, 22, 20], None);
        builder.add_way_with_locations(
            16,
            [],
            &[30, 31],
            &[(500_000_000, 100_000_000), (501_000_000, 101_000_000)],
            None,
        );
        write_block(&mut writer, &mut builder);
    }
    writer.flush().unwrap();
}

fn write_node_without_metadata(path: &Path) {
    let file = std::fs::File::create(path).unwrap();
    let mut writer = PbfWriter::new(std::io::BufWriter::new(file), Compression::default());
    writer
        .write_header(&HeaderBuilder::new().build().unwrap())
        .unwrap();
    let mut builder = BlockBuilder::new();
    builder.add_node(99, 550_000_000, 120_000_000, [("name", "plain")], None);
    write_block(&mut writer, &mut builder);
    writer.flush().unwrap();
}

fn write_timestamped_nodes(path: &Path, nodes: &[(i64, i32, i32, i64)], millis_on_wire: bool) {
    let file = std::fs::File::create(path).unwrap();
    let mut writer = PbfWriter::new(std::io::BufWriter::new(file), Compression::default());
    writer
        .write_header(&HeaderBuilder::new().build().unwrap())
        .unwrap();
    let mut builder = BlockBuilder::new();
    for &(id, lat, lon, timestamp) in nodes {
        let meta = Metadata {
            version: 1,
            timestamp,
            changeset: 1,
            uid: 1,
            user: "mapper",
            visible: true,
        };
        builder.add_node(id, lat, lon, [("name", "dated")], Some(&meta));
    }
    let block = builder.take().unwrap().unwrap();
    if millis_on_wire {
        // The builder writes raw timestamp counts and omits date_granularity.
        // Append PrimitiveBlock field 18 as a varint with value 1 ms.
        let mut block = block.to_vec();
        block.extend_from_slice(&[0x90, 0x01, 0x01]);
        writer.write_primitive_block(&block).unwrap();
    } else {
        writer.write_primitive_block(block).unwrap();
    }
    writer.flush().unwrap();
}

/// Exercise the same millisecond fixture through every report renderer and
/// through GeoJSON properties. An instant just before the epoch tests floor
/// rounding, and one just after it tests zero padding.
#[test]
fn fractional_timestamps_in_inspect_and_export() {
    let invocation_scratch = pbfhogg_test_scratch::scratch();
    let temp = crate::common::test_scratch();
    let input = temp.path().join("millis.osm.pbf");
    write_timestamped_nodes(
        &input,
        &[
            (1, -20_000_000, 30_000_000, -1),
            (2, 40_000_000, -10_000_000, 7),
        ],
        true,
    );
    let first = "1969-12-31T23:59:59.999Z";
    let last = "1970-01-01T00:00:00.007Z";

    let inspect = || {
        CliInvoker::new(&invocation_scratch)
            .arg("inspect")
            .arg(&input)
            .arg("--extended")
    };
    let report = inspect().assert_success();
    let stdout = report.stdout_str();
    let timestamps = format!("Timestamps: {first} .. {last}");
    assert!(stdout.lines().any(|line| line == timestamps), "{stdout}");
    assert!(
        stdout.lines().any(|line| line == "Data bbox:  -1,-2,3,4"),
        "{stdout}"
    );

    let report = inspect().arg("--json").assert_success();
    let json: serde_json::Value = serde_json::from_slice(&report.stdout).unwrap();
    assert_eq!(json["schema_version"], 6);
    assert_eq!(json["data"]["timestamp"]["first"], first);
    assert_eq!(json["data"]["timestamp"]["last"], last);
    assert_eq!(
        json["data"]["bbox"],
        serde_json::json!([-1.0, -2.0, 3.0, 4.0])
    );

    for (key, expected) in [
        ("data.timestamp.first", format!("{first}\n")),
        ("data.timestamp.last", format!("{last}\n")),
        ("data.bbox", "-1 -2 3 4\n".to_owned()),
    ] {
        assert_eq!(
            inspect().args(["--get", key]).assert_success().stdout_str(),
            expected,
            "{key}"
        );
    }

    let output = CliInvoker::new(&invocation_scratch)
        .arg("export")
        .arg(&input)
        .args(["--type", "node", "--metadata"])
        .assert_success();
    let exported = features(&output.stdout);
    assert_eq!(exported.len(), 2);
    for (feature, (id, timestamp)) in exported.iter().zip([(1, first), (2, last)]) {
        assert_eq!(feature["properties"]["@id"], id);
        assert_eq!(feature["properties"]["@timestamp"], timestamp);
    }
}

#[test]
fn metadata_timestamp_scaling_overflow_is_refused() {
    let invocation_scratch = pbfhogg_test_scratch::scratch();
    let temp = crate::common::test_scratch();
    let input = temp.path().join("overflow.osm.pbf");
    // At the default 1000 ms granularity, unchecked scaling wraps to 1000 ms.
    write_timestamped_nodes(&input, &[(5, 0, 0, (1_i64 << 61) + 1)], false);
    CliInvoker::new(&invocation_scratch)
        .arg("export")
        .arg(&input)
        .args(["--type", "node", "--metadata"])
        .assert_refused("node 5")
        .assert_stderr_contains("overflows i64 milliseconds");
}

/// `@timestamp` is RFC 3339: the last second of year 9999 is written, the
/// first of year 10000 is refused naming the element, not spelled with a
/// five-digit year.
#[test]
fn metadata_timestamp_beyond_year_9999_is_refused() {
    let invocation_scratch = pbfhogg_test_scratch::scratch();
    let temp = crate::common::test_scratch();
    let last = temp.path().join("last.pbf");
    write_timestamped_nodes(&last, &[(5, 0, 0, 253_402_300_799)], false);
    let output = CliInvoker::new(&invocation_scratch)
        .arg("export")
        .arg(last.as_os_str())
        .arg("--type")
        .arg("node")
        .arg("--metadata")
        .assert_success();
    assert_eq!(
        features(&output.stdout)[0]["properties"]["@timestamp"],
        "9999-12-31T23:59:59Z"
    );
    let beyond = temp.path().join("beyond.pbf");
    write_timestamped_nodes(&beyond, &[(5, 0, 0, 253_402_300_800)], false);
    CliInvoker::new(&invocation_scratch)
        .arg("export")
        .arg(beyond.as_os_str())
        .arg("--type")
        .arg("node")
        .arg("--metadata")
        .assert_refused("node 5")
        .assert_stderr_contains("outside years 0000 to 9999");
}

fn features(output: &[u8]) -> Vec<serde_json::Value> {
    output
        .split(|byte| *byte == b'\n')
        .filter(|line| !line.is_empty())
        .map(|line| serde_json::from_slice(line).unwrap())
        .collect()
}

#[test]
fn default_sequence_is_exact_and_escaped() {
    let invocation_scratch = pbfhogg_test_scratch::scratch();
    let temp = crate::common::test_scratch();
    let input = temp.path().join("input.pbf");
    write_fixture(&input, true);

    let output = CliInvoker::new(&invocation_scratch)
        .arg("export")
        .arg(input.as_os_str())
        .arg("--type")
        .arg("node")
        .arg("amenity")
        .assert_success();
    assert!(!output.stdout.contains(&0x1e));
    assert_eq!(
        output.stdout_str(),
        "{\"type\":\"Feature\",\"geometry\":{\"type\":\"Point\",\"coordinates\":[12.5,55.7]},\"properties\":{\"@id\":1,\"@type\":\"node\",\"name\":\"quoted \\\"value\\\" \\\\ path\",\"amenity\":\"cafe\"}}\n"
    );
    output.assert_stderr_contains("Exported 1 features");
    output.assert_stderr_contains("1 untagged nodes");
}

#[test]
fn way_geometry_and_area_heuristic() {
    let invocation_scratch = pbfhogg_test_scratch::scratch();
    let temp = crate::common::test_scratch();
    let input = temp.path().join("input.pbf");
    write_fixture(&input, true);
    let output = CliInvoker::new(&invocation_scratch)
        .arg("export")
        .arg(input.as_os_str())
        .arg("--type")
        .arg("way")
        .assert_success();
    let values = features(&output.stdout);
    assert_eq!(values.len(), 5);
    output.assert_stderr_contains("1 invalid ways");
    output.assert_stderr_contains("1 untagged ways");
    assert_eq!(values[0]["geometry"]["type"], "LineString");
    assert_eq!(values[1]["geometry"]["type"], "Polygon");
    assert_eq!(
        values[1]["geometry"]["coordinates"][0],
        serde_json::json!([[0, 0], [1, 0], [0, 1], [0, 0]])
    );
    assert_eq!(values[2]["geometry"]["type"], "LineString");
    assert_eq!(values[3]["geometry"]["type"], "Polygon");
    assert_eq!(values[4]["geometry"]["type"], "LineString");
}

#[test]
fn positions_outside_the_geographic_domain_are_skipped_and_counted() {
    let invocation_scratch = pbfhogg_test_scratch::scratch();
    let temp = crate::common::test_scratch();
    let input = temp.path().join("input.pbf");
    let file = std::fs::File::create(&input).unwrap();
    let mut writer = PbfWriter::new(std::io::BufWriter::new(file), Compression::default());
    writer
        .write_header(
            &HeaderBuilder::new()
                .optional_feature("LocationsOnWays")
                .build()
                .unwrap(),
        )
        .unwrap();
    let mut builder = BlockBuilder::new();
    builder.add_node(1, 1_000_000_000, 0, [("name", "lat 100")], None);
    builder.add_node(2, 900_000_000, -1_800_000_000, [("name", "corner")], None);
    write_block(&mut writer, &mut builder);
    // libosmium's undefined location on both axes.
    builder.add_way_with_locations(
        10,
        [("highway", "primary")],
        &[1, 2],
        &[(0, 0), (i32::MAX, i32::MAX)],
        None,
    );
    write_block(&mut writer, &mut builder);
    writer.flush().unwrap();

    let output = CliInvoker::new(&invocation_scratch)
        .arg("export")
        .arg(input.as_os_str())
        .assert_success();
    let values = features(&output.stdout);
    assert_eq!(values.len(), 1);
    assert_eq!(
        values[0]["geometry"]["coordinates"],
        serde_json::json!([-180, 90])
    );
    output.assert_stderr_contains("1 invalid nodes, and 1 invalid ways");
}

#[test]
fn filters_properties_bbox_and_collection_compose() {
    let invocation_scratch = pbfhogg_test_scratch::scratch();
    let temp = crate::common::test_scratch();
    let input = temp.path().join("input.pbf");
    write_fixture(&input, true);

    let expression_file = temp.path().join("expressions.txt");
    std::fs::write(&expression_file, "# exported roads\nhighway\n").unwrap();

    let output = CliInvoker::new(&invocation_scratch)
        .arg("export")
        .arg(input.as_os_str())
        .arg("--type")
        .arg("way")
        .arg("--format")
        .arg("geojson")
        .arg("--properties")
        .arg("highway")
        .arg("--bbox")
        .arg("12.4,55.6,12.7,55.9")
        .arg("--expressions")
        .arg(expression_file.as_os_str())
        .arg("missing_tag")
        .assert_success();
    let collection: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(collection["type"], "FeatureCollection");
    assert_eq!(collection["features"].as_array().unwrap().len(), 1);
    assert_eq!(collection["features"][0]["properties"]["@id"], 10);
    assert_eq!(
        collection["features"][0]["properties"]["highway"],
        "primary"
    );
    assert!(
        collection["features"][0]["properties"]
            .get("name")
            .is_none()
    );

    let empty = CliInvoker::new(&invocation_scratch)
        .arg("export")
        .arg(input.as_os_str())
        .arg("--type")
        .arg("node")
        .arg("--format")
        .arg("geojson")
        .arg("missing_tag")
        .assert_success();
    assert_eq!(
        empty.stdout,
        b"{\"type\":\"FeatureCollection\",\"features\":[]}\n"
    );

    let nodes = CliInvoker::new(&invocation_scratch)
        .arg("export")
        .arg(input.as_os_str())
        .arg("--type")
        .arg("node")
        .arg("--bbox")
        .arg("12.4,55.6,12.7,55.9")
        .assert_success();
    let nodes = features(&nodes.stdout);
    assert_eq!(nodes.len(), 1);
    assert_eq!(nodes[0]["properties"]["@id"], 1);
}

#[test]
fn metadata_types_and_locations_gate() {
    let invocation_scratch = pbfhogg_test_scratch::scratch();
    let temp = crate::common::test_scratch();
    let enriched = temp.path().join("enriched.pbf");
    write_fixture(&enriched, true);
    let output = CliInvoker::new(&invocation_scratch)
        .arg("export")
        .arg(enriched.as_os_str())
        .arg("--type")
        .arg("node")
        .arg("--metadata")
        .assert_success();
    let value = &features(&output.stdout)[0]["properties"];
    assert_eq!(value["@version"], 3);
    assert_eq!(value["@timestamp"], "2023-11-14T22:13:20Z");
    assert_eq!(value["@changeset"], 42);
    assert_eq!(value["@uid"], 7);
    assert_eq!(value["@user"], "mapper");
    assert_eq!(value["@visible"], true);

    let no_metadata = temp.path().join("no-metadata.pbf");
    write_node_without_metadata(&no_metadata);
    let output = CliInvoker::new(&invocation_scratch)
        .arg("export")
        .arg(no_metadata.as_os_str())
        .arg("--type")
        .arg("node")
        .arg("--metadata")
        .assert_success();
    let properties = &features(&output.stdout)[0]["properties"];
    for key in [
        "@version",
        "@timestamp",
        "@changeset",
        "@uid",
        "@user",
        "@visible",
    ] {
        assert!(
            properties.get(key).is_none(),
            "unexpected metadata key {key}"
        );
    }

    let raw = temp.path().join("raw.pbf");
    write_fixture(&raw, false);
    CliInvoker::new(&invocation_scratch)
        .arg("export")
        .arg(raw.as_os_str())
        .arg("--type")
        .arg("way")
        .assert_refused("input PBF is missing required feature: LocationsOnWays")
        // Nodes were not asked for, so they are no way out.
        .assert_stderr_contains(
            "way geometry needs an input carrying inline way-node coordinates; \
             if the input is sorted and has indexdata, --type way --resolve-way-locations \
             with -o looks them up in it",
        )
        .assert_stderr_lacks("--type node");
    CliInvoker::new(&invocation_scratch)
        .arg("export")
        .arg(raw.as_os_str())
        .assert_failed()
        // The library half of the message must stay flag-free; the flags are
        // added by the CLI, not by `ErrorKind`.
        .assert_stderr_contains(
            "way geometry needs an input carrying inline way-node coordinates; \
             use --type node to export nodes only, or, if the input is sorted and has \
             indexdata, --type way --resolve-way-locations",
        );
    CliInvoker::new(&invocation_scratch)
        .arg("export")
        .arg(raw.as_os_str())
        .arg("--type")
        .arg("node")
        .assert_success();
    CliInvoker::new(&invocation_scratch)
        .arg("export")
        .arg(raw.as_os_str())
        .arg("--type")
        .arg("relation")
        .assert_usage("export cannot export relations");
}

#[test]
fn file_output_is_guarded_against_input_aliases() {
    let invocation_scratch = pbfhogg_test_scratch::scratch();
    let temp = crate::common::test_scratch();
    let input = temp.path().join("input.pbf");
    write_fixture(&input, true);
    let before = std::fs::read(&input).unwrap();
    CliInvoker::new(&invocation_scratch)
        .arg("export")
        .arg(input.as_os_str())
        .arg("--output")
        .arg(input.as_os_str())
        .assert_refused("aliases input");
    assert_eq!(std::fs::read(&input).unwrap(), before);

    let hardlink = temp.path().join("hardlink.pbf");
    std::fs::hard_link(&input, &hardlink).unwrap();
    CliInvoker::new(&invocation_scratch)
        .arg("export")
        .arg(input.as_os_str())
        .arg("--output")
        .arg(hardlink.as_os_str())
        .assert_refused("aliases input");
    assert_eq!(std::fs::read(&input).unwrap(), before);

    std::fs::remove_file(&hardlink).unwrap();
    let output = temp.path().join("features.geojson");
    CliInvoker::new(&invocation_scratch)
        .arg("export")
        .arg(input.as_os_str())
        .arg("--type")
        .arg("node")
        .arg("--output")
        .arg(output.as_os_str())
        .assert_success();
    assert!(
        std::fs::read_to_string(output)
            .unwrap()
            .starts_with("{\"type\":\"Feature\"")
    );

    let corrupt = temp.path().join("corrupt.pbf");
    let mut bytes = before;
    bytes.truncate(bytes.len() - 5);
    std::fs::write(&corrupt, bytes).unwrap();
    let partial = temp.path().join("partial.geojson");
    CliInvoker::new(&invocation_scratch)
        .arg("export")
        .arg(corrupt.as_os_str())
        .arg("--format")
        .arg("geojson")
        .arg("--output")
        .arg(partial.as_os_str())
        .assert_failed();
    assert!(!partial.exists(), "partial output survived decode failure");

    // A failing export must not touch a pre-existing file that merely
    // shares the output name - not delete it, not truncate it.
    let precious = temp.path().join("important.geojson");
    std::fs::write(&precious, b"user data").unwrap();
    CliInvoker::new(&invocation_scratch)
        .arg("export")
        .arg(corrupt.as_os_str())
        .arg("--format")
        .arg("geojson")
        .arg("--output")
        .arg(precious.as_os_str())
        .assert_failed();
    assert_eq!(
        std::fs::read(&precious).unwrap(),
        b"user data",
        "a failing export destroyed a pre-existing file of the output name"
    );
}

/// `pbfhogg export ... | head` once `head` has gone: only an error that is
/// itself the stdout write ends the run quietly with success. The truncated
/// input is the case that used to pass for success: the FeatureCollection
/// prefix sat in the stdout buffer when the truncation was detected, and the
/// buffer's drop-time flush hit the closed pipe on the way out.
#[test]
fn closed_stdout_keeps_an_input_error_and_ends_a_good_run_quietly() {
    let invocation_scratch = pbfhogg_test_scratch::scratch();
    let temp = crate::common::test_scratch();
    let input = temp.path().join("input.pbf");
    write_fixture(&input, false);

    let good = CliInvoker::new(&invocation_scratch)
        .stdout_closed()
        .arg("export")
        .arg(input.as_os_str())
        .arg("--format")
        .arg("geojson")
        .arg("--type")
        .arg("node")
        .run();
    assert_eq!(
        good.status.code(),
        Some(0),
        "stderr:\n{}",
        good.stderr_str()
    );
    assert!(
        !good.stderr_str().contains("Error:"),
        "{}",
        good.stderr_str()
    );

    let corrupt = temp.path().join("corrupt.pbf");
    let mut bytes = std::fs::read(&input).unwrap();
    bytes.truncate(bytes.len() - 5);
    std::fs::write(&corrupt, bytes).unwrap();
    let failed = CliInvoker::new(&invocation_scratch)
        .stdout_closed()
        .arg("export")
        .arg(corrupt.as_os_str())
        .arg("--format")
        .arg("geojson")
        .arg("--type")
        .arg("node")
        .run();
    assert_eq!(
        failed.status.code(),
        Some(EXIT_FAILED),
        "a truncated input is a failure whatever stdout does; stderr:\n{}",
        failed.stderr_str(),
    );
    assert!(
        failed.stderr_str().contains("Error:"),
        "{}",
        failed.stderr_str()
    );
}

fn write_locate_fixture(path: &Path, lat: i32, missing: bool, timestamp: i64) {
    let file = std::fs::File::create(path).unwrap();
    let mut writer = PbfWriter::new(std::io::BufWriter::new(file), Compression::default());
    writer
        .write_header(&HeaderBuilder::new().sorted().build().unwrap())
        .unwrap();
    let mut builder = BlockBuilder::new();
    builder.add_node(-1, lat, 5, [], None);
    builder.add_node(1, 20, 0, [], None);
    builder.add_node(2, 0, 20, [], None);
    write_block(&mut writer, &mut builder);

    let meta = Metadata {
        version: 3,
        timestamp,
        changeset: 42,
        uid: 7,
        user: "mapper",
        visible: true,
    };
    builder.add_way(
        10,
        [("highway", "primary"), ("name", "line \"A\"")],
        &[-1, 1, 2],
        Some(&meta),
    );
    builder.add_way(11, [("building", "yes")], &[-1, 1, 2, -1], None);
    builder.add_way(12, [("building", "yes")], &[1, 2, 2, 1], None);
    write_block(&mut writer, &mut builder);

    if missing {
        // Missing in two ways, of which a filter for highways leaves the
        // first out, in a later blob. Repeating the ID still counts each
        // unresolved position.
        builder.add_way(13, [("railway", "rail")], &[1, 99, 99], None);
        builder.add_way(14, [("highway", "service")], &[1, 99], None);
        write_block(&mut writer, &mut builder);
    }
    writer.flush().unwrap();
}

#[test]
fn resolved_way_export_matches_sparse_altw_then_export() {
    let invocation_scratch = pbfhogg_test_scratch::scratch();
    let temp = crate::common::test_scratch();
    let input = temp.path().join("input.pbf");
    let located = temp.path().join("located.pbf");
    let direct = temp.path().join("direct.json");
    let join_scratch = temp.path().join("join-scratch");
    std::fs::create_dir(&join_scratch).unwrap();
    write_locate_fixture(&input, 10, false, 1_700_000_000);

    CliInvoker::new(&invocation_scratch)
        .args(["add-locations-to-ways", "--index-type", "sparse", "-o"])
        .arg(&located)
        .arg(&input)
        .assert_success();
    for format in ["geojson", "geojsonseq"] {
        let args = [
            "export",
            "--type",
            "way",
            "--format",
            format,
            "--metadata",
            "--bbox=-1,-1,1,1",
            "--properties=name,building,highway",
        ];
        let staged = CliInvoker::new(&invocation_scratch)
            .args(args)
            .arg(&located)
            .args(["--", "w/highway", "w/building"])
            .assert_success();
        staged.assert_stderr_contains("1 invalid ways");
        let result = CliInvoker::new(&invocation_scratch)
            .args(args)
            .args(["--resolve-way-locations", "--overwrite", "--tmp-dir"])
            .arg(&join_scratch)
            .arg("-o")
            .arg(&direct)
            .arg(&input)
            .args(["--", "w/highway", "w/building"])
            .assert_success();
        assert_eq!(std::fs::read(&direct).unwrap(), staged.stdout);
        assert_eq!(result.stderr, staged.stderr);
        assert!(std::fs::read_dir(&join_scratch).unwrap().next().is_none());
    }
}

#[test]
fn resolved_way_export_refuses_missing_nodes_like_altw_and_before_its_own_refusals() {
    let invocation_scratch = pbfhogg_test_scratch::scratch();
    let temp = crate::common::test_scratch();
    let input = temp.path().join("input.pbf");
    let located = temp.path().join("located.pbf");
    let direct = temp.path().join("direct.json");
    // Export would refuse this timestamp if ALTW let it reach the formatter.
    write_locate_fixture(&input, 10, true, 253_402_300_800);

    let altw = || {
        CliInvoker::new(&invocation_scratch)
            .args(["add-locations-to-ways", "--index-type", "sparse", "-o"])
            .arg(&located)
            .arg(&input)
    };
    let export = || {
        CliInvoker::new(&invocation_scratch)
            .args(["export", "--type", "way", "--resolve-way-locations", "-o"])
            .arg(&direct)
    };
    let refusal = "could not be resolved to a node location";
    let staged = altw().assert_refused(refusal);
    std::fs::write(&direct, "previous output").unwrap();
    let fused = export()
        .args(["--overwrite", "--metadata"])
        .arg(&input)
        .assert_refused(refusal);
    assert_eq!(std::fs::read(&direct).unwrap(), b"previous output");
    // ALTW additionally offers its external index on this sorted input.
    let staged_stderr = staged.stderr_str();
    let direct_stderr = fused.stderr_str();
    let staged_error = staged_stderr.lines().find(|s| s.starts_with("Error:"));
    let direct_error = direct_stderr.lines().find(|s| s.starts_with("Error:"));
    assert!(staged_error.is_some());
    assert_eq!(direct_error, staged_error);
    assert!(!located.exists());

    altw()
        .arg("--ignore-missing-nodes")
        .assert_success()
        .assert_stderr_contains("3 missing locations");
    export()
        .args(["--overwrite", "--ignore-missing-nodes", "--metadata"])
        .arg(&input)
        .assert_refused("outside years 0000 to 9999");
    assert_eq!(std::fs::read(&direct).unwrap(), b"previous output");

    let staged = CliInvoker::new(&invocation_scratch)
        .args(["export", "--type", "way"])
        .arg(&located)
        .args(["--", "w/highway"])
        .assert_success();
    export()
        .args(["--overwrite", "--ignore-missing-nodes"])
        .arg(&input)
        .args(["--", "w/highway"])
        .assert_success()
        .assert_stderr_contains("1 missing locations taken as (0, 0)");
    let bytes = std::fs::read(&direct).unwrap();
    assert_eq!(bytes, staged.stdout);
    assert_eq!(
        features(&bytes)[1]["geometry"]["coordinates"][1],
        serde_json::json!([0, 0])
    );
}

#[test]
fn resolved_way_export_refuses_a_node_off_the_globe_for_selected_ways_only() {
    let invocation_scratch = pbfhogg_test_scratch::scratch();
    let temp = crate::common::test_scratch();
    let input = temp.path().join("input.pbf");
    let direct = temp.path().join("direct.json");
    let located = temp.path().join("located.pbf");
    write_locate_fixture(&input, 900_000_001, false, 1_700_000_000);
    let refusal = "outside the geographic domain";
    CliInvoker::new(&invocation_scratch)
        .args(["add-locations-to-ways", "--index-type", "sparse", "-o"])
        .arg(&located)
        .arg(&input)
        .assert_refused(refusal);
    let export = |expression| {
        CliInvoker::new(&invocation_scratch)
            .args(["export", "--type", "way", "--resolve-way-locations", "-o"])
            .arg(&direct)
            .arg(&input)
            .args(["--", expression])
    };
    export("w/highway").assert_refused(refusal);
    assert!(!direct.exists() && !located.exists());
    export("w/railway").assert_success();
    assert_eq!(std::fs::read(&direct).unwrap(), b"");
}

/// A file whose ways have their locations, and that has lost the nodes: to
/// ignore the missing ones would replace good locations, so that is not the
/// advice, in the export or in add-locations-to-ways.
#[test]
fn missing_nodes_of_located_ways_are_not_advised_away() {
    let invocation_scratch = pbfhogg_test_scratch::scratch();
    let temp = crate::common::test_scratch();
    let input = temp.path().join("input.pbf");
    let located = temp.path().join("located.pbf");
    let out = temp.path().join("out.json");
    write_locate_fixture(&input, 10, false, 1_700_000_000);
    let altw = |input: &Path, output: &Path| {
        CliInvoker::new(&invocation_scratch)
            .args(["add-locations-to-ways", "-o"])
            .arg(output)
            .arg(input)
    };
    altw(&input, &located).assert_success();
    let export = |input: &Path| {
        CliInvoker::new(&invocation_scratch)
            .args(["export", "--type", "way", "--resolve-way-locations", "-o"])
            .arg(&out)
            .arg(input)
    };
    export(&located)
        .assert_refused("could not be resolved to a node location")
        .assert_stderr_contains("leave out --resolve-way-locations")
        .assert_stderr_lacks("pass --ignore-missing-nodes");
    altw(&located, &temp.path().join("again.pbf"))
        .assert_refused("could not be resolved to a node location")
        .assert_stderr_contains("if the ways do have them, as the header says")
        .assert_stderr_lacks("pass --ignore-missing-nodes");

    // Where the ways have none, it is the way to go on.
    write_locate_fixture(&input, 10, true, 1_700_000_000);
    export(&input)
        .assert_refused("could not be resolved to a node location")
        .assert_stderr_contains("pass --ignore-missing-nodes")
        .assert_stderr_lacks("leave out --resolve-way-locations");
}

/// An export whose directory cannot be synced has its output in place, and says
/// what is in it before it fails.
#[cfg(pbfhogg_test_hooks)]
#[test]
fn an_unsynced_export_prints_its_summary() {
    use pbfhogg::test_hooks::PublishFault;

    let invocation_scratch = pbfhogg_test_scratch::scratch();
    let temp = crate::common::test_scratch();
    let input = temp.path().join("input.pbf");
    write_locate_fixture(&input, 10, true, 1_700_000_000);
    let run = |out: &Path, args: &[&str], fault| {
        CliInvoker::new(&invocation_scratch)
            .publish_faults(&[fault])
            .args(["export", "-o"])
            .arg(out)
            .args(args.iter().copied())
            .arg(&input)
            .assert_failed()
    };
    let nodes = ["--type", "node"];
    let ways = [
        "--type",
        "way",
        "--resolve-way-locations",
        "--ignore-missing-nodes",
    ];
    for (name, args) in [("nodes", &nodes[..]), ("ways", &ways[..])] {
        let out = temp.path().join(name);
        let result = run(&out, args, PublishFault::DirSync);
        assert!(out.exists());
        result.assert_stderr_contains("Exported ");
        if name == "ways" {
            result.assert_stderr_contains("3 missing locations taken as (0, 0)");
        }

        // Without an output there is nothing to sum up.
        let out = temp.path().join(format!("{name}-none"));
        let result = run(&out, args, PublishFault::BeforeInstall);
        assert!(!out.exists());
        result.assert_stderr_lacks("Exported ");
    }
}

#[test]
fn resolved_way_export_requires_way_type_output_and_sorted_indexed_input() {
    use crate::common::{FixtureFraming, TestWay, encode_fixture_blocks, frame_fixture_blocks};

    let invocation_scratch = pbfhogg_test_scratch::scratch();
    let temp = crate::common::test_scratch();
    let input = temp.path().join("input.pbf");
    let out = temp.path().join("out.json");
    let export = || {
        CliInvoker::new(&invocation_scratch)
            .arg("export")
            .arg(&input)
    };

    export()
        .args(["--type", "way", "--resolve-way-locations"])
        .assert_usage("--output");
    export()
        .args(["--type", "node,way", "--resolve-way-locations", "-o"])
        .arg(&out)
        .assert_usage("requires --type way");
    export()
        .arg("--ignore-missing-nodes")
        .assert_usage("--resolve-way-locations");

    let blocks = encode_fixture_blocks(
        &[],
        &[TestWay {
            id: 1,
            refs: vec![],
            tags: vec![],
            meta: None,
        }],
        &[],
        None,
    );
    for (framing, refusal) in [
        (FixtureFraming::INDEXED.unsorted(), "Sort.Type_then_ID"),
        (FixtureFraming::NON_INDEXED, "requires blob-level indexdata"),
    ] {
        frame_fixture_blocks(&input, &blocks, framing);
        export()
            .args(["--type", "way", "--resolve-way-locations", "-o"])
            .arg(&out)
            .assert_refused(refusal);
        assert!(!out.exists());
    }
}
