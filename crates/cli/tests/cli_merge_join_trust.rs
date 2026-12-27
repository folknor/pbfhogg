//! The block-pair merge-join must not lose elements when a file's header
//! claims `Sort.Type_then_ID` and its blobs disagree.
//!
//! The streaming block-pair merge that `-j 1` once ran walked each element
//! kind in one pass, stashing the first blob of a later kind for the next
//! phase. A blob of an EARLIER kind turning up after that kind's phase had
//! already ended used to be `continue`d - discarded, along with every element
//! in it, with no error, no warning, and no anomaly in the reported counts.
//! A header can lie about
//! sortedness (`pbfhogg degrade --unsort` exists to produce such files), so
//! the merge cannot take the stamp as proof.
//!
//! Indexed inputs are compared by one block-pair engine at every `-j`: a
//! planner reads each input once, in file order, checking every blob header
//! with `BlobOrderGuard` as it arrives, and cuts each kind into work units
//! the merge workers take; `-j` changes only how many workers run them. No
//! header is walked ahead of the merge. These fixtures are a few blobs each,
//! far below the planner's unit thresholds, so every kind here is one unit
//! at every `-j`; forced multi-unit cuts are exercised by the library's
//! fault tests (`crates/lib/tests/fault_diff_parallel.rs`). Unindexed
//! inputs, which have no blob ranges, run a serial element stream at `-j 1`
//! and a key-range planner above it; both classify every block by its
//! elements and check element order as they convert.
//!
//! Every rejection test here still runs at BOTH `-j 1` and a parallel `-j`.
//! That is history, not thoroughness: `-j 1` used to run a separate
//! streaming engine, and that divergence is how this bug hid. Before the
//! guard, `pbfhogg diff` returned exit 2 with "not in canonical order" at
//! `-j 1` and exit 0 with "No differences in what was compared" at the default `-j`, on the
//! same pair of files - and the suite's one seq-vs-parallel parity test used
//! an honestly-sorted fixture, so it had no power against the only case
//! where the two paths disagreed.
//!
//! The fixtures here are written with `BlockBuilder` + `PbfWriter::to_path`
//! directly rather than through `crates/lib/tests/common`, because the point is to lay
//! blobs out in an order the shared helpers deliberately cannot produce.

#![allow(clippy::unwrap_used)]

use std::path::Path;

use crate::invoker::CliInvoker;
use pbfhogg::write::{BlockBuilder, HeaderBuilder, MemberData, PbfWriter};
use pbfhogg::{Compression, MemberId};

/// What one blob in a hand-laid fixture holds.
enum Blob {
    Nodes(&'static [i64]),
    /// Nodes with an explicit latitude offset each, for two records of one
    /// ID that differ in content.
    NodesAt(&'static [(i64, i32)]),
    Ways(&'static [i64]),
    Relations(&'static [i64]),
}

/// Write a PBF whose header stamps `Sort.Type_then_ID` and whose blobs are
/// laid out exactly as `blobs` says, honest or not. Uses `to_path` so every
/// OsmData blob carries indexdata, which `block_pair_merge_phase` requires.
fn write_blobs(path: &Path, blobs: &[Blob]) {
    let header = HeaderBuilder::new().sorted().build().expect("build header");
    let mut writer = PbfWriter::to_path(
        path,
        Compression::default(),
        &header,
        crate::common::test_executor(),
    )
    .expect("create writer");
    fill_blobs(blobs, |bytes| {
        writer.write_primitive_block(bytes).expect("write block");
    });
    writer.flush().expect("flush");
}

/// [`write_blobs`] without indexdata on any data blob, so `diff` takes the
/// unindexed route.
fn write_blobs_unindexed(path: &Path, blobs: &[Blob]) {
    let header = HeaderBuilder::new().sorted().build().expect("build header");
    let file = std::fs::File::create(path).expect("create fixture");
    let mut writer = PbfWriter::new(std::io::BufWriter::new(file), Compression::default());
    writer.write_header(&header).expect("write header");
    fill_blobs(blobs, |bytes| {
        writer
            .write_primitive_block_no_indexdata(bytes)
            .expect("write block");
    });
    writer.flush().expect("flush");
}

/// Encode each entry of `blobs` as one block and hand it to `write`.
fn fill_blobs(blobs: &[Blob], mut write: impl FnMut(&[u8])) {
    let mut bb = BlockBuilder::new();

    for blob in blobs {
        match blob {
            Blob::Nodes(ids) => {
                for &id in *ids {
                    let lat = 100_000_000 + i32::try_from(id).expect("small test id");
                    bb.add_node(id, lat, 200_000_000, [], None);
                }
            }
            Blob::NodesAt(nodes) => {
                for &(id, lat) in *nodes {
                    bb.add_node(id, 100_000_000 + lat, 200_000_000, [], None);
                }
            }
            Blob::Ways(ids) => {
                for &id in *ids {
                    bb.add_way(id, [], &[1, 2], None);
                }
            }
            Blob::Relations(ids) => {
                for &id in *ids {
                    let members = [MemberData {
                        id: MemberId::Node(1),
                        role: "label",
                    }];
                    bb.add_relation(id, [], &members, None);
                }
            }
        }
        // One `take()` per entry in `blobs` - this is what puts each group
        // in its own blob, in the order given.
        if let Some(bytes) = bb.take().expect("take") {
            write(bytes);
        }
    }
}

/// Run `pbfhogg diff` at an explicit job count and return (exit code,
/// stderr). `jobs` is always spelled out: see the module doc for why a
/// default-`-j`-only test proved nothing here.
fn run_diff_jobs(old: &Path, new: &Path, jobs: &str) -> (Option<i32>, String) {
    run_diff_args(old, new, jobs, &[])
}

/// [`run_diff_jobs`] with extra arguments (a type filter).
fn run_diff_args(old: &Path, new: &Path, jobs: &str, args: &[&str]) -> (Option<i32>, String) {
    let invocation_scratch = pbfhogg_test_scratch::scratch();
    let mut invoker = CliInvoker::new(&invocation_scratch)
        .arg("diff")
        .arg(old)
        .arg(new)
        .arg("-j")
        .arg(jobs);
    for arg in args {
        invoker = invoker.arg(arg);
    }
    let out = invoker.run();
    (out.status.code(), out.stderr_str())
}

/// Assert `diff` with `args` exits `code` at `-j 1` and `-j 4`, one merge
/// worker and up to four (an unindexed input runs the serial element stream
/// at `-j 1` and the key-range planner at `-j 4`), with `needle` in stderr
/// when given.
fn assert_both_paths(old: &Path, new: &Path, args: &[&str], code: i32, needle: Option<&str>) {
    for jobs in ["1", "4"] {
        let (got, stderr) = run_diff_args(old, new, jobs, args);
        assert_eq!(
            got,
            Some(code),
            "-j {jobs} {args:?}: expected exit {code}; stderr:\n{stderr}"
        );
        if let Some(needle) = needle {
            assert!(
                stderr.contains(needle),
                "-j {jobs} {args:?}: expected {needle:?} in stderr; got:\n{stderr}"
            );
        }
    }
}

/// One worker only, for the assertions that check a message in detail.
fn run_diff(old: &Path, new: &Path) -> (Option<i32>, String) {
    run_diff_jobs(old, new, "1")
}

/// Assert `diff` refuses `old` vs `new` with an ordering complaint at
/// `-j 1` and `-j 4`. The contract is the verdict, not the sentence.
fn assert_both_paths_refuse(old: &Path, new: &Path) {
    for jobs in ["1", "4"] {
        let (code, stderr) = run_diff_jobs(old, new, jobs);
        assert_eq!(
            code,
            Some(2),
            "-j {jobs} must refuse an out-of-order blob layout; stderr:\n{stderr}"
        );
        assert!(
            stderr.contains("blobs are not in canonical order"),
            "-j {jobs} error should name the ordering problem; got:\n{stderr}"
        );
    }
}

/// A node blob after the way blobs is silently dropped by the old
/// `continue`: the node phase has already ended, the way phase does not want
/// it, and no later phase ever sees it again.
#[test]
fn node_blob_after_way_blobs_is_rejected_not_dropped() {
    let dir = crate::common::test_scratch();
    let honest = dir.path().join("honest.osm.pbf");
    let liar = dir.path().join("liar.osm.pbf");

    write_blobs(&honest, &[Blob::Nodes(&[1, 2, 3]), Blob::Ways(&[100, 200])]);
    // Same elements, but node 3 sits in a blob after the ways. The header
    // still stamps Sort.Type_then_ID.
    write_blobs(
        &liar,
        &[
            Blob::Nodes(&[1, 2]),
            Blob::Ways(&[100, 200]),
            Blob::Nodes(&[3]),
        ],
    );

    let (code, stderr) = run_diff(&honest, &liar);
    assert_eq!(
        code,
        Some(2),
        "an out-of-order blob must fail, not produce an answer; stderr:\n{stderr}"
    );
    assert!(
        stderr.contains("blobs are not in canonical order"),
        "error should name the ordering problem; got:\n{stderr}"
    );
    assert!(
        stderr.contains(
            "a node blob placed from id 3 on follows way blobs already reaching id 200 \
             earlier in this file"
        ),
        "error should name which kind turned up after which; got:\n{stderr}"
    );

    // And the same verdict at four workers. Before
    // `BlobOrderGuard` the parallel arm returned exit 0 and "Files are
    // identical" on exactly this input.
    assert_both_paths_refuse(&honest, &liar);
}

/// The same shape on the other side of the comparison, so the guard is not
/// accidentally one-sided (each input is walked and guarded on its own).
#[test]
fn out_of_order_blob_on_the_old_side_is_rejected_too() {
    let dir = crate::common::test_scratch();
    let honest = dir.path().join("honest.osm.pbf");
    let liar = dir.path().join("liar.osm.pbf");

    write_blobs(&honest, &[Blob::Nodes(&[1, 2, 3]), Blob::Ways(&[100, 200])]);
    write_blobs(
        &liar,
        &[
            Blob::Nodes(&[1, 2]),
            Blob::Ways(&[100, 200]),
            Blob::Nodes(&[3]),
        ],
    );

    // liar first this time, on both paths.
    assert_both_paths_refuse(&liar, &honest);
}

/// A blob whose stored `max_id` UNDERSTATES what the block actually holds.
///
/// ADR-0013 says metadata is trusted by default but nothing load-bearing may
/// break when it is wrong. `merge_decoded_pair` picks its merge boundary
/// from the two blobs' claimed last IDs; when a claim is short, the boundary
/// lands mid-block and the side whose claim was short is dropped along with
/// every element past the boundary - silently, with no error and no count
/// anomaly, because the count that would have disagreed comes from the same
/// lying metadata. Decoding now holds every decoded block's claim exact, so
/// the forged claim is refused there.
///
/// `BlockBuilder` derives its index from what it actually wrote and cannot
/// emit this, which is why the fix pass recorded no test here. It does not
/// need a whole protobuf emitter though: `max_id` is bytes 10..18 of the
/// indexdata blob, and `mutate_blob_header_indexdata` already rewrites those
/// bytes without touching the payload. The result is precisely a blob whose
/// sidecar metadata no longer describes its own contents.
#[test]
fn understated_max_id_is_rejected_not_silently_truncated() {
    let dir = crate::common::test_scratch();
    let old = dir.path().join("old.osm.pbf");
    let honest_new = dir.path().join("new.osm.pbf");
    let lying_new = dir.path().join("lying.osm.pbf");

    write_blobs(&old, &[Blob::Nodes(&[1, 2, 3, 4, 5, 6, 7, 8, 9, 10])]);
    write_blobs(
        &honest_new,
        &[Blob::Nodes(&[1, 2, 3, 4, 5, 6, 7, 8, 9, 10])],
    );

    // Blob 1 is the single OsmData blob (blob 0 is the OsmHeader). Claim its
    // last node is 5 while the payload still holds 1..=10.
    let bytes = std::fs::read(&honest_new).expect("read fixture");
    let forged = crate::common::adversarial::mutate_blob_header_indexdata(&bytes, 1, |ix| {
        assert_eq!(ix.len(), 42, "fixture blob must carry a v3 index");
        ix[10..18].copy_from_slice(&5i64.to_le_bytes());
    });
    std::fs::write(&lying_new, forged).expect("write forged");

    // Non-regression first: the same files with honest metadata compare
    // identical, so the rejection below is about the forged claim and not
    // about the fixture shape.
    let (code, stderr) = run_diff(&old, &honest_new);
    assert_eq!(code, Some(0), "honest fixture must diff clean; {stderr}");

    let (code, stderr) = run_diff(&old, &lying_new);
    assert_eq!(
        code,
        Some(2),
        "an understated max_id must be refused, not used to truncate the \
         block; stderr:\n{stderr}"
    );
    assert!(
        stderr.contains("but the decoded blob"),
        "error should say the metadata contradicts the payload; got:\n{stderr}"
    );
}

/// The same refusal with the understated blob in the middle of its kind, at
/// one worker and at four. The ID-range sharded merge this engine replaced
/// decided a block's tail from the claim alone and silently reported node 6
/// as deleted here. At this size the kind is one work unit at every `-j`;
/// the claim against real unit cuts is pinned by the library's forced-cut
/// fault test (`an_understated_claim_cannot_hide_elements_behind_a_cut`).
#[test]
fn understated_max_id_is_rejected_at_every_worker_count() {
    let dir = crate::common::test_scratch();
    let old = dir.path().join("old.osm.pbf");
    let honest_new = dir.path().join("new.osm.pbf");
    let lying_new = dir.path().join("lying.osm.pbf");

    let layout = [
        Blob::Nodes(&[1, 2, 3]),
        Blob::Nodes(&[4, 5, 6]),
        Blob::Nodes(&[7, 8, 9]),
        Blob::Nodes(&[10, 11, 12]),
    ];
    write_blobs(&old, &layout);
    write_blobs(&honest_new, &layout);
    assert_both_paths(&old, &honest_new, &[], 0, None);

    // Blob 2 is the second node blob, `[4, 5, 6]`: claim its last node is 5.
    let bytes = std::fs::read(&honest_new).expect("read fixture");
    let forged = crate::common::adversarial::mutate_blob_header_indexdata(&bytes, 2, |ix| {
        assert_eq!(ix.len(), 42, "fixture blob must carry a v3 index");
        ix[10..18].copy_from_slice(&5i64.to_le_bytes());
    });
    std::fs::write(&lying_new, forged).expect("write forged");

    assert_both_paths(&old, &lying_new, &[], 2, Some("but the decoded blob"));
}

/// A same-kind ID regression, which is the layout `degrade --unsort`
/// actually produces: two adjacent node blobs whose ID spans go backwards.
/// The sequential merge used to see only kind transitions and answered
/// wrongly here - against a correctly ordered file with the same elements it
/// reported the backwards blob's elements as created and deleted - while the
/// parallel planner refused the file. The planner every `-j` runs applies
/// the blob order guard to each header as it reads it now.
#[test]
fn backwards_id_spans_within_one_kind_are_rejected() {
    let dir = crate::common::test_scratch();
    let honest = dir.path().join("honest.osm.pbf");
    let liar = dir.path().join("liar.osm.pbf");

    write_blobs(&honest, &[Blob::Nodes(&[1, 2]), Blob::Nodes(&[3, 4])]);
    // Same elements, blobs swapped: 3..4 then 1..2, still stamped sorted.
    write_blobs(&liar, &[Blob::Nodes(&[3, 4]), Blob::Nodes(&[1, 2])]);

    assert_both_paths_refuse(&honest, &liar);
    assert_both_paths_refuse(&liar, &honest);
}

/// The same regression inside a kind the type filter excludes: the planner
/// checks every blob header's order, whatever the filter selects.
#[test]
fn backwards_id_spans_in_an_excluded_kind_are_rejected() {
    let dir = crate::common::test_scratch();
    let honest = dir.path().join("honest.osm.pbf");
    let liar = dir.path().join("liar.osm.pbf");

    write_blobs(
        &honest,
        &[
            Blob::Nodes(&[1, 2]),
            Blob::Nodes(&[3, 4]),
            Blob::Ways(&[100]),
        ],
    );
    write_blobs(
        &liar,
        &[
            Blob::Nodes(&[3, 4]),
            Blob::Nodes(&[1, 2]),
            Blob::Ways(&[100]),
        ],
    );

    assert_both_paths(
        &liar,
        &honest,
        &["-t", "way"],
        2,
        Some("blobs are not in canonical order"),
    );
}

/// Negative IDs order 0, -1, -2, ..., then 1, 2, ..., so a blob holding -2
/// and 1 legitimately follows a blob holding -1. Its numeric range
/// `[-2, 1]` proves only that it holds -2 and 1; an order check that took
/// 0 as its first element refused this valid layout.
#[test]
fn valid_mixed_sign_blob_layouts_are_accepted() {
    let dir = crate::common::test_scratch();
    let old = dir.path().join("old.osm.pbf");
    let new = dir.path().join("new.osm.pbf");

    write_blobs(&old, &[Blob::Nodes(&[-1]), Blob::Nodes(&[-2, 1])]);
    write_blobs(&new, &[Blob::Nodes(&[-1, -2]), Blob::Nodes(&[1])]);

    assert_both_paths(
        &old,
        &new,
        &[],
        0,
        Some("No differences in what was compared"),
    );
    assert_both_paths(
        &new,
        &old,
        &[],
        0,
        Some("No differences in what was compared"),
    );
}

/// The same order check guards what `apply-changes` writes under its sorted
/// header. It took 0 as the first element of the `[-2, 1]` blob and refused
/// to write this valid base back out, even with an empty change file.
#[test]
fn apply_changes_writes_a_valid_mixed_sign_layout() {
    let invocation_scratch = pbfhogg_test_scratch::scratch();
    let dir = crate::common::test_scratch();
    let base = dir.path().join("base.osm.pbf");
    let osc = dir.path().join("empty.osc.gz");
    let out = dir.path().join("out.osm.pbf");
    write_blobs(&base, &[Blob::Nodes(&[-1]), Blob::Nodes(&[-2, 1])]);
    crate::cli_apply_changes::write_osc(
        &osc,
        r#"<?xml version="1.0" encoding="UTF-8"?>
<osmChange version="0.6"></osmChange>"#,
    );

    let applied = CliInvoker::new(&invocation_scratch)
        .arg("apply-changes")
        .arg(&base)
        .arg(&osc)
        .arg("-o")
        .arg(&out)
        .run();
    assert!(
        applied.status.success(),
        "apply-changes must write a valid mixed-sign layout; stderr:\n{}",
        applied.stderr_str()
    );
    assert_both_paths(
        &out,
        &base,
        &[],
        0,
        Some("No differences in what was compared"),
    );
}

/// Frame `idx` of `bytes` with every byte of its Blob body set to 0xff,
/// which no envelope parse accepts; the frame and its header stay intact.
fn with_garbage_body(bytes: &[u8], idx: usize) -> Vec<u8> {
    let frames = crate::common::adversarial::locate_blobs(bytes);
    let frame = frames[idx];
    let mut out = bytes.to_vec();
    out[frame.blob_start..frame.blob_end].fill(0xff);
    out
}

/// The structure of the tail after the last selected kind is checked at
/// every `-j`: the planner walks the rest of both inputs before the run can
/// succeed. `diff -t node`
/// used to refuse these files only at `-j` above one, when `-j 1` ran a
/// streaming merge whose phases stopped at the last selected kind.
#[test]
fn tail_after_the_last_selected_kind_is_checked_on_both_paths() {
    let dir = crate::common::test_scratch();
    let base = dir.path().join("base.osm.pbf");
    let layout = [
        Blob::Nodes(&[1, 2]),
        Blob::Ways(&[10]),
        Blob::Ways(&[20]),
        Blob::Relations(&[100]),
    ];
    write_blobs(&base, &layout);
    let bytes = std::fs::read(&base).expect("read base");
    // Frames: the header, a node blob, two way blobs, one relation blob.
    assert_eq!(crate::common::adversarial::locate_blobs(&bytes).len(), 5);

    let truncated = dir.path().join("truncated.osm.pbf");
    std::fs::write(&truncated, &bytes[..bytes.len() - 5]).expect("write truncated");
    let unindexed_tail = dir.path().join("unindexed-tail.osm.pbf");
    std::fs::write(
        &unindexed_tail,
        crate::common::adversarial::mutate_blob_header_indexdata(&bytes, 3, Vec::clear),
    )
    .expect("write unindexed tail");
    let backwards_tail = dir.path().join("backwards-tail.osm.pbf");
    write_blobs(
        &backwards_tail,
        &[
            Blob::Nodes(&[1, 2]),
            Blob::Ways(&[20]),
            Blob::Ways(&[10]),
            Blob::Relations(&[100]),
        ],
    );

    // Control: the intact file diffs clean against itself at every filter.
    assert_both_paths(&base, &base, &["-t", "node"], 0, None);
    assert_both_paths(&truncated, &base, &["-t", "node"], 2, Some("truncated"));
    assert_both_paths(
        &unindexed_tail,
        &base,
        &["-t", "node"],
        2,
        Some("indexdata"),
    );
    assert_both_paths(
        &backwards_tail,
        &base,
        &["-t", "node"],
        2,
        Some("blobs are not in canonical order"),
    );
}

/// No `-j` interprets the body of an excluded kind's blob: the planner
/// reads its header and never decodes it. The streaming merge `-j 1` once ran read the first blob
/// after the last selected kind to find where that kind ended and parsed
/// it, so `-j 1` refused a malformed envelope there that `-j 4` never saw.
#[test]
fn excluded_kind_bodies_are_never_interpreted() {
    let dir = crate::common::test_scratch();
    let base = dir.path().join("base.osm.pbf");
    write_blobs(
        &base,
        &[
            Blob::Nodes(&[1, 2]),
            Blob::Ways(&[10]),
            Blob::Relations(&[100]),
        ],
    );
    let bytes = std::fs::read(&base).expect("read base");
    let bad_way = dir.path().join("bad-way.osm.pbf");
    std::fs::write(&bad_way, with_garbage_body(&bytes, 2)).expect("write bad way");
    let bad_node = dir.path().join("bad-node.osm.pbf");
    std::fs::write(&bad_node, with_garbage_body(&bytes, 1)).expect("write bad node");

    assert_both_paths(
        &bad_way,
        &base,
        &["-t", "node"],
        0,
        Some("No differences in what was compared"),
    );
    assert_both_paths(
        &bad_way,
        &base,
        &["-t", "relation"],
        0,
        Some("No differences in what was compared"),
    );
    assert_both_paths(
        &bad_node,
        &base,
        &["-t", "way"],
        0,
        Some("No differences in what was compared"),
    );
    // Selected, the same blob is refused.
    assert_both_paths(&bad_way, &base, &["-t", "way"], 2, None);
}

/// Without indexdata a block's kind is known only once it is decoded. A
/// node block after the ways used to be stashed by the way phase, stashed
/// again by the relation phase, and dropped at the end: the diff answered
/// without node 3. It is refused now, in every phase and whatever the type
/// filter, because excluded kinds are classified to the end of the file
/// rather than left unread.
#[test]
fn unindexed_block_of_an_earlier_kind_is_refused_not_dropped() {
    let dir = crate::common::test_scratch();
    let honest = dir.path().join("honest.osm.pbf");
    let liar = dir.path().join("liar.osm.pbf");
    write_blobs_unindexed(
        &honest,
        &[
            Blob::Nodes(&[1, 2, 3]),
            Blob::Ways(&[100]),
            Blob::Relations(&[7]),
        ],
    );
    write_blobs_unindexed(
        &liar,
        &[
            Blob::Nodes(&[1, 2]),
            Blob::Ways(&[100]),
            Blob::Relations(&[7]),
            Blob::Nodes(&[3]),
        ],
    );

    for args in [
        &[][..],
        &["-t", "node"],
        &["-t", "way"],
        &["-t", "relation"],
    ] {
        assert_both_paths(
            &liar,
            &honest,
            args,
            2,
            Some("blobs are not in canonical order"),
        );
    }
    // Control: the honest file against itself.
    assert_both_paths(
        &honest,
        &honest,
        &["-t", "node"],
        0,
        Some("No differences in what was compared"),
    );
}

/// The unindexed stream has no blob ranges to check, so it checks element
/// order as it converts: node blocks going backwards used to give the same
/// wrong answer as the indexed sequential merge did.
#[test]
fn unindexed_elements_out_of_order_are_refused() {
    let dir = crate::common::test_scratch();
    let honest = dir.path().join("honest.osm.pbf");
    let liar = dir.path().join("liar.osm.pbf");
    write_blobs_unindexed(&honest, &[Blob::Nodes(&[1, 2]), Blob::Nodes(&[3, 4])]);
    write_blobs_unindexed(&liar, &[Blob::Nodes(&[3, 4]), Blob::Nodes(&[1, 2])]);

    assert_both_paths(
        &liar,
        &honest,
        &[],
        2,
        Some("elements are not in canonical order"),
    );
    assert_both_paths(
        &honest,
        &liar,
        &[],
        2,
        Some("elements are not in canonical order"),
    );
}

/// The protobuf fields of `buf` as `(field number, wire type, whole field,
/// value)` byte ranges; only the varint and length-delimited wire types,
/// which is all a `PrimitiveBlock` written by `BlockBuilder` holds.
fn proto_fields(buf: &[u8]) -> Vec<(u64, u64, std::ops::Range<usize>, std::ops::Range<usize>)> {
    use crate::common::adversarial::read_varint;
    let mut out = Vec::new();
    let mut pos = 0;
    while pos < buf.len() {
        let start = pos;
        let (tag, n) = read_varint(&buf[pos..]).expect("tag");
        pos += n;
        let (field, wire) = (tag >> 3, tag & 7);
        let value = match wire {
            0 => {
                let (_, n) = read_varint(&buf[pos..]).expect("varint");
                pos..pos + n
            }
            2 => {
                let (len, n) = read_varint(&buf[pos..]).expect("length");
                let begin = pos + n;
                begin..begin + usize::try_from(len).expect("length fits")
            }
            other => panic!("unexpected wire type {other} in a fixture block"),
        };
        pos = value.end;
        out.push((field, wire, start..pos, value));
    }
    out
}

/// A block's group classification reads only the first field of each
/// group, so a group holding a way and then a node is a "way block" by its
/// type while its elements are a node and a way. Skipping an excluded kind
/// by that classification would drop the node with the way; the skip
/// classifies by the elements instead and refuses the block.
#[test]
fn unindexed_group_hiding_another_kind_is_refused() {
    use crate::common::adversarial::{locate_blobs, mutate_blob_payload, write_varint};
    let dir = crate::common::test_scratch();
    let base = dir.path().join("base.osm.pbf");
    write_blobs_unindexed(&base, &[Blob::Nodes(&[2]), Blob::Ways(&[10])]);
    let bytes = std::fs::read(&base).expect("read base");
    assert_eq!(
        locate_blobs(&bytes).len(),
        3,
        "header, node block, way block"
    );

    // The node block's group content (one DenseNodes field).
    let mut node_group = Vec::new();
    mutate_blob_payload(&bytes, 1, |payload| {
        let group = proto_fields(payload)
            .into_iter()
            .find(|f| f.0 == 2)
            .expect("node block group");
        node_group = payload[group.3].to_vec();
    });
    // The way block with that content appended to its group, after the way.
    let hybrid = mutate_blob_payload(&bytes, 2, |payload| {
        let mut out = Vec::new();
        for (field, _, whole, value) in proto_fields(payload) {
            if field == 2 {
                let mut group = payload[value].to_vec();
                group.extend_from_slice(&node_group);
                out.push(0x12);
                write_varint(&mut out, u64::try_from(group.len()).expect("length fits"));
                out.extend_from_slice(&group);
            } else {
                out.extend_from_slice(&payload[whole]);
            }
        }
        *payload = out;
    });
    let frames = locate_blobs(&hybrid);
    let mut spliced = bytes[..frames[1].frame_start].to_vec();
    spliced.extend_from_slice(&hybrid[frames[2].frame_start..frames[2].blob_end]);
    let hidden = dir.path().join("hidden.osm.pbf");
    std::fs::write(&hidden, spliced).expect("write hidden");

    let honest = dir.path().join("honest.osm.pbf");
    write_blobs_unindexed(&honest, &[Blob::Nodes(&[2]), Blob::Ways(&[10])]);
    for args in [&["-t", "node"][..], &["-t", "way"], &["-t", "relation"]] {
        assert_both_paths(&hidden, &honest, args, 2, Some("mixed-type block"));
    }
}

/// Non-regression: honestly-sorted multi-blob files still diff cleanly, and -
/// load-bearing - the two sides use DIFFERENT blob boundaries, so the merge
/// takes its residual path and the "does this blob still hold elements past
/// the boundary" check actually runs on both outcomes. Without this the tests
/// above would pass just as well against a build that rejected every input,
/// and the residual bookkeeping would go unexercised.
#[test]
fn honestly_sorted_misaligned_blob_boundaries_still_diff_clean() {
    let dir = crate::common::test_scratch();
    let old = dir.path().join("old.osm.pbf");
    let new = dir.path().join("new.osm.pbf");

    write_blobs(
        &old,
        &[
            Blob::Nodes(&[1, 2, 3, 4, 5]),
            Blob::Nodes(&[6, 7]),
            Blob::Ways(&[100, 200, 300]),
            Blob::Relations(&[1000]),
        ],
    );
    write_blobs(
        &new,
        &[
            Blob::Nodes(&[1, 2]),
            Blob::Nodes(&[3, 4]),
            Blob::Nodes(&[5, 6, 7]),
            Blob::Ways(&[100]),
            Blob::Ways(&[200, 300]),
            Blob::Relations(&[1000]),
        ],
    );

    let (code, stderr) = run_diff(&old, &new);
    assert_eq!(
        code,
        Some(0),
        "same elements in different blob layouts must compare identical; stderr:\n{stderr}"
    );
    assert!(
        stderr.contains("No differences in what was compared"),
        "expected an identical verdict, not merely a zero exit; got:\n{stderr}"
    );
}

// ---------------------------------------------------------------------------
// Kind claims: a blob's claimed kind decides which phase merges it, so a
// block holding another kind is refused where it is decoded.
// ---------------------------------------------------------------------------

/// An honest pair and a copy of it whose way blob claims `kind` (0 node,
/// 2 relation) in its indexdata: `(old, honest_new, forged_new)`. Blob 2 is
/// the way blob; byte 1 of the indexdata is the kind.
fn way_blob_claiming(
    dir: &Path,
    kind: u8,
) -> (std::path::PathBuf, std::path::PathBuf, std::path::PathBuf) {
    let old = dir.join("old.osm.pbf");
    let honest = dir.join("new.osm.pbf");
    let layout = [Blob::Nodes(&[1, 2, 3]), Blob::Ways(&[100, 200])];
    write_blobs(&old, &layout);
    write_blobs(&honest, &layout);
    let bytes = std::fs::read(&honest).expect("read fixture");
    let forged = crate::common::adversarial::mutate_blob_header_indexdata(&bytes, 2, |ix| {
        assert_eq!(ix[1], 1, "blob 2 is the way blob");
        ix[1] = kind;
    });
    let lying = dir.join(format!("claims-{kind}.osm.pbf"));
    std::fs::write(&lying, forged).expect("write forged");
    (old, honest, lying)
}

/// The way blob claiming node was merged in the node phase against the
/// other file's node blobs, reporting its ways created and the old file's
/// deleted. It is now refused, at every worker count, in both argument
/// orders, with and without `-c`.
#[test]
fn diff_refuses_a_way_blob_claiming_another_kind() {
    let dir = crate::common::test_scratch();
    for kind in [0u8, 2] {
        let (old, honest, lying) = way_blob_claiming(dir.path(), kind);
        assert_both_paths(&old, &honest, &[], 0, None);
        for args in [&[][..], &["-c"][..]] {
            assert_both_paths(&old, &lying, args, 2, Some("indexdata claims"));
            assert_both_paths(&lying, &old, args, 2, Some("indexdata claims"));
        }
    }
}

/// Honest claims are untouched by the check, and a real difference still
/// answers 1, not 2.
#[test]
fn diff_accepts_honest_claims_and_still_reports_differences() {
    let dir = crate::common::test_scratch();
    let old = dir.path().join("old.osm.pbf");
    let new = dir.path().join("new.osm.pbf");
    write_blobs(&old, &[Blob::Nodes(&[1, 2, 3]), Blob::Ways(&[100, 200])]);
    write_blobs(&new, &[Blob::Nodes(&[1, 2, 3, 4]), Blob::Ways(&[100, 200])]);
    assert_both_paths(&old, &new, &[], 1, None);
    assert_both_paths(&old, &new, &["-c"], 1, None);
}

// ---------------------------------------------------------------------------
// Repeated IDs: canonical order admits an ID twice in a row. Both merges pair
// its occurrences in order, wherever the blobs end; derive refuses a change
// to one, which an OSC cannot express.
// ---------------------------------------------------------------------------

/// Write `layout` both with indexdata (`<name>.osm.pbf`) and without it
/// (`<name>-raw.osm.pbf`), so a case runs through both merges.
fn write_both(dir: &Path, name: &str, layout: &[Blob]) -> [std::path::PathBuf; 2] {
    let indexed = dir.join(format!("{name}.osm.pbf"));
    let raw = dir.join(format!("{name}-raw.osm.pbf"));
    write_blobs(&indexed, layout);
    write_blobs_unindexed(&raw, layout);
    [indexed, raw]
}

/// Run `diff --format osc` at `jobs` and return (exit code, stderr).
fn run_derive_jobs(old: &Path, new: &Path, osc: &Path, jobs: &str) -> (Option<i32>, String) {
    let invocation_scratch = pbfhogg_test_scratch::scratch();
    let out = CliInvoker::new(&invocation_scratch)
        .arg("diff")
        .arg("--format")
        .arg("osc")
        .arg("-o")
        .arg(osc)
        .arg("-j")
        .arg(jobs)
        .arg(old)
        .arg(new)
        .run();
    (out.status.code(), out.stderr_str())
}

/// Assert `diff --format osc` exits `code` at `-j 1` and `-j 4`, with
/// `needle` in stderr when given, and publishes nothing when it refuses.
fn assert_derive(dir: &Path, old: &Path, new: &Path, code: i32, needle: Option<&str>) {
    for jobs in ["1", "4"] {
        let osc = dir.join(format!("out-{jobs}.osc"));
        let (got, stderr) = run_derive_jobs(old, new, &osc, jobs);
        assert_eq!(
            got,
            Some(code),
            "derive -j {jobs} {old:?} {new:?}: expected exit {code}; stderr:\n{stderr}"
        );
        if let Some(needle) = needle {
            assert!(
                stderr.contains(needle),
                "derive -j {jobs}: expected {needle:?} in stderr; got:\n{stderr}"
            );
        }
        if code == 2 {
            assert!(!osc.exists(), "a refused derive must publish nothing");
        }
        std::fs::remove_file(&osc).ok();
    }
}

/// Two identical `n1` records, split into two blobs on one side and packed
/// into one on the other, are two common pairs on every route. The block
/// merge used to pair the first, call the second new `n1` created once the
/// old block ran out, and then the old side's second blob deleted - while
/// the unindexed element stream said identical. Derive turned that
/// into a create and a delete of `n1`, which applied removes the node.
#[test]
fn repeated_ids_pair_in_order_whatever_the_blob_layout() {
    let dir = crate::common::test_scratch();
    let split = write_both(
        dir.path(),
        "split",
        &[Blob::Nodes(&[1]), Blob::Nodes(&[1]), Blob::Nodes(&[2])],
    );
    let packed = write_both(dir.path(), "packed", &[Blob::Nodes(&[1, 1, 2])]);
    let tail = write_both(
        dir.path(),
        "tail",
        &[Blob::Nodes(&[1]), Blob::Nodes(&[1, 2])],
    );
    let all = [&split, &packed, &tail];
    for a in all {
        for b in all {
            for (old, new) in [(&a[0], &b[0]), (&a[1], &b[1]), (&a[0], &b[1])] {
                for args in [&[][..], &["-c"][..]] {
                    assert_both_paths(
                        old,
                        new,
                        args,
                        0,
                        Some("No differences in what was compared"),
                    );
                }
                // Unchanged repeats need no OSC statement, so derive answers
                // them, with no change.
                assert_derive(dir.path(), old, new, 0, None);
            }
        }
    }
}

/// Repeats that differ in number pair as far as both sides go, whatever the
/// blobs: three old `n1` against two new ones is two common and one
/// deleted, on both merges.
#[test]
fn surplus_repeats_are_single_sided_in_order() {
    let dir = crate::common::test_scratch();
    let old = write_both(
        dir.path(),
        "old",
        &[Blob::Nodes(&[1]), Blob::Nodes(&[1, 1]), Blob::Nodes(&[2])],
    );
    let new = write_both(
        dir.path(),
        "new",
        &[Blob::Nodes(&[1, 1]), Blob::Nodes(&[2])],
    );
    for (o, n) in [(&old[0], &new[0]), (&old[1], &new[1])] {
        let invocation_scratch = pbfhogg_test_scratch::scratch();
        for jobs in ["1", "4"] {
            let out = CliInvoker::new(&invocation_scratch)
                .arg("diff")
                .arg(o)
                .arg(n)
                .arg("-j")
                .arg(jobs)
                .run();
            assert_eq!(out.status.code(), Some(1), "{}", out.stderr_str());
            let text = String::from_utf8_lossy(&out.stdout).into_owned();
            let lines: Vec<&str> = text.lines().filter(|l| l.contains("n1")).collect();
            assert_eq!(lines.len(), 3, "three n1 lines; got:\n{text}");
            assert_eq!(
                lines.iter().filter(|l| l.starts_with('-')).count(),
                1,
                "exactly one n1 deleted; got:\n{text}"
            );
            assert!(
                !lines.iter().any(|l| l.starts_with('+')),
                "no n1 created; got:\n{text}"
            );
        }
    }
}

/// A block whose repeats would hold it at the boundary ID still has its claim
/// checked: new `[1, 1, 2]` claiming its last node is 1, against old
/// `[1] | [2]`, is refused rather than trusted to emit the held tail as
/// created.
#[test]
fn a_held_repeat_does_not_hide_an_understated_max_id() {
    let dir = crate::common::test_scratch();
    let old = dir.path().join("old.osm.pbf");
    let honest = dir.path().join("new.osm.pbf");
    let lying = dir.path().join("lying.osm.pbf");
    write_blobs(&old, &[Blob::Nodes(&[1]), Blob::Nodes(&[2])]);
    write_blobs(&honest, &[Blob::Nodes(&[1, 1, 2])]);
    let bytes = std::fs::read(&honest).expect("read fixture");
    let forged = crate::common::adversarial::mutate_blob_header_indexdata(&bytes, 1, |ix| {
        assert_eq!(ix.len(), 42, "fixture blob must carry a v3 index");
        ix[10..18].copy_from_slice(&1i64.to_le_bytes());
    });
    std::fs::write(&lying, forged).expect("write forged");
    assert_both_paths(&old, &honest, &[], 1, None);
    assert_both_paths(&old, &lying, &[], 2, Some("but the decoded blob"));
}

/// A claim-disjoint blob is emitted whole as one-sided, so its claim decides
/// which side of its peer its elements land on: new `[1, 2]` claiming
/// `[1, 1]` against old `[2]` once reported node 2 created and deleted at
/// once, in text, `-c`, `-q` and OSC alike. Decoding refuses the claim before
/// the run is emitted.
#[test]
fn a_one_sided_blob_with_an_understated_last_id_is_refused() {
    let dir = crate::common::test_scratch();
    let old = dir.path().join("old.osm.pbf");
    let honest = dir.path().join("new.osm.pbf");
    let lying = dir.path().join("lying.osm.pbf");
    write_blobs(&old, &[Blob::Nodes(&[2])]);
    write_blobs(&honest, &[Blob::Nodes(&[1, 2])]);
    let bytes = std::fs::read(&honest).expect("read fixture");
    let forged = crate::common::adversarial::forge_indexdata_range(&bytes, 1, 1, 1, None);
    std::fs::write(&lying, forged).expect("write forged");
    assert_both_paths(&old, &honest, &[], 1, None);
    for args in [&[][..], &["-c"], &["-q"]] {
        assert_both_paths(&old, &lying, args, 2, Some("but the decoded blob"));
    }
}

/// The lower edge of a claim routes a blob as much as its upper one: new
/// `[1, 2]` claiming `[2, 2]` against old `[1]` is emitted after old's `1`
/// as one-sided and would report node 1 deleted and created. Refused.
#[test]
fn a_one_sided_blob_with_an_overstated_first_id_is_refused() {
    let dir = crate::common::test_scratch();
    let old = dir.path().join("old.osm.pbf");
    let honest = dir.path().join("new.osm.pbf");
    let lying = dir.path().join("lying.osm.pbf");
    write_blobs(&old, &[Blob::Nodes(&[1])]);
    write_blobs(&honest, &[Blob::Nodes(&[1, 2])]);
    let bytes = std::fs::read(&honest).expect("read fixture");
    let forged = crate::common::adversarial::forge_indexdata_range(&bytes, 1, 2, 2, None);
    std::fs::write(&lying, forged).expect("write forged");
    assert_both_paths(&old, &honest, &[], 1, None);
    assert_both_paths(&old, &lying, &[], 2, Some("but the decoded blob"));
}

/// A mixed-sign claim cannot name its first element, so the header order
/// check weighs its `min_id` and cannot see the blob start before its
/// predecessor ends. Old `[-3] | [-2, -4, 1]` has exact claims and blocks in
/// order, yet `-2` sorts before `-3`; against new `[-2, -3, -4, 1]` the merge
/// reported `-2` created and deleted. Decoding the mixed-sign blob checks
/// its actual first element against the preceding blob's last.
#[test]
fn a_mixed_sign_blob_starting_before_its_predecessor_is_refused() {
    let dir = crate::common::test_scratch();
    let old = dir.path().join("old.osm.pbf");
    let new = dir.path().join("new.osm.pbf");
    write_blobs(&old, &[Blob::Nodes(&[-3]), Blob::Nodes(&[-2, -4, 1])]);
    write_blobs(&new, &[Blob::Nodes(&[-2, -3, -4, 1])]);
    assert_both_paths(
        &old,
        &new,
        &[],
        2,
        Some("before the id -3 that the preceding blob reaches by its indexdata"),
    );
}

/// The same refusal where the elements are in order and the indexdata of the
/// preceding blob is false. That blob is the same in both files, so nobody looks
/// into it, and the error says that its indexdata can be what is wrong.
#[test]
fn a_false_bound_of_a_skipped_blob_is_not_taken_for_an_element() {
    let dir = crate::common::test_scratch();
    let write = |name: &str, second: &'static [i64]| {
        let path = dir.path().join(name);
        write_blobs(&path, &[Blob::Nodes(&[-1, -2]), Blob::Nodes(second)]);
        let bytes = std::fs::read(&path).expect("read fixture");
        let forged = crate::common::adversarial::mutate_blob_header_indexdata(&bytes, 1, |ix| {
            ix[2..10].copy_from_slice(&(-4i64).to_le_bytes());
        });
        std::fs::write(&path, forged).expect("write forged");
        path
    };
    let old = write("old.osm.pbf", &[-3, -5, 1]);
    let new = write("new.osm.pbf", &[-3, -5, 2]);
    let (code, stderr) = run_diff_args(&old, &new, "1", &["-c"]);
    assert_eq!(code, Some(2), "{stderr}");
    assert!(
        stderr.contains("before the id -4 that the preceding blob reaches by its indexdata")
            && stderr.contains("or that indexdata is wrong"),
        "{stderr}"
    );
}

/// An OSC holds one statement per object, so derive refuses any change to an
/// ID that occurs more than once on either side, on both merges and in both
/// argument orders, while the text diff still answers it. Covered: a
/// modification of the second of two records, a surplus occurrence, and a
/// change next to a byte-identical blob pair that the merge never decodes -
/// including a mixed-sign one, whose range cannot name its first ID.
#[test]
fn derive_refuses_a_change_to_a_repeated_id() {
    let dir = crate::common::test_scratch();
    let cases: [(&str, &[Blob], &[Blob]); 4] = [
        (
            "modified",
            &[Blob::NodesAt(&[(1, 1), (1, 2)])],
            &[Blob::NodesAt(&[(1, 1), (1, 3)])],
        ),
        (
            "surplus",
            &[Blob::Nodes(&[1]), Blob::Nodes(&[1])],
            &[Blob::Nodes(&[1])],
        ),
        (
            "beside-equal",
            &[Blob::NodesAt(&[(1, 1)]), Blob::NodesAt(&[(1, 2), (3, 3)])],
            &[Blob::NodesAt(&[(1, 4)]), Blob::NodesAt(&[(1, 2), (3, 3)])],
        ),
        (
            "beside-mixed-sign",
            &[
                Blob::NodesAt(&[(-1, 1)]),
                Blob::NodesAt(&[(-1, 2), (-2, 5), (2, 6)]),
            ],
            &[
                Blob::NodesAt(&[(-1, 3)]),
                Blob::NodesAt(&[(-1, 2), (-2, 5), (2, 6)]),
            ],
        ),
    ];
    for (name, old_layout, new_layout) in cases {
        let old = write_both(dir.path(), &format!("{name}-old"), old_layout);
        let new = write_both(dir.path(), &format!("{name}-new"), new_layout);
        for (o, n) in [
            (&old[0], &new[0]),
            (&old[1], &new[1]),
            (&new[0], &old[0]),
            (&new[1], &old[1]),
        ] {
            assert_both_paths(o, n, &[], 1, None);
            assert_derive(dir.path(), o, n, 2, Some("repeated ID"));
        }
    }
}

/// The repeat check refuses nothing it should answer: a change beside an
/// identical blob whose range spans negative and positive IDs, with no ID
/// repeated, is derived. Skipping that pair would leave the check only the
/// range's lower bound (ID 0) for its first ID, which sorts before the
/// changed `n-1` and reads as disorder.
#[test]
fn derive_answers_a_change_beside_a_mixed_sign_identical_blob() {
    let dir = crate::common::test_scratch();
    let old = write_both(
        dir.path(),
        "old",
        &[Blob::NodesAt(&[(-1, 1)]), Blob::NodesAt(&[(-2, 5), (2, 6)])],
    );
    let new = write_both(
        dir.path(),
        "new",
        &[Blob::NodesAt(&[(-1, 3)]), Blob::NodesAt(&[(-2, 5), (2, 6)])],
    );
    for (o, n) in [(&old[0], &new[0]), (&old[1], &new[1])] {
        assert_derive(dir.path(), o, n, 1, None);
    }
}
