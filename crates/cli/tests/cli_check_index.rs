//! `pbfhogg check --index`: the verification half of the blob-metadata trust
//! boundary.
//!
//! Every fast path in the crate believes `BlobHeader.indexdata` and
//! `BlobHeader.tagdata` without checking them, and `degrade
//! --corrupt-indexdata` / `--corrupt-indexdata-kind` / `--corrupt-tagdata`
//! exist to manufacture files whose hints are well-formed and false.
//! `check --index` is the other side.
//!
//! Every detection test here is paired with an honest-file counterpart run
//! through the identical assertions, because a verifier that reports a
//! violation on everything would pass every detection test on its own. The
//! honest half is the one that fails when the check is over-eager - which is
//! exactly what happened during development: an earlier draft treated a v1
//! index's absent bbox as a violation and reported all 6562 node blobs of the
//! real Denmark extract as lying.
//!
//! Exit codes matter as much as the text: exit 1 is "I ran, and the answer is
//! no", exit 2 is "I could not run". A verifier that conflates them is useless
//! in a script.

use std::path::Path;

use crate::common::{
    TestNode, TestRelation, TestWay, generate_nodes, generate_relations, generate_ways,
    write_indexed_pbf, write_multi_block_test_pbf,
};
use crate::invoker::CliInvoker;
use crate::invoker::EXIT_ANSWER_NEGATIVE;

/// A multi-blob fixture carrying tags on several distinct blobs across all
/// three element kinds, so both the indexdata and the tagdata checks have more
/// than one blob to disagree about.
fn write_fixture(
    path: &Path,
) -> (
    Vec<TestNode<'static>>,
    Vec<TestWay<'static>>,
    Vec<TestRelation<'static>>,
) {
    let mut nodes = generate_nodes(60, 1);
    nodes[0].tags = vec![("place", "city"), ("name", "Origo")];
    nodes[7].tags = vec![("amenity", "cafe")];
    nodes[42].tags = vec![("highway", "bus_stop")];
    let mut ways = generate_ways(12, 1, 3, 1);
    ways[0].tags = vec![("highway", "residential")];
    let mut rels = generate_relations(6, 1, 2, 1);
    rels[0].tags = vec![("type", "route")];
    write_multi_block_test_pbf(path, &nodes, &ways, &rels, 20);
    (nodes, ways, rels)
}

fn check_index(path: &Path) -> crate::invoker::CliOutput {
    let invocation_scratch = pbfhogg_test_scratch::scratch();
    CliInvoker::new(&invocation_scratch)
        .arg("check")
        .arg("--index")
        .arg(path)
        .run()
}

/// Run `degrade` with one corruption flag and return the corrupted file's path.
fn degrade_with(dir: &Path, input: &Path, flag: &str, name: &str) -> std::path::PathBuf {
    let invocation_scratch = pbfhogg_test_scratch::scratch();
    let out = dir.join(name);
    CliInvoker::new(&invocation_scratch)
        .arg("degrade")
        .arg(input)
        .arg("-o")
        .arg(&out)
        .arg(flag)
        .assert_success();
    out
}

// ---------------------------------------------------------------------------
// The honest baseline
// ---------------------------------------------------------------------------

/// The single most important test in this file: an honest file must pass.
///
/// It is the counterpart to every detection below, and the one that catches a
/// check that has become over-eager. A `check --index` that reports a lie on a
/// file this crate itself just wrote is worse than no check at all.
#[test]
fn an_honest_file_passes_and_exits_zero() {
    let dir = crate::common::test_scratch();
    let input = dir.path().join("honest.osm.pbf");
    write_fixture(&input);

    let out = check_index(&input);
    assert!(
        out.status.success(),
        "a file pbfhogg wrote itself must verify clean; stdout:\n{}\nstderr:\n{}",
        out.stdout_str(),
        out.stderr_str(),
    );
    let stdout = out.stdout_str();
    assert!(
        stdout.contains("OK"),
        "the passing summary must say so: {stdout}"
    );
    // The fixture is multi-blob and indexed; a check that silently examined
    // zero blobs would also "pass".
    assert!(
        !stdout.contains("Blobs: 0 "),
        "the check must actually have looked at blobs: {stdout}"
    );
    assert!(
        stdout.contains("with indexdata"),
        "the summary must report how many blobs carried indexdata: {stdout}"
    );
}

/// Repack uses BlockBuilder's precomputed tagdata instead of the writer's
/// fallback payload scan, so this verifies the producer path in question.
#[test]
fn repacked_empty_tag_key_passes_index_check() {
    let invocation_scratch = pbfhogg_test_scratch::scratch();
    let dir = crate::common::test_scratch();
    let input = dir.path().join("in.osm.pbf");
    let repacked = dir.path().join("repacked.osm.pbf");
    let nodes = [TestNode {
        id: 1,
        lat: 0,
        lon: 0,
        tags: vec![("", "empty-key")],
        meta: None,
    }];
    write_indexed_pbf(&input, &nodes, &[], &[]);

    CliInvoker::new(&invocation_scratch)
        .arg("repack")
        .arg(&input)
        .arg("-o")
        .arg(&repacked)
        .assert_success();

    let out = check_index(&repacked);
    assert!(
        out.status.success(),
        "repack must retain the empty key in its precomputed tagdata; stdout:\n{}\nstderr:\n{}",
        out.stdout_str(),
        out.stderr_str(),
    );
}

/// A file with no indexdata at all makes no claims, so it cannot lie.
///
/// Every third-party PBF is this file. Reporting it would make `check --index`
/// useless on exactly the inputs most worth checking.
#[test]
fn a_file_that_makes_no_claims_passes() {
    let invocation_scratch = pbfhogg_test_scratch::scratch();
    let dir = crate::common::test_scratch();
    let input = dir.path().join("in.osm.pbf");
    let stripped = dir.path().join("stripped.osm.pbf");
    write_fixture(&input);
    let stripped = {
        CliInvoker::new(&invocation_scratch)
            .arg("degrade")
            .arg(&input)
            .arg("-o")
            .arg(&stripped)
            .arg("--strip-indexdata")
            .arg("--strip-tagdata")
            .assert_success();
        stripped
    };

    let out = check_index(&stripped);
    assert!(
        out.status.success(),
        "a PBF carrying no sidecar metadata has nothing to be wrong about; \
         stdout:\n{}",
        out.stdout_str(),
    );
    assert!(
        out.stdout_str().contains("0 with indexdata")
            && out
                .stdout_str()
                .contains("OK (no indexdata claims to verify)"),
        "and the summary should say the claims are absent: {}",
        out.stdout_str()
    );
}

/// Coverage is a file-level contract even when the missing index could not
/// describe the payload. Exercise both orders and an interior gap, with a
/// wholly unindexed counterpart for each shape.
#[test]
fn unindexable_blobs_without_indexdata_violate_partial_coverage() {
    let invocation_scratch = pbfhogg_test_scratch::scratch();
    let dir = crate::common::test_scratch();
    let input = dir.path().join("coverage.osm.pbf");
    let mut nodes = generate_nodes(6, 1);
    for node in &mut nodes {
        node.tags.clear();
    }
    write_multi_block_test_pbf(&input, &nodes, &[], &[], 2);
    let stripped = degrade_with(dir.path(), &input, "--strip-tagdata", "no-tags.osm.pbf");
    let pbf = std::fs::read(&stripped).expect("read fixture");
    assert_eq!(crate::common::adversarial::locate_blobs(&pbf).len(), 4);

    // An empty PrimitiveBlock with the required string table and no groups.
    let empty = vec![0x0a, 0x02, 0x0a, 0x00];
    for payload in [empty, mixed_kind_block()] {
        for blob in 1..=3 {
            let rewritten = crate::common::adversarial::mutate_blob_payload(&pbf, blob, |bytes| {
                *bytes = payload.clone();
            });
            let partial = crate::common::adversarial::mutate_blob_header_indexdata(
                &rewritten,
                blob,
                Vec::clear,
            );
            let offset = crate::common::adversarial::locate_blobs(&partial)[blob].frame_start;
            std::fs::write(&input, &partial).expect("write partial fixture");
            let out = CliInvoker::new(&invocation_scratch)
                .args(["check", "--index", "--json"])
                .arg(&input)
                .run();
            assert_eq!(
                out.status.code(),
                Some(EXIT_ANSWER_NEGATIVE),
                "{}",
                out.stderr_str()
            );
            let json: serde_json::Value = serde_json::from_str(&out.stdout_str()).expect("JSON");
            let report = &json["index"];
            assert_eq!(report["blobs_unindexable"], 1);
            assert_eq!(report["total_violations"], 1);
            let violations = report["violations"].as_array().expect("violations");
            assert_eq!(violations.len(), 1);
            // The number every other message gives the blob: the header is 0.
            assert_eq!(violations[0]["blob"], blob);
            assert_eq!(violations[0]["offset"], offset);
            assert!(
                violations[0]["detail"]
                    .as_str()
                    .expect("detail")
                    .contains("partially indexed")
            );

            let unindexed = (1..=3).fold(partial, |bytes, at| {
                crate::common::adversarial::mutate_blob_header_indexdata(&bytes, at, Vec::clear)
            });
            std::fs::write(&input, unindexed).expect("write unindexed fixture");
            let out = check_index(&input);
            assert!(out.status.success(), "{}", out.stdout_str());
        }
    }
}

/// Presence counts include malformed claims, and file coverage stays visible
/// even when per-blob findings have already filled the report cap.
#[test]
fn partial_index_remains_visible_under_a_cap_and_counts_unreadable_claims() {
    let invocation_scratch = pbfhogg_test_scratch::scratch();
    let dir = crate::common::test_scratch();
    let input = dir.path().join("in.osm.pbf");
    write_fixture(&input);
    let pbf = std::fs::read(&input).expect("read fixture");
    let malformed = crate::common::adversarial::mutate_blob_header_indexdata(&pbf, 1, |index| {
        *index = vec![255];
    });
    let partial =
        crate::common::adversarial::mutate_blob_header_indexdata(&malformed, 2, Vec::clear);
    std::fs::write(&input, partial).expect("write fixture");
    let out = CliInvoker::new(&invocation_scratch)
        .args(["check", "--index", "--json", "--max-errors", "1"])
        .arg(&input)
        .run();
    assert_eq!(out.status.code(), Some(EXIT_ANSWER_NEGATIVE));
    let json: serde_json::Value = serde_json::from_str(&out.stdout_str()).expect("JSON");
    let report = &json["index"];
    assert_eq!(
        report["blobs_with_indexdata"].as_u64(),
        report["blobs"].as_u64().map(|count| count - 1)
    );
    assert!(report["total_violations"].as_u64().expect("count") >= 2);
    let violations = report["violations"].as_array().expect("violations");
    assert_eq!(violations.len(), 1);
    assert!(
        violations[0]["detail"]
            .as_str()
            .expect("detail")
            .contains("partially indexed")
    );
    let uncapped = check_index(&input);
    assert!(uncapped.stdout_str().contains("not a readable blob index"));
}

// ---------------------------------------------------------------------------
// The three corruption modes
// ---------------------------------------------------------------------------

/// `--corrupt-indexdata` inflates `count` and `max_id` by 1 000 000 on every
/// blob, through the real encoder, so what lands on the wire is a valid index
/// that lies. `check --index` must catch both fields.
#[test]
fn an_inflated_count_and_id_range_are_detected() {
    let dir = crate::common::test_scratch();
    let input = dir.path().join("in.osm.pbf");
    write_fixture(&input);
    let corrupt = degrade_with(dir.path(), &input, "--corrupt-indexdata", "count.osm.pbf");

    let out = check_index(&corrupt);
    assert_eq!(
        out.status.code(),
        Some(EXIT_ANSWER_NEGATIVE),
        "a detected lie is a negative answer (exit 1), not a failure to run \
         (exit 2); stdout:\n{}\nstderr:\n{}",
        out.stdout_str(),
        out.stderr_str(),
    );
    let stdout = out.stdout_str();
    assert!(
        stdout.contains("elements, blob holds"),
        "the inflated count must be reported: {stdout}"
    );
    assert!(
        stdout.contains("max_id"),
        "the widened max_id must be reported: {stdout}"
    );
    assert!(
        stdout.contains("FAILED"),
        "the summary must say the file failed: {stdout}"
    );
}

/// `--corrupt-indexdata-kind` rotates node -> way -> relation -> node and
/// leaves every other field honest. The kind is what per-kind blob schedules
/// select on, so this is the corruption that makes a consumer skip a blob
/// outright rather than merely misreport it.
#[test]
fn a_rotated_element_kind_is_detected() {
    let dir = crate::common::test_scratch();
    let input = dir.path().join("in.osm.pbf");
    write_fixture(&input);
    let corrupt = degrade_with(
        dir.path(),
        &input,
        "--corrupt-indexdata-kind",
        "kind.osm.pbf",
    );

    let out = check_index(&corrupt);
    assert_eq!(out.status.code(), Some(EXIT_ANSWER_NEGATIVE));
    let stdout = out.stdout_str();
    assert!(
        stdout.contains("claims kind"),
        "the rotated kind must be reported as such: {stdout}"
    );
    // The rotation leaves count and ID range honest, so a check that reported
    // those too would be reporting something it did not observe.
    assert!(
        !stdout.contains("elements, blob holds"),
        "--corrupt-indexdata-kind leaves the count honest; reporting a count \
         violation means the comparison is not field-specific: {stdout}"
    );
}

/// `--corrupt-tagdata` replaces every blob's tag key set with a single key that
/// no blob of this fixture has. The keys the blob really carries therefore
/// vanish from the index, which is the shape that makes `tags-filter` skip a
/// blob holding matches.
#[test]
fn a_replaced_tag_key_set_is_detected() {
    let dir = crate::common::test_scratch();
    let input = dir.path().join("in.osm.pbf");
    write_fixture(&input);
    let corrupt = degrade_with(dir.path(), &input, "--corrupt-tagdata", "tags.osm.pbf");

    let out = check_index(&corrupt);
    assert_eq!(out.status.code(), Some(EXIT_ANSWER_NEGATIVE));
    let stdout = out.stdout_str();
    assert!(
        stdout.contains("tagdata omits"),
        "the keys the blob really carries are missing from the index, and that \
         is the half that costs matches: {stdout}"
    );
    assert!(
        stdout.contains("tagdata lists"),
        "the bogus key the blob does not carry must also be reported: {stdout}"
    );
    // The payload is untouched by --corrupt-tagdata, so nothing about the
    // element index should be wrong.
    assert!(
        !stdout.contains("claims kind"),
        "--corrupt-tagdata does not touch indexdata: {stdout}"
    );
}

/// The key that `--corrupt-tagdata` writes is fixed and the payload is not
/// looked at, so the index of a blob with that key and no other comes out true.
/// That is documented, not a promise broken.
#[test]
fn a_tag_key_set_of_the_corrupting_key_alone_comes_out_true() {
    let dir = crate::common::test_scratch();
    let input = dir.path().join("in.osm.pbf");
    let node = TestNode {
        id: 1,
        lat: 0,
        lon: 0,
        tags: vec![("pbfhogg:degrade:no-such-key", "yes")],
        meta: None,
    };
    write_multi_block_test_pbf(&input, &[node], &[], &[], 20);
    let same = degrade_with(dir.path(), &input, "--corrupt-tagdata", "same.osm.pbf");
    // No index at all would come out true as well.
    assert_eq!(crate::common::count_tagdata_blobs(&same), 1);
    let out = check_index(&same);
    assert!(out.status.success(), "{}", out.stdout_str());
}

// ---------------------------------------------------------------------------
// Claims the verifier cannot read
// ---------------------------------------------------------------------------

/// Indexdata that is present but unreadable must be reported, not read as
/// absent.
///
/// The raw-frame walk deserializes the raw field into an `Option<BlobIndex>`, so
/// unreadable bytes arrive at the comparison as `None` - indistinguishable,
/// there, from a file that carries no indexdata at all. The verifier therefore
/// silently passed the one input it most obviously has to reject, and did so in
/// both directions: a bad version byte (right length, unreadable content) and
/// an unrecognised length (dropped by the wire parser before the index code
/// ever sees it).
#[test]
fn indexdata_that_cannot_be_read_is_reported_rather_than_ignored() {
    let dir = crate::common::test_scratch();
    let input = dir.path().join("in.osm.pbf");
    write_fixture(&input);
    let pbf = std::fs::read(&input).expect("read fixture");

    // Shape 1: a 42-byte index with a version byte no reader knows.
    let bad_version = dir.path().join("badversion.osm.pbf");
    std::fs::write(
        &bad_version,
        crate::common::adversarial::mutate_blob_header_indexdata(&pbf, 1, |ix| {
            assert!(!ix.is_empty(), "fixture blob 1 must carry indexdata");
            ix[0] = 0xEE;
        }),
    )
    .expect("write");
    let out = check_index(&bad_version);
    assert_eq!(
        out.status.code(),
        Some(EXIT_ANSWER_NEGATIVE),
        "an unreadable indexdata is a false claim, not an absent one; \
         stdout:\n{}\nstderr:\n{}",
        out.stdout_str(),
        out.stderr_str(),
    );
    assert!(
        out.stdout_str().contains("not a readable blob index"),
        "and it must say so: {}",
        out.stdout_str()
    );

    // Shape 2: a length neither 26 nor 42. This one never reaches the index
    // code at all - `WireBlobHeader::parse` drops it and warns once - so it
    // needs the presence flag rather than the parsed value to be caught.
    let bad_len = dir.path().join("badlen.osm.pbf");
    std::fs::write(
        &bad_len,
        crate::common::adversarial::mutate_blob_header_indexdata(&pbf, 1, |ix| {
            ix.truncate(7);
        }),
    )
    .expect("write");
    assert_eq!(
        check_index(&bad_len).status.code(),
        Some(EXIT_ANSWER_NEGATIVE),
        "an indexdata of unrecognised length is still a claim the file \
         cannot back up"
    );

    // Paired counterpart: the same rewrite machinery, leaving the bytes
    // alone, must still verify clean. Without this, "report everything that
    // went through the mutator" would pass both assertions above.
    let untouched = dir.path().join("untouched.osm.pbf");
    std::fs::write(
        &untouched,
        crate::common::adversarial::mutate_blob_header_indexdata(&pbf, 1, |_ix| {}),
    )
    .expect("write");
    let out = check_index(&untouched);
    assert!(
        out.status.success(),
        "a byte-identical rewrite must verify clean; stdout:\n{}",
        out.stdout_str()
    );
}

/// Append a top-level `lat_offset` (PrimitiveBlock field 19) to a payload. The
/// last occurrence wins, for the scan and the decoder alike.
fn with_lat_offset(payload: &mut Vec<u8>, offset: i64) {
    payload.extend_from_slice(&[0x98, 0x01]);
    crate::common::adversarial::write_varint(payload, offset.cast_unsigned());
}

/// A stored bbox over a node whose coordinate lies outside the `i32`
/// decimicrodegree range is false: no box contains such a coordinate, and at
/// this offset the decoder wraps it to a position the box need not cover. The scan has no box
/// for the blob; the check used to compare boxes only when both existed and
/// passed it, while `sort`'s merge engine already refused to keep it.
#[test]
fn a_stored_bbox_over_out_of_range_coordinates_is_reported() {
    let dir = crate::common::test_scratch();
    let input = dir.path().join("in.osm.pbf");
    write_fixture(&input);
    let pbf = std::fs::read(&input).expect("read fixture");

    // Blob 1 is the first node blob; its header keeps the bbox pbfhogg wrote.
    let far = dir.path().join("far.osm.pbf");
    std::fs::write(
        &far,
        crate::common::adversarial::mutate_blob_payload(&pbf, 1, |p| {
            with_lat_offset(p, i64::MAX);
        }),
    )
    .expect("write");
    let out = check_index(&far);
    let stdout = out.stdout_str();
    assert_eq!(
        out.status.code(),
        Some(EXIT_ANSWER_NEGATIVE),
        "stdout:\n{stdout}\nstderr:\n{}",
        out.stderr_str(),
    );
    assert!(
        stdout.contains("outside the decimicrodegree range"),
        "the report must name the out-of-range coordinates: {stdout}"
    );

    // Paired counterpart: the same payload rewrite with an offset of zero is
    // the honest file, and must verify clean.
    let zero = dir.path().join("zero.osm.pbf");
    std::fs::write(
        &zero,
        crate::common::adversarial::mutate_blob_payload(&pbf, 1, |p| with_lat_offset(p, 0)),
    )
    .expect("write");
    let out = check_index(&zero);
    assert!(
        out.status.success(),
        "an explicit zero offset changes no coordinate; stdout:\n{}",
        out.stdout_str()
    );
}

/// A valid tag index over a blob that cannot be indexed is a lie with a
/// consumer, and must be reported even when indexdata is absent.
///
/// The scanner sees both kinds and returns `None` for the mixed group.
/// The verifier used to return quietly on that `None`, on
/// the reasoning that the indexdata check would have fired anyway - which is
/// false whenever tagdata is present alone, and which left the exact
/// silently-wrong-output path this command was built to close: a mixed-kind
/// blob carrying `amenity`, a valid-looking tag index that omits it,
/// `check --index` saying OK, and `tags-filter -e amenity=cafe` skipping the
/// blob on the strength of that index.
#[test]
fn a_tag_index_over_an_unindexable_blob_is_reported() {
    let dir = crate::common::test_scratch();
    let input = dir.path().join("in.osm.pbf");
    write_fixture(&input);
    let pbf = std::fs::read(&input).expect("read fixture");
    // The relation blob is last, and the fixture gives its first relation a
    // tag, so pbfhogg wrote it a real tag index.
    let last = crate::common::adversarial::locate_blobs(&pbf).len() - 1;

    // Replace the payload with a group holding both a Way and a Relation,
    // preserving the header's tagdata, then drop the indexdata so the tagdata
    // claim is the only one left standing.
    let mixed = crate::common::adversarial::mutate_blob_payload(&pbf, last, |payload| {
        *payload = mixed_kind_block();
    });
    let mixed = crate::common::adversarial::mutate_blob_header_indexdata(&mixed, last, Vec::clear);
    let mixed_path = dir.path().join("mixed.osm.pbf");
    std::fs::write(&mixed_path, &mixed).expect("write");

    let out = check_index(&mixed_path);
    let stdout = out.stdout_str();
    assert_eq!(
        out.status.code(),
        Some(EXIT_ANSWER_NEGATIVE),
        "a tag index over a blob no tag index can describe must fail the \
         check; stdout:\n{stdout}\nstderr:\n{}",
        out.stderr_str(),
    );
    assert!(
        stdout.contains("tagdata is present for a blob that cannot be indexed"),
        "and the report must name the tagdata, since the indexdata was \
         removed and cannot be what fired: {stdout}"
    );

    // Paired counterpart: the identical rewrite path, with the payload left
    // alone, must verify clean. A file without indexdata is legal - it is what
    // every third-party PBF looks like - so nothing here should be reported.
    // Every data blob is stripped, not just the last: a file indexed on some
    // blobs and not others is partially indexed, which is its own violation.
    let stripped = (1..=last).fold(pbf.clone(), |bytes, blob| {
        crate::common::adversarial::mutate_blob_header_indexdata(&bytes, blob, Vec::clear)
    });
    let stripped_path = dir.path().join("stripped-index.osm.pbf");
    std::fs::write(&stripped_path, &stripped).expect("write");
    let out = check_index(&stripped_path);
    assert!(
        out.status.success(),
        "removing an index is not a lie about the blob; stdout:\n{}",
        out.stdout_str()
    );
}

/// A `PrimitiveBlock` whose one group carries both a Way (field 3) and a
/// Relation (field 4). Only the relation carries `amenity`.
fn mixed_kind_block() -> Vec<u8> {
    let mut st = Vec::new();
    for s in [
        b"".as_slice(),
        b"highway".as_slice(),
        b"amenity".as_slice(),
        b"cafe".as_slice(),
    ] {
        st.push(0x0A);
        st.push(u8::try_from(s.len()).expect("short string"));
        st.extend_from_slice(s);
    }
    let way = [0x08u8, 0x01, 0x12, 0x01, 0x01, 0x1A, 0x01, 0x03];
    let rel = [0x08u8, 0x01, 0x12, 0x01, 0x02, 0x1A, 0x01, 0x03];
    let mut group = Vec::new();
    group.push(0x1A);
    group.push(u8::try_from(way.len()).expect("short message"));
    group.extend_from_slice(&way);
    group.push(0x22);
    group.push(u8::try_from(rel.len()).expect("short message"));
    group.extend_from_slice(&rel);

    let mut block = Vec::new();
    block.push(0x0A);
    block.push(u8::try_from(st.len()).expect("short string table"));
    block.extend_from_slice(&st);
    block.push(0x12);
    block.push(u8::try_from(group.len()).expect("short group"));
    block.extend_from_slice(&group);
    block
}

// ---------------------------------------------------------------------------
// Selector plumbing
// ---------------------------------------------------------------------------

/// `--index` is a selector like `--ids` and `--refs`, and it is deliberately
/// NOT in the default set: a bare `check` must not silently start decompressing
/// the entire file.
#[test]
fn index_is_opt_in_and_a_bare_check_does_not_run_it() {
    let invocation_scratch = pbfhogg_test_scratch::scratch();
    let dir = crate::common::test_scratch();
    let input = dir.path().join("in.osm.pbf");
    write_fixture(&input);
    let corrupt = degrade_with(dir.path(), &input, "--corrupt-indexdata", "count.osm.pbf");

    // A bare `check` on the corrupted file must not report the metadata lie -
    // it does not look. (It also must not fail for some other reason: the
    // payload is byte-identical to the honest fixture.)
    let bare = CliInvoker::new(&invocation_scratch)
        .arg("check")
        .arg(&corrupt)
        .run();
    assert!(
        bare.status.success(),
        "a bare check runs --ids and --refs only, and the payload is honest; \
         stdout:\n{}\nstderr:\n{}",
        bare.stdout_str(),
        bare.stderr_str(),
    );
    assert!(
        !bare.stdout_str().contains("Blob metadata"),
        "the index check must not run unless asked: {}",
        bare.stdout_str()
    );

    // And the same file with --index does report it, so the assertion above is
    // about the selector rather than about the fixture being clean.
    assert_eq!(
        check_index(&corrupt).status.code(),
        Some(EXIT_ANSWER_NEGATIVE)
    );
}

/// `--index` selects, so it suppresses the default `--ids` + `--refs` pair.
#[test]
fn index_alone_runs_only_the_index_check() {
    let invocation_scratch = pbfhogg_test_scratch::scratch();
    let dir = crate::common::test_scratch();
    let input = dir.path().join("in.osm.pbf");
    write_fixture(&input);

    let out = check_index(&input).stdout_str();
    assert!(
        out.contains("Blob metadata"),
        "the index summary must be present: {out}"
    );
    assert!(
        !out.contains("Verify IDs"),
        "--index must suppress the default --ids check: {out}"
    );
    assert!(
        !out.contains("Referential integrity"),
        "--index must suppress the default --refs check: {out}"
    );

    // Counterpart: asking for both runs both, so the suppression above is the
    // selector working rather than the index check having replaced them.
    let both = CliInvoker::new(&invocation_scratch)
        .arg("check")
        .arg("--index")
        .arg("--refs")
        .arg(&input)
        .assert_success()
        .stdout_str();
    assert!(both.contains("Blob metadata"), "{both}");
    assert!(both.contains("Referential integrity"), "{both}");
}

/// The JSON surface carries the same verdict as the human one.
#[test]
fn json_output_reports_the_verdict_and_the_violations() {
    let invocation_scratch = pbfhogg_test_scratch::scratch();
    let dir = crate::common::test_scratch();
    let input = dir.path().join("in.osm.pbf");
    write_fixture(&input);
    let corrupt = degrade_with(dir.path(), &input, "--corrupt-indexdata", "count.osm.pbf");

    let honest = CliInvoker::new(&invocation_scratch)
        .arg("check")
        .arg("--index")
        .arg("--json")
        .arg(&input)
        .assert_success()
        .stdout_str();
    let honest: serde_json::Value = serde_json::from_str(&honest).expect("valid JSON");
    assert_eq!(honest["index"]["passed"], serde_json::Value::Bool(true));
    assert_eq!(honest["index"]["total_violations"], 0);

    let out = CliInvoker::new(&invocation_scratch)
        .arg("check")
        .arg("--index")
        .arg("--json")
        .arg(&corrupt)
        .run();
    assert_eq!(out.status.code(), Some(EXIT_ANSWER_NEGATIVE));
    let bad: serde_json::Value = serde_json::from_str(&out.stdout_str()).expect("valid JSON");
    assert_eq!(bad["index"]["passed"], serde_json::Value::Bool(false));
    assert!(
        bad["index"]["total_violations"].as_u64().unwrap_or(0) > 0,
        "a corrupted file must report a positive violation count: {bad}"
    );
    assert!(
        bad["index"]["violations"]
            .as_array()
            .is_some_and(|a| !a.is_empty()),
        "and the individual violations must be listed: {bad}"
    );
}

/// A missing input is a failure to run (exit 2), not a negative answer.
#[test]
fn an_unreadable_input_is_exit_two_not_exit_one() {
    let dir = crate::common::test_scratch();
    let out = check_index(&dir.path().join("nope.osm.pbf"));
    assert_eq!(
        out.status.code(),
        Some(2),
        "a verifier that cannot distinguish 'the answer is no' from 'I could \
         not look' is useless in a script; stderr:\n{}",
        out.stderr_str(),
    );
}

#[test]
fn malformed_payload_without_metadata_is_an_error() {
    let dir = crate::common::test_scratch();
    let input = dir.path().join("malformed.pbf");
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

    let out = check_index(&input);
    assert_eq!(out.status.code(), Some(2), "{}", out.stderr_str());
}

/// Duplicate claims are unreadable metadata, not absence. Construct headers
/// independently of the production encoder so it cannot normalize them away.
#[test]
fn duplicate_tagdata_is_reported_while_empty_and_single_claims_pass() {
    let dir = crate::common::test_scratch();
    let input = dir.path().join("untagged.osm.pbf");
    write_indexed_pbf(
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
    let pbf = std::fs::read(&input).expect("read fixture");
    let locations = crate::common::adversarial::locate_blobs(&pbf);
    assert_eq!(locations.len(), 2, "one header and one node blob");
    let target = locations[1];
    // Version 1, zero keys: an honest claim about the untagged node.
    let index = vec![1_u8, 0, 0];
    for (name, fields, malformed) in [
        ("absent", vec![], false),
        ("empty", vec![vec![]], false),
        ("single", vec![index.clone()], false),
        (
            "empty-single-empty",
            vec![vec![], index.clone(), vec![]],
            false,
        ),
        ("double", vec![index.clone(), index.clone()], true),
        (
            "triple",
            vec![index.clone(), vec![], index.clone(), index.clone()],
            true,
        ),
    ] {
        let mut header = b"\x0a\x07OSMData\x18".to_vec();
        let mut size = u64::try_from(target.blob_end - target.blob_start).expect("size");
        while size >= 128 {
            header.push(u8::try_from(size & 127).expect("seven bits") | 128);
            size >>= 7;
        }
        header.push(u8::try_from(size).expect("last byte"));
        for field in fields {
            header.push(0x22);
            header.push(u8::try_from(field.len()).expect("small tag index"));
            header.extend_from_slice(&field);
        }
        let mut changed = pbf[..target.frame_start].to_vec();
        changed.extend_from_slice(
            &u32::try_from(header.len())
                .expect("header size")
                .to_be_bytes(),
        );
        changed.extend_from_slice(&header);
        changed.extend_from_slice(&pbf[target.blob_start..]);
        let path = dir.path().join(format!("{name}.osm.pbf"));
        std::fs::write(&path, changed).expect("write fixture");
        let out = check_index(&path);
        assert_eq!(
            out.status.code(),
            Some(i32::from(malformed)),
            "{name}: stdout:\n{}\nstderr:\n{}",
            out.stdout_str(),
            out.stderr_str(),
        );
        assert_eq!(
            out.stdout_str()
                .contains("tagdata is present but is not a valid tag index"),
            malformed,
            "{name}: {}",
            out.stdout_str(),
        );
        if malformed {
            assert!(
                out.stdout_str().contains("1 with tagdata"),
                "{}",
                out.stdout_str(),
            );
        }
    }
}

/// Stored tagdata is one canonical encoding: keys strictly ascending, nothing
/// after the last key. Readers binary-search the key list, so an out-of-order
/// list naming the right set made `tags-filter` miss a present key; this
/// verifier, which searched the same list, reported the file as omitting a
/// key it lists. Every non-canonical shape is now unreadable tagdata, reported
/// as such, and the canonical encoding of the same set passes.
#[test]
fn non_canonical_tagdata_is_reported_as_unreadable() {
    let dir = crate::common::test_scratch();
    let input = dir.path().join("tagged.osm.pbf");
    write_indexed_pbf(
        &input,
        &[TestNode {
            id: 1,
            lat: 0,
            lon: 0,
            tags: vec![("amenity", "bench"), ("highway", "bus_stop")],
            meta: None,
        }],
        &[],
        &[],
    );
    let pbf = std::fs::read(&input).expect("read fixture");
    let encode = |keys: &[&str], trailing: &[u8]| {
        let mut out = vec![1_u8];
        out.extend_from_slice(&u16::try_from(keys.len()).expect("count").to_le_bytes());
        for key in keys {
            out.extend_from_slice(&u16::try_from(key.len()).expect("len").to_le_bytes());
            out.extend_from_slice(key.as_bytes());
        }
        out.extend_from_slice(trailing);
        out
    };
    for (name, tagdata, malformed) in [
        ("canonical", encode(&["amenity", "highway"], &[]), false),
        ("unsorted", encode(&["highway", "amenity"], &[]), true),
        (
            "repeated",
            encode(&["amenity", "amenity", "highway"], &[]),
            true,
        ),
        ("trailing", encode(&["amenity", "highway"], &[0]), true),
    ] {
        let path = dir.path().join(format!("{name}.osm.pbf"));
        std::fs::write(
            &path,
            crate::common::adversarial::replace_blob_header_tagdata(&pbf, 1, &tagdata),
        )
        .expect("write fixture");
        let out = check_index(&path);
        let stdout = out.stdout_str();
        assert_eq!(
            out.status.code(),
            Some(i32::from(malformed)),
            "{name}: stdout:\n{stdout}\nstderr:\n{}",
            out.stderr_str(),
        );
        assert_eq!(
            stdout.contains("tagdata is present but is not a valid tag index"),
            malformed,
            "{name}: {stdout}"
        );
        assert!(
            !stdout.contains("tagdata omits"),
            "{name}: a key list naming every key is never reported as omitting one: {stdout}"
        );
    }
}

// Full checks retain the production bitset floors, so keep these allocations
// out of the concurrent fast-contract sweep.
mod serial {
    use super::*;

    #[test]
    fn sparse_global_ids_above_allocation_floors_are_checked_exactly() {
        let invocation_scratch = pbfhogg_test_scratch::scratch();
        let dir = crate::common::test_scratch();
        let input = dir.path().join("high-ids.osm.pbf");
        let mut nodes = generate_nodes(2, 20_000_000_000);
        let ways = generate_ways(1, 3_000_000_000, 2, nodes[0].id);
        let relations = vec![
            TestRelation {
                id: 50_000_000,
                members: vec![
                    crate::common::TestMember {
                        id: pbfhogg::MemberId::Node(nodes[0].id),
                        role: "",
                    },
                    crate::common::TestMember {
                        id: pbfhogg::MemberId::Way(ways[0].id),
                        role: "",
                    },
                    crate::common::TestMember {
                        id: pbfhogg::MemberId::Relation(50_000_001),
                        role: "",
                    },
                ],
                tags: vec![],
                meta: None,
            },
            TestRelation {
                id: 50_000_001,
                members: vec![],
                tags: vec![],
                meta: None,
            },
        ];
        write_multi_block_test_pbf(&input, &nodes, &ways, &relations, 1);
        CliInvoker::new(&invocation_scratch)
            .args(["check", "--refs", "--check-relations"])
            .arg(&input)
            .assert_success();
        CliInvoker::new(&invocation_scratch)
            .args(["check", "--ids", "--full"])
            .arg(&input)
            .assert_success();

        // Repeats in separate blobs must still be found after the sparse
        // overflow merge, even with detail retention capped.
        nodes.push(generate_nodes(1, nodes[1].id).remove(0));
        write_multi_block_test_pbf(&input, &nodes, &[], &[], 1);
        let out = CliInvoker::new(&invocation_scratch)
            .args(["check", "--ids", "--full", "--json", "--max-errors", "2"])
            .arg(&input)
            .assert_exit(EXIT_ANSWER_NEGATIVE);
        assert!(
            out.stdout_str().contains("duplicate"),
            "{}",
            out.stdout_str()
        );
    }
}

/// A bare `check` routes blobs by their claimed kind, so on a file whose
/// kind claims are rotated both of its checks stop at a contradicted claim
/// and fail the file (exit 1, not the exit 2 of a check that could not
/// run). Before, each phase dropped the elements of the kind it did not want
/// and the file passed. Combined with `--index`, the index report of the
/// same lie is still printed: a stopped check does not end the run.
#[test]
fn a_bare_check_fails_a_file_whose_kind_claims_are_false() {
    let invocation_scratch = pbfhogg_test_scratch::scratch();
    let dir = crate::common::test_scratch();
    let input = dir.path().join("in.osm.pbf");
    write_fixture(&input);
    let rotated = degrade_with(
        dir.path(),
        &input,
        "--corrupt-indexdata-kind",
        "rotated.osm.pbf",
    );

    let bare = CliInvoker::new(&invocation_scratch)
        .arg("check")
        .arg(&rotated)
        .run();
    assert_eq!(
        bare.status.code(),
        Some(EXIT_ANSWER_NEGATIVE),
        "{}",
        bare.stderr_str()
    );
    let stdout = bare.stdout_str();
    assert!(stdout.contains("ID check stopped: blob"), "{stdout}");
    assert!(stdout.contains("Reference check stopped: blob"), "{stdout}");
    assert!(
        stdout.contains("its claimed-kind partition is invalid"),
        "{stdout}"
    );
    assert!(!stdout.contains("Referential integrity"), "{stdout}");
    assert!(
        bare.stderr_str().contains("cat --reindex"),
        "{}",
        bare.stderr_str()
    );

    let both = CliInvoker::new(&invocation_scratch)
        .args(["check", "--ids", "--index"])
        .arg(&rotated)
        .run();
    assert_eq!(both.status.code(), Some(EXIT_ANSWER_NEGATIVE));
    let stdout = both.stdout_str();
    assert!(stdout.contains("ID check stopped"), "{stdout}");
    assert!(stdout.contains("Blob metadata"), "{stdout}");

    // The honest file the lie was forged from passes the same bare check.
    CliInvoker::new(&invocation_scratch)
        .arg("check")
        .arg(&input)
        .assert_success();
}

/// `check --ids` goes by the elements and `diff` by the ranges that the blobs
/// claim, so a false range can pass the one and fail the other, whether its blob
/// holds an element or not. `check --index` is what finds it.
#[test]
fn a_false_range_passes_the_id_check_and_is_refused_by_diff() {
    use crate::common::adversarial::{forge_indexdata_range, mutate_blob_payload};
    let invocation_scratch = pbfhogg_test_scratch::scratch();
    let dir = crate::common::test_scratch();
    let input = dir.path().join("in.osm.pbf");
    let nodes = [10, 20].map(|id| generate_nodes(1, id).remove(0));
    write_multi_block_test_pbf(&input, &nodes, &[], &[], 1);
    let honest = std::fs::read(&input).expect("read");
    let check = |selector: &str| {
        CliInvoker::new(&invocation_scratch)
            .args(["check", selector])
            .arg(&input)
            .run()
    };
    let diff = || {
        CliInvoker::new(&invocation_scratch)
            .arg("diff")
            .arg(&input)
            .arg(&input)
            .run()
    };
    assert_eq!(check("--index").status.code(), Some(0));
    assert_eq!(diff().status.code(), Some(0));

    let holding = forge_indexdata_range(&honest, 2, 5, 5, Some(1));
    let empty = mutate_blob_payload(&holding, 2, |payload| {
        *payload = vec![0x0a, 0x02, 0x0a, 0x00];
    });
    for bytes in [holding, empty] {
        std::fs::write(&input, bytes).expect("write");
        let ids = check("--ids");
        assert_eq!(ids.status.code(), Some(0), "{}", ids.stdout_str());
        let index = check("--index");
        assert_eq!(index.status.code(), Some(EXIT_ANSWER_NEGATIVE));
        let refused = diff();
        assert_eq!(refused.status.code(), Some(crate::invoker::EXIT_FAILED));
        assert!(
            refused.stderr_str().contains("check --index --ids"),
            "{}",
            refused.stderr_str()
        );
    }
}

/// A change in `dir` that creates node `id`.
fn write_create(dir: &Path, id: i64) -> std::path::PathBuf {
    let osc = dir.join(format!("{id}.osc"));
    let change = format!(
        r#"<osmChange version="0.6"><create><node id="{id}" lat="4" lon="4" version="1"/></create></osmChange>"#
    );
    std::fs::write(&osc, change).expect("write");
    osc
}

/// `apply-changes` and `diff --format osc` place blobs by the ranges they claim
/// too. On a file whose elements are in order and whose claims are not, each
/// refuses, says that the claims may be what is wrong, names the file, and leaves
/// the output that was there.
#[test]
fn a_false_range_ends_an_apply_and_a_derive_without_an_output() {
    use crate::common::adversarial::{forge_indexdata_range, mutate_blob_payload};
    let invocation_scratch = pbfhogg_test_scratch::scratch();
    let dir = crate::common::test_scratch();
    let honest = dir.path().join("honest.osm.pbf");
    let input = dir.path().join("in.osm.pbf");
    let nodes = [10, 20].map(|id| generate_nodes(1, id).remove(0));
    write_multi_block_test_pbf(&honest, &nodes, &[], &[], 1);
    let bytes = std::fs::read(&honest).expect("read");
    let holding = forge_indexdata_range(&bytes, 2, 5, 5, Some(1));
    let empty = mutate_blob_payload(&holding, 2, |payload| {
        *payload = vec![0x0a, 0x02, 0x0a, 0x00];
    });
    let kept = dir.path().join("kept.osc");
    let change = |id: i64| write_create(dir.path(), id);
    let refused = |args: &[&std::ffi::OsStr], names: &std::path::Path| {
        std::fs::write(&kept, "kept").expect("write");
        let out = CliInvoker::new(&invocation_scratch)
            .args(args)
            .arg("-O")
            .arg("-o")
            .arg(&kept)
            .run();
        let stderr = out.stderr_str().clone();
        assert_eq!(
            out.status.code(),
            Some(crate::invoker::EXIT_FAILED),
            "{args:?}: {stderr}"
        );
        assert_eq!(std::fs::read(&kept).expect("read"), b"kept", "{args:?}");
        assert!(
            stderr.contains(&format!("in {}", names.display())),
            "{args:?}: {stderr}"
        );
        stderr
    };
    for (bytes, found) in [
        (&holding, "1 node elements with ids 20..=20"),
        (&empty, "no element"),
    ] {
        std::fs::write(&input, bytes).expect("write");
        // Past every claim, so that both blobs are copied undecoded.
        for jobs in ["1", "2"] {
            let stderr = refused(
                &[
                    "apply-changes".as_ref(),
                    "-j".as_ref(),
                    jobs.as_ref(),
                    input.as_ref(),
                    change(99).as_ref(),
                ],
                &input,
            );
            assert!(
                stderr.contains("refusing to write an unsorted PBF"),
                "{stderr}"
            );
            assert!(
                stderr.contains("or the indexdata of one is wrong"),
                "{stderr}"
            );
            assert!(!stderr.contains("holding id"), "nobody looked: {stderr}");
            assert!(
                stderr.contains(&format!("--distrust-metadata {} -o", input.display())),
                "{stderr}"
            );
        }
        // Inside the false claim, so that its blob is decoded.
        let stderr = refused(
            &["apply-changes".as_ref(), input.as_ref(), change(5).as_ref()],
            &input,
        );
        assert!(
            stderr.contains("with ids 5..=5 but the decoded blob"),
            "{stderr}"
        );
        assert!(stderr.contains(found), "{found}: {stderr}");
        for (old, new) in [(&input, &honest), (&honest, &input), (&input, &input)] {
            let stderr = refused(
                &[
                    "diff".as_ref(),
                    "--format".as_ref(),
                    "osc".as_ref(),
                    old.as_ref(),
                    new.as_ref(),
                ],
                &input,
            );
            assert!(stderr.contains("according to its indexdata"), "{stderr}");
        }
        // The repair that both advise takes the file.
        let repaired = dir.path().join("repaired.osm.pbf");
        CliInvoker::new(&invocation_scratch)
            .args(["sort", "--distrust-metadata", "-O", "-o"])
            .arg(&repaired)
            .arg(&input)
            .assert_success();
        CliInvoker::new(&invocation_scratch)
            .args(["apply-changes", "-O", "-o"])
            .arg(&kept)
            .arg(&repaired)
            .arg(change(99))
            .assert_success();
    }
}

/// Indexdata that no blob can be true to counts as none for whoever reads the
/// file, but the check still says what it claims and in what it is wrong.
#[test]
fn an_impossible_claim_is_reported_with_its_numbers() {
    use crate::common::adversarial::{forge_indexdata_range, mutate_blob_header_indexdata};
    let invocation_scratch = pbfhogg_test_scratch::scratch();
    let dir = crate::common::test_scratch();
    let input = dir.path().join("in.osm.pbf");
    write_multi_block_test_pbf(&input, &generate_nodes(10, 1), &[], &[], 5);
    let honest = std::fs::read(&input).expect("read");
    let forged = forge_indexdata_range(&honest, 2, 6, 11, Some(0));
    // A box away from the nodes too.
    let forged = mutate_blob_header_indexdata(&forged, 2, |index| index[26..42].fill(0));
    std::fs::write(&input, forged).expect("write");
    let out = CliInvoker::new(&invocation_scratch)
        .args(["check", "--index"])
        .arg(&input)
        .run();
    assert_eq!(out.status.code(), Some(EXIT_ANSWER_NEGATIVE));
    let stdout = out.stdout_str();
    for finding in [
        "indexdata claims 0 elements, blob holds 5",
        "indexdata claims max_id 11, blob's largest ID is 10",
        "indexdata bbox [0,0,0,0] does not contain",
        "FAILED (3 violations)",
    ] {
        assert!(stdout.contains(finding), "{finding}:\n{stdout}");
    }
}

/// The advice for a false claim names a repair that takes every such file, and the
/// switch to go on without the claims where the command has one that is off.
#[test]
fn the_advice_for_a_false_claim_is_one_that_can_be_followed() {
    use crate::common::adversarial::mutate_blob_header_indexdata;
    let invocation_scratch = pbfhogg_test_scratch::scratch();
    let dir = crate::common::test_scratch();
    let input = dir.path().join("in.osm.pbf");
    let output = dir.path().join("out.osm.pbf");
    let nodes: Vec<TestNode> = [1, 2]
        .into_iter()
        .map(|id| TestNode {
            tags: vec![("highway", "stop")],
            ..generate_nodes(1, id).remove(0)
        })
        .collect();
    write_multi_block_test_pbf(&input, &nodes, &[], &[], 1);
    let honest = std::fs::read(&input).expect("read");
    let ways = mutate_blob_header_indexdata(&honest, 2, |index| index[1] = 1);
    std::fs::write(&input, ways).expect("write");
    let run = |args: &[&str]| {
        let out = CliInvoker::new(&invocation_scratch)
            .args(args)
            .arg("-O")
            .arg("-o")
            .arg(&output)
            .arg(&input)
            .run();
        assert_eq!(out.status.code(), Some(crate::invoker::EXIT_FAILED));
        out.stderr_str().clone()
    };

    let stderr = run(&["repack"]);
    for part in [
        "check --index",
        "cat --reindex",
        "refuses a blob that no indexdata can describe",
        "sort --distrust-metadata",
    ] {
        assert!(stderr.contains(part), "{part}:\n{stderr}");
    }
    assert!(!stderr.contains("; pass --distrust-metadata"), "{stderr}");

    // The filter comes first, so the input is the last argument all the same.
    let filter = |extra: &[&str]| {
        let out = CliInvoker::new(&invocation_scratch)
            .arg("tags-filter")
            .args(extra)
            .arg("-O")
            .arg("-o")
            .arg(&output)
            .arg(&input)
            .arg("highway")
            .run();
        (out.status.code(), out.stderr_str().clone())
    };
    let (code, stderr) = filter(&[]);
    assert_eq!(code, Some(crate::invoker::EXIT_FAILED), "{stderr}");
    assert!(stderr.contains("; pass --distrust-metadata to"), "{stderr}");
    let (code, stderr) = filter(&["--force"]);
    assert_eq!(code, Some(crate::invoker::EXIT_FAILED), "{stderr}");
    assert!(
        stderr.contains("; pass --distrust-metadata in place of --force to"),
        "{stderr}"
    );
    let (code, stderr) = filter(&["--distrust-metadata"]);
    assert_eq!(code, Some(0), "{stderr}");

    // Ranges that meet make sort decode both blobs.
    let meeting = crate::common::adversarial::forge_indexdata_range(&honest, 2, 1, 2, Some(2));
    std::fs::write(&input, meeting).expect("write");
    let stderr = run(&["sort"]);
    assert!(stderr.contains("; pass --distrust-metadata to"), "{stderr}");
    CliInvoker::new(&invocation_scratch)
        .args(["sort", "--distrust-metadata", "-O", "-o"])
        .arg(&output)
        .arg(&input)
        .assert_success();
}

/// A blob of several kinds under a claim of one: `cat --reindex` refuses it, and
/// the other repair that the advice names takes it.
#[test]
fn the_second_repair_takes_what_the_first_refuses() {
    use crate::common::adversarial::mutate_blob_payload;
    let invocation_scratch = pbfhogg_test_scratch::scratch();
    let dir = crate::common::test_scratch();
    let input = dir.path().join("in.osm.pbf");
    let output = dir.path().join("out.osm.pbf");
    write_multi_block_test_pbf(
        &input,
        &generate_nodes(2, 1),
        &generate_ways(1, 1, 2, 1),
        &[],
        2,
    );
    let bytes = std::fs::read(&input).expect("read");
    // An empty string table, a group with way 5 and one with relation 6.
    let mixed = mutate_blob_payload(&bytes, 1, |payload| {
        *payload = vec![
            0x0a, 0x02, 0x0a, 0x00, 0x12, 0x04, 0x1a, 0x02, 0x08, 0x05, 0x12, 0x04, 0x22, 0x02,
            0x08, 0x06,
        ];
    });
    std::fs::write(&input, mixed).expect("write");
    let repair = |args: &[&str]| {
        CliInvoker::new(&invocation_scratch)
            .args(args)
            .arg("-O")
            .arg("-o")
            .arg(&output)
            .arg(&input)
            .run()
    };
    let refused = repair(&["cat", "--reindex"]);
    assert_eq!(refused.status.code(), Some(crate::invoker::EXIT_FAILED));
    let sorted = repair(&["sort", "--distrust-metadata"]);
    assert_eq!(sorted.status.code(), Some(0), "{}", sorted.stderr_str());
    CliInvoker::new(&invocation_scratch)
        .args(["check", "--index", "--ids"])
        .arg(&output)
        .assert_success();
}

/// The advice for a partially indexed file names the way out where `cat` refuses
/// it, in the error and in the note of a stopped check.
#[test]
fn the_advice_for_a_partial_index_has_a_way_out() {
    use crate::common::adversarial::forge_indexdata_range;
    let invocation_scratch = pbfhogg_test_scratch::scratch();
    let dir = crate::common::test_scratch();
    let input = dir.path().join("in.osm.pbf");
    write_multi_block_test_pbf(&input, &generate_nodes(10, 1), &[], &[], 5);
    let honest = std::fs::read(&input).expect("read");
    std::fs::write(&input, forge_indexdata_range(&honest, 2, 6, 10, Some(0))).expect("write");
    let refused = CliInvoker::new(&invocation_scratch)
        .args(["repack", "-o"])
        .arg(dir.path().join("out.osm.pbf"))
        .arg(&input)
        .run();
    let stopped = CliInvoker::new(&invocation_scratch)
        .args(["check", "--ids"])
        .arg(&input)
        .run();
    for stderr in [refused.stderr_str(), stopped.stderr_str()] {
        for part in ["pbfhogg cat ", "sort --distrust-metadata"] {
            assert!(stderr.contains(part), "{part}:\n{stderr}");
        }
        assert!(
            !stderr.contains("--reindex"),
            "it refuses the same blobs:\n{stderr}"
        );
    }
}
