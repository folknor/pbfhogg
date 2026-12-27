//! CLI integration tests - invoke the `pbfhogg` binary via `CliInvoker`.
//!
//! These tests verify that the CLI dispatches correctly, flags are accepted,
//! and feature-gated flags produce clear error messages when the feature is
//! absent at compile time.

use std::path::Path;

use crate::invoker::CliInvoker;
use crate::invoker::{EXIT_FAILED, EXIT_USAGE};

/// Write a minimal valid PBF file using the library API.
fn write_minimal_pbf(path: &Path) {
    write_minimal_pbf_impl(path, false);
}

/// Write a minimal valid PBF with the `Sort.Type_then_ID` header flag set.
/// Required for `renumber` which rejects unsorted input.
fn write_minimal_sorted_pbf(path: &Path) {
    write_minimal_pbf_impl(path, true);
}

fn write_minimal_pbf_impl(path: &Path, sorted: bool) {
    use pbfhogg::Compression;
    use pbfhogg::write::{BlockBuilder, HeaderBuilder, PbfWriter};

    let file = std::fs::File::create(path).expect("create file");
    let mut writer = PbfWriter::new(file, Compression::default());
    let mut hb = HeaderBuilder::new();
    if sorted {
        hb = hb.sorted();
    }
    let header = hb.build().expect("build header");
    writer.write_header(&header).expect("write header");

    let mut bb = BlockBuilder::new();
    bb.add_node(1, 100_000_000, 200_000_000, [("name", "test")], None);
    bb.add_node(2, 110_000_000, 210_000_000, std::iter::empty(), None);
    if let Some(bytes) = bb.take().expect("take") {
        writer.write_primitive_block(bytes).expect("write block");
    }

    bb.add_way(10, [("highway", "path")], &[1, 2], None);
    if let Some(bytes) = bb.take().expect("take") {
        writer.write_primitive_block(bytes).expect("write block");
    }

    writer.flush().expect("flush");
}

// ---------------------------------------------------------------------------
// Basic CLI tests
// ---------------------------------------------------------------------------

#[test]
fn cli_version() {
    let invocation_scratch = pbfhogg_test_scratch::scratch();
    let output = CliInvoker::new(&invocation_scratch).arg("--version").run();
    assert!(output.status.success(), "exit code: {}", output.status);
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(stdout.contains("pbfhogg"), "version output: {stdout}");
}

#[test]
fn cli_help() {
    let invocation_scratch = pbfhogg_test_scratch::scratch();
    let output = CliInvoker::new(&invocation_scratch).arg("--help").run();
    assert!(output.status.success(), "exit code: {}", output.status);
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(stdout.contains("cat"), "help should list cat command");
    assert!(stdout.contains("sort"), "help should list sort command");
}

#[test]
fn cli_cat_passthrough() {
    let invocation_scratch = pbfhogg_test_scratch::scratch();
    let dir = crate::common::test_scratch();
    let input = dir.path().join("input.osm.pbf");
    let output = dir.path().join("output.osm.pbf");

    write_minimal_pbf(&input);

    let result = CliInvoker::new(&invocation_scratch)
        .arg("cat")
        .arg(input.as_os_str())
        .arg("-o")
        .arg(output.as_os_str())
        .run();

    assert!(
        result.status.success(),
        "cat failed: {}",
        String::from_utf8_lossy(&result.stderr)
    );
    assert!(output.exists(), "output file should exist");
    assert!(
        output.metadata().expect("metadata").len() > 0,
        "output should be non-empty"
    );
}

#[test]
fn cli_sort() {
    let invocation_scratch = pbfhogg_test_scratch::scratch();
    let dir = crate::common::test_scratch();
    let input = dir.path().join("input.osm.pbf");
    let output = dir.path().join("output.osm.pbf");

    write_minimal_pbf(&input);

    let result = CliInvoker::new(&invocation_scratch)
        .arg("sort")
        .arg(input.as_os_str())
        .arg("-o")
        .arg(output.as_os_str())
        .run();

    assert!(
        result.status.success(),
        "sort failed: {}",
        String::from_utf8_lossy(&result.stderr)
    );
    assert!(output.exists(), "output file should exist");
}

#[test]
fn cli_inspect() {
    let invocation_scratch = pbfhogg_test_scratch::scratch();
    let dir = crate::common::test_scratch();
    let input = dir.path().join("input.osm.pbf");

    write_minimal_pbf(&input);

    let result = CliInvoker::new(&invocation_scratch)
        .arg("inspect")
        .arg(input.as_os_str())
        .run();

    assert!(
        result.status.success(),
        "inspect failed: {}",
        String::from_utf8_lossy(&result.stderr)
    );
    let stdout = String::from_utf8_lossy(&result.stdout);
    assert!(
        stdout.contains("nodes") || stdout.contains("Node"),
        "inspect should show element info"
    );
}

#[test]
fn cli_check() {
    let invocation_scratch = pbfhogg_test_scratch::scratch();
    let dir = crate::common::test_scratch();
    let input = dir.path().join("input.osm.pbf");

    write_minimal_pbf(&input);

    let result = CliInvoker::new(&invocation_scratch)
        .arg("check")
        .arg(input.as_os_str())
        .run();

    assert!(
        result.status.success(),
        "check failed: {}",
        String::from_utf8_lossy(&result.stderr)
    );
}

/// The default pair takes `--direct-io`: the ID check opens its front read
/// with O_DIRECT, the ref check reads buffered, and nothing is said about
/// the ref check's share, as for `--max-errors`. A filesystem that refuses
/// O_DIRECT answers exit 3 and the test skips. A build without
/// `linux-direct-io` refuses the flag while parsing; where no selected
/// check reads it the refusal is in the flag contract's tables.
#[cfg(feature = "linux-direct-io")]
#[test]
fn cli_check_default_pair_takes_direct_io_without_a_note() {
    let invocation_scratch = pbfhogg_test_scratch::scratch();
    let dir = crate::common::test_scratch();
    let input = dir.path().join("input.osm.pbf");
    write_minimal_pbf(&input);
    let markers = dir.path().join("check.markers");
    std::fs::write(&markers, []).expect("create the marker file");

    let result = CliInvoker::new(&invocation_scratch)
        .marker_fifo(&markers)
        .arg("check")
        .arg(&input)
        .arg("--direct-io")
        .run();
    if result.is_o_direct_unsupported() {
        crate::common::skip("O_DIRECT not supported on this filesystem");
        return;
    }
    let stderr = String::from_utf8_lossy(&result.stderr);
    assert!(result.status.success(), "{stderr}");
    assert!(!stderr.contains("--direct-io"), "{stderr}");
    crate::invoker::assert_direct_opened(&markers, "read");
}

/// `inspect --direct-io` says that its flag had nothing to act on where the
/// answer came from the indexdata, and only there: a decode reads directly, also
/// one that the report falls back to.
#[cfg(feature = "linux-direct-io")]
#[test]
fn cli_inspect_says_where_direct_io_had_no_use() {
    let dir = crate::common::test_scratch();
    let indexed = dir.path().join("indexed.osm.pbf");
    write_minimal_pbf(&indexed);
    let unindexed = dir.path().join("unindexed.osm.pbf");
    let node = crate::common::TestNode {
        id: 1,
        lat: 0,
        lon: 0,
        tags: vec![],
        meta: None,
    };
    crate::common::write_test_pbf_non_indexed(&unindexed, &[node], &[], &[]);
    let empty = dir.path().join("empty.osm.pbf");
    crate::common::write_test_pbf(&empty, &[], &[], &[]);
    let note = "Note: the scan of the blob headers did not use direct I/O";
    for (input, flags, noted) in [
        (&empty, &[][..], true),
        (&indexed, &["--nodes", "--id-ranges"], true),
        (&indexed, &["--nodes"], false),
        (&indexed, &[], true),
        (&indexed, &["--json"], true),
        (&indexed, &["--get", "elements.total"], true),
        (&indexed, &["--extended"], false),
        (&indexed, &["--distrust-metadata"], false),
        (&indexed, &["--get", "data.bbox"], false),
        (&unindexed, &[], false),
        (&unindexed, &["--get", "elements.total"], false),
    ] {
        for direct in [false, true] {
            let invocation_scratch = pbfhogg_test_scratch::scratch();
            let mut run = CliInvoker::new(&invocation_scratch)
                .arg("inspect")
                .arg(input)
                .args(flags);
            if direct {
                run = run.arg("--direct-io");
            }
            let result = run.run();
            if result.is_o_direct_unsupported() {
                crate::common::skip("O_DIRECT not supported on this filesystem");
                return;
            }
            let stderr = result.stderr_str();
            assert!(result.status.success(), "{stderr}");
            assert_eq!(
                stderr.contains(note),
                noted && direct,
                "{flags:?}, direct {direct}: {stderr}"
            );
            assert_eq!(
                stderr.matches("direct I/O").count(),
                usize::from(noted && direct),
                "said once and in one way: {stderr}"
            );
        }
    }
}

// ---------------------------------------------------------------------------
// Renumber CLI
// ---------------------------------------------------------------------------

#[test]
fn cli_renumber() {
    let invocation_scratch = pbfhogg_test_scratch::scratch();
    let dir = crate::common::test_scratch();
    let input = dir.path().join("input.osm.pbf");
    let output = dir.path().join("output.osm.pbf");

    write_minimal_sorted_pbf(&input);

    let result = CliInvoker::new(&invocation_scratch)
        .arg("renumber")
        .arg(input.as_os_str())
        .arg("-o")
        .arg(output.as_os_str())
        .run();

    assert!(
        result.status.success(),
        "renumber failed: {}",
        String::from_utf8_lossy(&result.stderr)
    );
    assert!(output.exists(), "output file should exist");
    let stderr = String::from_utf8_lossy(&result.stderr);
    assert!(
        stderr.contains("Renumbered") && stderr.contains("2 nodes") && stderr.contains("1 ways"),
        "expected element count summary, got: {stderr}"
    );
}

#[test]
fn cli_renumber_honors_explicit_zlib_level_six() {
    use crate::common::adversarial::{locate_blobs, read_bytes_field};

    let invocation_scratch = pbfhogg_test_scratch::scratch();
    let dir = crate::common::test_scratch();
    let input = dir.path().join("input.osm.pbf");
    write_minimal_sorted_pbf(&input);

    for (args, expected_flevel) in [
        (&[][..], 0),
        (&["--compression", "zlib"][..], 2),
        (&["--compression", "zlib:6"][..], 2),
    ] {
        let output = dir.path().join("output.osm.pbf");
        let result = CliInvoker::new(&invocation_scratch)
            .arg("renumber")
            .arg(input.as_os_str())
            .arg("-o")
            .arg(output.as_os_str())
            .args(args.iter().copied())
            .run();
        assert!(
            result.status.success(),
            "renumber {args:?} failed: {}",
            String::from_utf8_lossy(&result.stderr)
        );

        let bytes = std::fs::read(&output).expect("output");
        let frames = locate_blobs(&bytes);
        assert!(frames.len() > 1, "expected data frames");
        for frame in frames {
            let zlib =
                read_bytes_field(&bytes[frame.blob_start..frame.blob_end], 3).expect("zlib_data");
            // The writer's zlib backend emits FLEVEL 0 for level 1 and
            // FLEVEL 2 for level 6, in the high two bits of FLG.
            assert_eq!(zlib[1] >> 6, expected_flevel, "{args:?}");
        }
        std::fs::remove_file(output).expect("remove tested output");
    }
}

#[test]
fn cli_renumber_custom_start_id() {
    let invocation_scratch = pbfhogg_test_scratch::scratch();
    let dir = crate::common::test_scratch();
    let input = dir.path().join("input.osm.pbf");
    let output = dir.path().join("output.osm.pbf");

    write_minimal_sorted_pbf(&input);

    let result = CliInvoker::new(&invocation_scratch)
        .arg("renumber")
        .arg("--start-id")
        .arg("1000,5000,9000")
        .arg(input.as_os_str())
        .arg("-o")
        .arg(output.as_os_str())
        .run();

    assert!(
        result.status.success(),
        "renumber with custom start_id failed: {}",
        String::from_utf8_lossy(&result.stderr)
    );

    // Verify the output by reading it back and checking the first node's id
    // is the requested start_node_id.
    use pbfhogg::{BlobDecode, BlobReader, Element};
    let reader = BlobReader::from_path(&output).expect("open output");
    let mut first_node_id: Option<i64> = None;
    for blob in reader {
        let blob = blob.expect("read blob");
        if let BlobDecode::OsmData(block) = blob.decode().expect("decode") {
            for element in block.elements() {
                match element {
                    Element::DenseNode(dn) => {
                        first_node_id = Some(dn.id());
                        break;
                    }
                    Element::Node(n) => {
                        first_node_id = Some(n.id());
                        break;
                    }
                    _ => {}
                }
            }
        }
        if first_node_id.is_some() {
            break;
        }
    }
    assert_eq!(
        first_node_id,
        Some(1000),
        "first node id should be start_node_id=1000"
    );
}

// ---------------------------------------------------------------------------
// Feature-gated flag tests
// ---------------------------------------------------------------------------

/// When built without `linux-direct-io`, `--direct-io` is refused while the
/// arguments are parsed, with a clear feature error.
#[cfg(not(feature = "linux-direct-io"))]
#[test]
fn cli_direct_io_rejected_without_feature() {
    let invocation_scratch = pbfhogg_test_scratch::scratch();
    let dir = crate::common::test_scratch();
    let input = dir.path().join("input.osm.pbf");
    let output = dir.path().join("output.osm.pbf");

    write_minimal_pbf(&input);

    let result = CliInvoker::new(&invocation_scratch)
        .arg("sort")
        .arg(input.as_os_str())
        .arg("-o")
        .arg(output.as_os_str())
        .arg("--direct-io")
        .run();

    assert_eq!(
        result.status.code(),
        Some(EXIT_USAGE),
        "should fail without linux-direct-io feature"
    );
    let stderr = String::from_utf8_lossy(&result.stderr);
    assert!(
        stderr.contains("direct-io") && stderr.contains("feature"),
        "error should mention missing feature, got: {stderr}"
    );
}

/// When built without `linux-io-uring`, `--io-uring` should fail with a clear error.
#[cfg(not(feature = "linux-io-uring"))]
#[test]
fn cli_io_uring_rejected_without_feature() {
    let invocation_scratch = pbfhogg_test_scratch::scratch();
    let dir = crate::common::test_scratch();
    let input = dir.path().join("input.osm.pbf");
    let output = dir.path().join("output.osm.pbf");

    write_minimal_pbf(&input);

    let result = CliInvoker::new(&invocation_scratch)
        .arg("sort")
        .arg(input.as_os_str())
        .arg("-o")
        .arg(output.as_os_str())
        .arg("--io-uring")
        .run();

    assert_eq!(
        result.status.code(),
        Some(EXIT_USAGE),
        "should fail without linux-io-uring feature"
    );
    let stderr = String::from_utf8_lossy(&result.stderr);
    assert!(
        stderr.contains("io-uring") && stderr.contains("feature"),
        "error should mention missing feature, got: {stderr}"
    );
}

#[test]
fn cli_rejects_ambiguous_inspect_and_missing_extract_region() {
    let invocation_scratch = pbfhogg_test_scratch::scratch();
    for args in [
        vec!["inspect", "first.pbf", "tags", "second.pbf"],
        vec!["inspect"],
        vec!["extract", "input.pbf", "-o", "output.pbf"],
    ] {
        let output = CliInvoker::new(&invocation_scratch).args(&args).run();
        assert_eq!(output.status.code(), Some(EXIT_USAGE), "args: {args:?}");
    }
}

#[test]
fn cli_tags_filter_ambiguous_content_uses_legacy_fallback() {
    let invocation_scratch = pbfhogg_test_scratch::scratch();
    let dir = crate::common::test_scratch();
    for (name, bytes) in [
        ("unknown.pbf", b"not a PBF".as_slice()),
        // No gzip magic: content that sniffs as neither kind, so only the
        // suffix can route it to OSC.
        ("unknown.osc.gz", b"not OSC".as_slice()),
        ("unknown.osc.bz2", b"BZhnot OSC".as_slice()),
    ] {
        let input = dir.path().join(name);
        std::fs::write(&input, bytes).expect("write input");
        let output = CliInvoker::new(&invocation_scratch)
            .arg("tags-filter")
            .arg(&input)
            .arg("name")
            .arg("-o")
            .arg(dir.path().join("out.pbf"))
            .run();
        // The name routes each: a .pbf is read as PBF and refused by the
        // blob reader (2); an OSC name goes to the OSC filter, whose output
        // name check then refuses the .pbf output (64).
        let (code, routed) = if name.ends_with(".pbf") {
            (EXIT_FAILED, "blob header")
        } else {
            (EXIT_USAGE, "OSC output name")
        };
        assert_eq!(
            output.status.code(),
            Some(code),
            "{name}: {}",
            output.stderr_str()
        );
        output.assert_stderr_contains(routed);
        assert!(!String::from_utf8_lossy(&output.stderr).contains("Cannot determine input format"));
    }
}

#[test]
fn cli_tags_filter_unknown_extension_does_not_skip_bom_and_whitespace() {
    let invocation_scratch = pbfhogg_test_scratch::scratch();
    let dir = crate::common::test_scratch();
    let input = dir.path().join("changes.unknown");
    std::fs::write(
        &input,
        b"\xef\xbb\xbf  \n<osmChange version=\"0.6\"></osmChange>",
    )
    .expect("write XML");
    let output = CliInvoker::new(&invocation_scratch)
        .arg("tags-filter")
        .arg(&input)
        .arg("name")
        .arg("-o")
        .arg(dir.path().join("out.osc"))
        .run();
    assert_eq!(output.status.code(), Some(EXIT_FAILED));
    // Read as PBF: the blob reader, not the OSC parser, refuses it.
    output.assert_stderr_contains("blob header is too big");
    assert!(!String::from_utf8_lossy(&output.stderr).contains("Cannot determine input format"));
}

/// The kind sniff reads only a regular file: a stream is routed by its
/// name, and the sniff never opens it as a reader, so the OSC filter gets
/// the stream whole rather than missing the four bytes a sniff took. Linux
/// only: elsewhere the input pin's anchor is a read open, itself a reader.
#[cfg(target_os = "linux")]
#[test]
fn cli_tags_filter_routes_a_stream_by_name_without_reading_it() {
    let _bound = pbfhogg_test_scratch::HangBound::arm(
        pbfhogg::TEST_HANG_BOUND,
        pbfhogg::TEST_HANG_REPORT_GRACE,
        "the OSC FIFO run or its feeder did not end",
    );
    let invocation_scratch = pbfhogg_test_scratch::scratch();
    let dir = crate::common::test_scratch();
    let fifo = crate::common::make_fifo(dir.path(), "changes.osc");
    let feeder = crate::common::FifoFeeder::start(
        &fifo,
        br#"<osmChange version="0.6"><create><node id="7" lat="1.0" lon="2.0" version="1"><tag k="name" v="x"/></node></create></osmChange>"#
            .to_vec(),
    );
    let out = dir.path().join("out.osc");
    let output = CliInvoker::new(&invocation_scratch)
        .arg("tags-filter")
        .arg(&fifo)
        .arg("name")
        .arg("-o")
        .arg(&out)
        .run();
    let fed = feeder.finish();
    assert!(
        output.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(matches!(fed, crate::common::Fed::Wrote(Ok(()))));
    let written = std::fs::read_to_string(&out).expect("read output");
    assert!(written.contains(r#"id="7""#), "output: {written}");
}

#[test]
fn cli_diff_quiet_osc_without_output_retains_error() {
    let invocation_scratch = pbfhogg_test_scratch::scratch();
    let output = CliInvoker::new(&invocation_scratch)
        .args(["diff", "old.pbf", "new.pbf", "--format", "osc", "-q"])
        .run();
    assert_eq!(output.status.code(), Some(EXIT_USAGE));
    assert!(
        String::from_utf8_lossy(&output.stderr).contains("--output is required with --format osc")
    );
}

#[cfg(unix)]
#[test]
fn cli_check_json_preserves_non_utf8_filename_lossily() {
    let invocation_scratch = pbfhogg_test_scratch::scratch();
    use std::os::unix::ffi::OsStringExt;
    let dir = crate::common::test_scratch();
    let name = std::ffi::OsString::from_vec(b"actual-\xff.pbf".to_vec());
    let input = dir.path().join(&name);
    write_minimal_pbf(&input);
    let output = CliInvoker::new(&invocation_scratch)
        .arg("check")
        .arg(&input)
        .args(["--ids", "--json"])
        .run();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let json: serde_json::Value = serde_json::from_slice(&output.stdout).expect("JSON");
    assert!(json.to_string().contains(name.to_string_lossy().as_ref()));
    assert!(!json.to_string().contains("input.osm.pbf"));
}

/// `check --ids` judges type order on a file without indexdata: a blob
/// whose way group precedes its node group fails it (exit 1, the inversion
/// named), and the same groups in order pass (exit 0).
#[test]
fn cli_check_ids_fails_an_unindexed_file_out_of_type_order() {
    let invocation_scratch = pbfhogg_test_scratch::scratch();
    use crate::common::groups::{Field, block, write_unindexed_blocks};

    let dir = crate::common::test_scratch();
    let ways: &[Field<'_>] = &[Field::Ways(&[10])];
    let nodes: &[Field<'_>] = &[Field::Dense(&[1])];
    for (name, groups, code, needle) in [
        ("disordered", [ways, nodes], 1, "type order: node after way"),
        ("ordered", [nodes, ways], 0, "ID integrity: OK"),
    ] {
        let input = dir.path().join(format!("{name}.osm.pbf"));
        write_unindexed_blocks(&input, &[block(&groups)]);
        let output = CliInvoker::new(&invocation_scratch)
            .arg("check")
            .arg(&input)
            .arg("--ids")
            .run();
        let stdout = String::from_utf8_lossy(&output.stdout);
        assert_eq!(
            output.status.code(),
            Some(code),
            "{name}: {stdout}{}",
            String::from_utf8_lossy(&output.stderr)
        );
        assert!(stdout.contains(needle), "{name}: {stdout}");
    }
}

#[test]
fn cli_osc_outputs_are_plain_under_osc_and_keep_metadata() {
    let invocation_scratch = pbfhogg_test_scratch::scratch();
    let dir = crate::common::test_scratch();
    let input = dir.path().join("input.osc");
    std::fs::write(&input, b"<osmChange version=\"0.6\"><create><node id=\"7\" lat=\"1\" lon=\"2\" timestamp=\"yesterday\" changeset=\"no\" uid=\"&#48;\" visible=\"False\"><tag k=\"name\" v=\"test\"/></node></create></osmChange>").expect("XML");
    for command in ["tags-filter", "merge-changes"] {
        let output = dir.path().join(format!("{command}.osc"));
        let mut cli = CliInvoker::new(&invocation_scratch)
            .arg(command)
            .arg(&input);
        if command == "tags-filter" {
            cli = cli.args(["--input-kind", "osc", "name"]);
        }
        let result = cli.arg("-o").arg(&output).run();
        assert!(
            result.status.success(),
            "{}",
            String::from_utf8_lossy(&result.stderr)
        );
        let bytes = std::fs::read(&output).expect("output");
        assert!(!bytes.starts_with(b"\x1f\x8b"), "{command}: .osc is plain");
        let xml = String::from_utf8(bytes).expect("XML");
        for attribute in [
            "timestamp=\"yesterday\"",
            "changeset=\"no\"",
            "uid=\"0\"",
            "visible=\"False\"",
        ] {
            assert!(xml.contains(attribute), "{xml}");
        }
    }
}

#[cfg(unix)]
#[test]
fn cli_merge_changes_non_utf8_osc_gz_path_is_gzipped() {
    let invocation_scratch = pbfhogg_test_scratch::scratch();
    use std::os::unix::ffi::OsStrExt;
    let dir = crate::common::test_scratch();
    let input = dir.path().join("input.osc");
    std::fs::write(&input, b"<osmChange version=\"0.6\"></osmChange>").expect("XML");
    for simplify in [false, true] {
        let output = dir
            .path()
            .join(std::ffi::OsStr::from_bytes(b"invalid-\xff.osc.gz"));
        // Both passes write the same name; the second replaces the first.
        let mut cli = CliInvoker::new(&invocation_scratch)
            .arg("merge-changes")
            .arg(&input)
            .arg("-o")
            .arg(&output)
            .arg("--overwrite");
        if simplify {
            cli = cli.arg("--simplify");
        }
        let result = cli.run();
        assert!(
            result.status.success(),
            "{}",
            String::from_utf8_lossy(&result.stderr)
        );
        let bytes = std::fs::read(&output).expect("output");
        assert!(bytes.starts_with(b"\x1f\x8b"), "simplify={simplify}");
    }
}

#[cfg(unix)]
#[test]
fn cli_osc_counters_keep_historical_name_and_per_file_values() {
    let invocation_scratch = pbfhogg_test_scratch::scratch();
    let dir = crate::common::test_scratch();
    let input = dir.path().join("input.osc");
    let base = dir.path().join("base.pbf");
    write_minimal_sorted_pbf(&base);
    std::fs::write(&input, b"<osmChange version=\"0.6\"></osmChange>").expect("XML");
    for command in ["merge-changes", "tags-filter", "apply-changes"] {
        let markers = dir.path().join(format!("{command}.markers"));
        std::fs::write(&markers, []).expect("markers");
        let cli = CliInvoker::new(&invocation_scratch)
            .marker_fifo(&markers)
            .arg(command);
        let cli = match command {
            "apply-changes" => cli.arg(&base).arg(&input),
            "tags-filter" => cli.arg(&input).args(["--input-kind", "osc", "name"]),
            _ => cli.arg(&input).arg(&input),
        };
        let result = cli
            .arg("-o")
            .arg(dir.path().join(format!("{command}-out.osc")))
            .run();
        assert!(
            result.status.success(),
            "{}",
            String::from_utf8_lossy(&result.stderr)
        );
        let events = std::fs::read_to_string(&markers).expect("markers");
        let values: Vec<_> = events
            .lines()
            .filter_map(|line| {
                line.split_once("@merge_changes_decompress_ns=")
                    .map(|(_, value)| value)
            })
            .collect();
        assert_eq!(
            values.len(),
            if command == "merge-changes" { 2 } else { 1 },
            "{events}"
        );
        // The historical timer includes reader work even for plain XML. Every
        // input emits its own sample, rather than a command-specific total.
        assert!(
            values.iter().all(|value| value.parse::<u64>().is_ok()),
            "{events}"
        );
        assert!(!events.contains("apply_changes_osc_decompress_ns"));
        assert!(!events.contains("tags_filter_osc_decompress_ns"));
    }
}
