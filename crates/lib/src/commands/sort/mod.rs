//! Sort a PBF file into standard order. Equivalent to `osmium sort`.
//!
//! Blob-level permutation sort through the merge engine shared with
//! `cat --dedupe` (`commands::blob_merge`): index each blob's element type +
//! ID range, order the index, write in order. Non-overlapping blobs pass
//! through as raw bytes; overlapping blobs are decoded and merged via a
//! streaming sweep. Large overlap components spill indexed records into
//! scratch on the output's filesystem and merge disjoint ID ranges on
//! parallel workers. Each path streams framed output in plan order.

use crate::commands::blob_merge::{self, IndexPolicy};
use crate::read::input::InputSource;
use crate::write::WriteOptions;

use super::{HeaderOverrides, Result, writer_from_header_bytes};

/// Statistics from a sort operation.
pub struct SortStats {
    pub nodes: u64,
    pub ways: u64,
    pub relations: u64,
    /// Elements in passthrough blobs whose count came from unverified
    /// `BlobHeader.indexdata` rather than from a decode: a blob of a
    /// declared-sorted indexed input is never decoded, so its count is the
    /// file's own claim about itself, reported apart from the observed
    /// counts so a lying indexdata cannot move them unseen.
    pub passthrough_claimed: u64,
    pub blobs_passthrough: u64,
    pub blobs_rewritten: u64,
    /// Blobs holding no element, left out of the output.
    pub blobs_omitted: u64,
    /// Every input data blob: passthrough, rewritten and omitted together.
    pub blobs_total: u64,
}

impl SortStats {
    pub fn write_summary(&self, w: &mut impl std::io::Write) -> std::io::Result<()> {
        writeln!(
            w,
            "Sorted {} nodes, {} ways, {} relations ({} blobs: {} passthrough, {} rewritten{})",
            self.nodes,
            self.ways,
            self.relations,
            self.blobs_total,
            self.blobs_passthrough,
            self.blobs_rewritten,
            omitted_clause(self.blobs_omitted),
        )?;
        if self.passthrough_claimed > 0 {
            writeln!(
                w,
                "  plus {} elements in blobs copied through without decoding, per \
                 their indexdata (unverified)",
                self.passthrough_claimed,
            )?;
        }

        Ok(())
    }
}

/// The summary's omitted count, shown only when there is one.
pub(crate) fn omitted_clause(omitted: u64) -> String {
    if omitted == 0 {
        String::new()
    } else {
        format!(", {omitted} omitted")
    }
}

/// Sort a PBF file into standard order (nodes -> ways -> relations, by ID).
///
/// Uses blob-level permutation sort. Non-overlapping blobs are passed
/// through as raw bytes; overlapping blobs are decoded, sorted, and
/// re-encoded. Large overlap components use scratch beside the staging
/// output to merge concurrently over disjoint ID ranges.
///
/// The input is read in several passes, so it must be a regular file
/// (`InvalidArgument` otherwise), and is pinned for the run
/// (see [`InputSource::pin`](crate::read::input::InputSource::pin)): a path
/// is pinned here, a caller's [`PinnedInput`](crate::read::input::PinnedInput) is used as it is. Where a later
/// open cannot reach the pinned file, an input replaced mid-run fails with
/// `InputReplaced`.
pub fn sort<'a>(
    input: impl Into<InputSource<'a>>,
    output: impl crate::output::BindOutput,
    opts: &WriteOptions,
    overrides: &HeaderOverrides,
    host: &crate::host::Host,
) -> Result<SortStats> {
    let host = &host.enter()?;
    let output = crate::output::bind_unissued(output, &host.invocation)?;
    sort_with(
        input,
        output,
        &SortOptions {
            write: *opts,
            distrust_metadata: false,
        },
        overrides,
        host,
    )
}

/// Configuration for [`sort_with`].
#[derive(Clone, Copy, Debug)]
pub struct SortOptions {
    /// Output compression, backend and the shared input flags.
    pub write: WriteOptions,
    /// Believe no claim the input makes about itself: decode every blob,
    /// checking its order and scanning its kind, ID range, count, bbox and
    /// tag keys, as for an input whose header does not claim
    /// `Sort.Type_then_ID`. A blob whose indexdata or tagdata the scan
    /// contradicts is reframed under the scanned ones (every other header
    /// field kept); an internally unsorted blob is rewritten in order. The
    /// repair for a file refused as `Unsorted` while its header claims
    /// sorted, which the default fast path copies unchanged because it
    /// believes that claim and the blobs' indexdata. Waives the indexdata
    /// precondition (`force` is not needed alongside it) and accepts a
    /// partially indexed input.
    pub distrust_metadata: bool,
}

/// [`sort`] with every option: see [`SortOptions`].
pub fn sort_with<'a>(
    input: impl Into<InputSource<'a>>,
    output: impl crate::output::BindOutput,
    opts: &SortOptions,
    overrides: &HeaderOverrides,
    host: &crate::host::Host,
) -> Result<SortStats> {
    let host = &host.enter()?;
    let output = crate::output::bind_unissued(output, &host.invocation)?;
    host.invocation.check()?;
    let result = sort_to(input, &output, opts, overrides, host)?;
    output.publish()?;
    Ok(result)
}

/// [`sort_with`] writing to a borrowed output it does not publish.
#[cfg_attr(feature = "hotpath", hotpath::measure)]
pub(crate) fn sort_to<'a>(
    input: impl Into<InputSource<'a>>,
    output: &crate::output::BoundOutput,
    opts: &SortOptions,
    overrides: &HeaderOverrides,
    host: &crate::host::Entered<'_>,
) -> Result<SortStats> {
    let ranges = blob_merge::RangeConfig {
        parent: output
            .path()
            .parent()
            .unwrap_or_else(|| std::path::Path::new(".")),
        min_records: crate::tunables::SORT_RANGE_MIN_RECORDS,
        target_records: crate::tunables::SORT_RANGE_TARGET_RECORDS,
        mode: blob_merge::RangeMode::Sort,
    };
    sort_to_with_ranges(input, output, opts, overrides, Some(ranges), host)
}

#[allow(clippy::too_many_lines)]
fn sort_to_with_ranges<'a>(
    input: impl Into<InputSource<'a>>,
    output: &crate::output::BoundOutput,
    opts: &SortOptions,
    overrides: &HeaderOverrides,
    ranges: Option<blob_merge::RangeConfig<'_>>,
    host: &crate::host::Entered<'_>,
) -> Result<SortStats> {
    let SortOptions {
        write:
            WriteOptions {
                compression,
                backend,
                direct_reads: direct_io,
                force,
            },
        distrust_metadata,
    } = *opts;
    // Every pass below opens the input again, each through its own open
    // file description (the front read, pass 1's header walker and pass 2's
    // source), and each is derived from this one pin, so a file renamed over
    // the input mid-run cannot be read partly from each: where
    // `/proc/self/fd` reopens the pin every open reaches the pinned file,
    // otherwise on Unix a replaced input fails the run (`PinnedInput` says
    // what it does off Unix). Taken before any other open of it.
    let pin = input.into().pin(host)?;
    // The indexdata precondition is answered by a front read of its own,
    // dropped at once: pass 1's walker reads the header again on its own
    // description (`FADV_RANDOM`, or `O_DIRECT` under `--direct-io`).
    // Distrusting metadata reads no indexdata, so it needs none: pass 1
    // decodes every blob whatever it carries.
    let indexed = distrust_metadata
        || crate::commands::input_front::InputFront::open(&pin, direct_io, host)?
            .require_indexdata(
                force,
                "input PBF has no blob-level indexdata. Without indexdata, every blob must be \
                 decompressed to scan element IDs (significantly slower).",
                host,
            )?;
    if distrust_metadata {
        crate::host::diag!(
            host.diagnostics,
            Note,
            "sort.distrust_metadata",
            "believing no header sort claim, indexdata or tagdata; pass 1 decodes every \
             blob payload"
        );
    }
    if !indexed {
        crate::host::diag!(
            host.diagnostics,
            Warning,
            "sort.unindexed_fallback",
            "sorting without indexdata; every blob must be decompressed to scan element IDs"
        );
        host.invocation.counter("sort_unindexed_fallback", 1);
    }

    if let Ok(meta) = pin.metadata() {
        host.invocation.counter("sort_total_bytes_in", meta.len());
    }

    // On bygg at 5bd0c9e4, speculative block retention avoided 3,205
    // inflates on Denmark wide overlap for 0.2-0.7% warm wall and about
    // 512 MiB more peak anon. Keep the decoded blocks local to pass 1.
    // Building final ranges during proof is also declined: pass 2
    // rereads and inflates only rewritten frames. Cold unsorted Germany
    // (bygg, 318efea5) rewrote 6 of 62,461 frames, and its whole write
    // loop was under 4% of wall. Scaling the trial above to every
    // rewritten frame on wide overlap gives about 4-5% warm wall. Both
    // are below the 10% that would fund the redesign. The passthrough
    // copy that follows pass 1 is needed output, not duplicated work.
    // Pass 1: Build blob index
    host.invocation.marker("SORT_PASS1_START");
    crate::host::diag!(
        host.diagnostics,
        Progress,
        "sort.pass1",
        "Pass 1: indexing blobs..."
    );
    host.invocation.marker("SORT_INDEX_BUILD_START");
    // Any input order is accepted (sorting it is the point). The walk
    // refuses a partially indexed input, as every command-input walk does;
    // a wholly unindexed one takes the payload scan.
    let (headers, indexed) = blob_merge::index_inputs(
        std::slice::from_ref(&pin),
        &IndexPolicy {
            require_sorted: None,
            accept_partial_index: false,
            distrust_metadata,
            order_versions: true,
        },
        direct_io,
        host,
    )?;
    host.invocation.marker("SORT_INDEX_BUILD_END");
    let blobs_total = indexed.frames.len() as u64 + indexed.omitted;
    crate::host::diag!(
        host.diagnostics,
        Progress,
        "sort.indexed",
        "  {blobs_total} OSMData blobs indexed"
    );
    host.invocation.counter("sort_blobs_total", blobs_total);

    host.invocation.marker("SORT_OVERLAP_DETECT_START");
    let plan = blob_merge::plan(indexed, &headers);
    host.invocation.marker("SORT_OVERLAP_DETECT_END");
    // `sort_blobs_overlap` counts blobs whose range overlaps a same-kind
    // neighbour; blobs rewritten only for intra-blob disorder are counted
    // apart, so the two attributions stay disjoint.
    let overlap_count = plan.overlapping;
    let intra_unsorted_blobs = plan.intra_unsorted;
    host.invocation.counter("sort_blobs_overlap", overlap_count);
    host.invocation
        .counter("sort_blobs_intra_unsorted", intra_unsorted_blobs);
    if overlap_count > 0 {
        crate::host::diag!(
            host.diagnostics,
            Progress,
            "sort.overlap_runs",
            "  {overlap_count} blobs in overlap runs (decode + re-encode)"
        );
    }
    if intra_unsorted_blobs > 0 {
        crate::host::diag!(
            host.diagnostics,
            Progress,
            "sort.intra_unsorted",
            "  {intra_unsorted_blobs} blobs internally unsorted (decode + re-encode)"
        );
    }
    host.invocation
        .counter("sort_blobs_restructured", plan.restructured);
    host.invocation.counter("sort_blobs_omitted", plan.omitted);
    host.invocation
        .counter("sort_false_indexdata_replaced", plan.false_claims_replaced);
    if plan.restructured > 0 {
        crate::host::diag!(
            host.diagnostics,
            Note,
            "sort.restructured",
            "{} blobs held blocks no single index describes (kinds changing across \
             groups, or a group carrying more than one element field); each kind's \
             elements were decoded and re-encoded in type order, as overlapping blobs are",
            plan.restructured
        );
    }
    if plan.omitted > 0 {
        crate::host::diag!(
            host.diagnostics,
            Note,
            "sort.omitted",
            "{} blobs held no elements and were omitted, with any unknown fields they \
             carried",
            plan.omitted
        );
    }
    if plan.false_claims_replaced > 0 {
        crate::host::diag!(
            host.diagnostics,
            Note,
            "sort.false_indexdata",
            "{} blobs carried indexdata their payload contradicts (or, when distrusting \
             metadata, tagdata); they were copied under indexdata and tagdata scanned \
             from the payload",
            plan.false_claims_replaced
        );
    }

    host.invocation.marker("SORT_PASS1_END");

    // Pass 2: Write in sorted order
    host.invocation.marker("SORT_PASS2_START");
    crate::host::diag!(
        host.diagnostics,
        Progress,
        "sort.pass2",
        "Pass 2: writing sorted output..."
    );
    host.invocation.marker("SORT_WRITER_SETUP_START");
    let header_bytes = super::output_header::build(
        &headers,
        &super::output_header::OutputFacts::sorted(plan.ways()),
        overrides,
        host,
    )?
    .bytes;
    let mut writer = writer_from_header_bytes(output, compression, &header_bytes, backend, host)?;
    host.invocation.marker("SORT_WRITER_SETUP_END");

    let sources = blob_merge::open_sources(
        vec![pin],
        direct_io,
        backend.supports_copy_range(),
        &host.invocation,
    )?;
    host.invocation
        .counter("sort_overlap_runs", plan.runs.len());

    // Overlap runs are swept on worker threads while this loop writes, so
    // SORT_WRITE_LOOP spans both (the separate SORT_OVERLAP_PARALLEL phase of
    // the earlier collect-then-write shape no longer exists).
    host.invocation.marker("SORT_WRITE_LOOP_START");
    let counts =
        blob_merge::write_sort_plan(&plan, &sources, &mut writer, compression, ranges, host)?;
    host.invocation.marker("SORT_WRITE_LOOP_END");

    host.invocation
        .counter("sort_blobs_passthrough", counts.blobs_passthrough);
    host.invocation
        .counter("sort_blobs_rewritten", counts.blobs_rewritten);
    host.invocation
        .counter("sort_copy_range_calls", counts.copy_range_calls);
    host.invocation
        .counter("sort_copy_range_coalesced", counts.copy_range_coalesced);

    host.invocation.marker("SORT_FLUSH_START");
    // WAIT_WRITER spans the main thread's wait on the writer worker
    // to drain the coalesced `copy_file_range` (or its uring / userspace
    // fallback equivalent). On already-sorted input this is ~94 %
    // of wall, which `brokkr sidecar --durations` shows as the WAIT_WRITER
    // span (`--stalls` reads `*_wait_ns` counters, not marker pairs).
    host.invocation.marker("WAIT_WRITER_START");
    writer.flush()?;
    host.invocation.marker("WAIT_WRITER_END");
    host.invocation.marker("SORT_FLUSH_END");
    if let Ok(meta) = std::fs::metadata(output.path()) {
        host.invocation.counter("sort_total_bytes_out", meta.len());
    }
    host.invocation.marker("SORT_PASS2_END");
    Ok(SortStats {
        nodes: counts.nodes,
        ways: counts.ways,
        relations: counts.relations,
        passthrough_claimed: counts.passthrough_claimed,
        blobs_passthrough: counts.blobs_passthrough,
        blobs_rewritten: counts.blobs_rewritten,
        blobs_omitted: plan.omitted,
        blobs_total: plan.blobs_total(),
    })
}

#[cfg(test)]
mod range_tests {
    use super::*;
    use crate::block_builder::{BlockBuilder, HeaderBuilder, Metadata};
    use crate::content::{Prepass, write_full_record};
    use crate::osm_id::osm_id_ordinal;
    use crate::writer::{Compression, PbfWriter};
    use crate::{BlobReader, Element, ElementReader};
    use protohoggr::{
        encode_bytes_field, encode_int64_field, encode_sint64_field, encode_varint,
        zigzag_encode_64,
    };
    use std::io::{BufReader, BufWriter};
    use std::path::Path;

    fn fixture(
        path: &Path,
        header: HeaderBuilder<'_>,
        write: impl FnOnce(&mut PbfWriter<BufWriter<std::fs::File>>),
    ) {
        let file = std::fs::File::create(path).expect("fixture");
        let mut writer = PbfWriter::new(BufWriter::new(file), Compression::default());
        writer
            .write_header(&header.build().expect("header"))
            .expect("write header");
        write(&mut writer);
        writer.flush().expect("flush fixture");
    }

    fn run(input: &Path, output: &Path, target: Option<u64>) -> Result<SortStats> {
        let owner = crate::host::Host::for_tests();
        let host = owner.entered();
        let output = crate::output::Output::new(
            output,
            crate::output::Overwrite::Refuse,
            &crate::host::Diagnostics::discard(),
        )?
        .bind(&owner.invocation)?;
        let options = SortOptions {
            write: WriteOptions {
                force: true,
                ..WriteOptions::default()
            },
            distrust_metadata: false,
        };
        let ranges = target.map(|target_records| blob_merge::RangeConfig {
            parent: input.parent().expect("fixture directory"),
            min_records: 1,
            target_records,
            mode: blob_merge::RangeMode::Sort,
        });
        let stats = sort_to_with_ranges(
            input,
            &output,
            &options,
            &HeaderOverrides::default(),
            ranges,
            &host,
        )?;
        output.publish()?;
        Ok(stats)
    }

    fn read(path: &Path, visit: impl for<'a> FnMut(Element<'a>)) {
        let file = std::fs::File::open(path).expect("open output");
        ElementReader::for_tests(BufReader::new(file))
            .expect("read header")
            .for_each(visit)
            .expect("read elements");
    }

    fn full_stream(path: &Path) -> Vec<u8> {
        let mut bytes = Vec::new();
        read(path, |element| {
            let id = match &element {
                Element::Node(n) => n.id(),
                Element::DenseNode(n) => n.id(),
                Element::Way(w) => w.id(),
                Element::Relation(r) => r.id(),
            };
            write_full_record(&element, id, Prepass::default(), None, &mut bytes)
                .expect("element record");
        });
        bytes
    }

    fn compare(input: &Path, target: u64, check: impl FnOnce(&Path, &Path, SortStats)) {
        let baseline = input.with_extension("serial.pbf");
        let partitioned = input.with_extension("ranges.pbf");
        let expected = run(input, &baseline, None).expect("serial sort");
        let actual = run(input, &partitioned, Some(target)).expect("range sort");
        assert_eq!(full_stream(&baseline), full_stream(&partitioned));
        assert_eq!(actual.nodes, expected.nodes);
        assert_eq!(actual.ways, expected.ways);
        assert_eq!(actual.relations, expected.relations);
        assert_eq!(actual.blobs_rewritten, expected.blobs_rewritten);
        assert_eq!(actual.blobs_passthrough, expected.blobs_passthrough);
        assert_eq!(actual.passthrough_claimed, expected.passthrough_claimed);
        check(&baseline, &partitioned, actual);
    }

    #[test]
    fn scrambled_component_is_split_at_many_points() {
        let dir = pbfhogg_test_scratch::scratch();
        let input = dir.path().join("scrambled.pbf");
        fixture(&input, HeaderBuilder::new(), |writer| {
            let mut builder = BlockBuilder::new();
            for frame in (1..=24).rev() {
                for row in (0..100).rev() {
                    let metadata = Metadata {
                        version: 1,
                        timestamp: 123,
                        changeset: 4,
                        uid: 5,
                        user: "mapper",
                        visible: true,
                    };
                    builder.add_node(
                        i64::from(row) * 24 + frame,
                        row,
                        0,
                        [("k", "v")],
                        (row % 2 == 0).then_some(&metadata),
                    );
                }
                writer
                    .write_primitive_block(builder.take().expect("encode").expect("nodes"))
                    .expect("write nodes");
            }
        });
        compare(&input, 47, |_, partitioned, stats| {
            assert_eq!((stats.nodes, stats.blobs_rewritten), (2400, 24));
            let file = std::fs::File::open(partitioned).expect("open output");
            let decoded = BlobReader::new(BufReader::new(file))
                .collect::<Result<Vec<_>>>()
                .expect("read blobs");
            assert!(
                decoded.len() > 50,
                "range tasks must have flushed their own blocks"
            );
        });
    }

    #[test]
    fn an_aligned_split_preserves_bytes() {
        let dir = pbfhogg_test_scratch::scratch();
        let input = dir.path().join("aligned.pbf");
        let cap = i64::try_from(crate::tunables::DEFAULT_ELEMENT_CAP.get()).expect("small cap");
        fixture(&input, HeaderBuilder::new(), |writer| {
            let mut builder = BlockBuilder::new();
            for first_id in [1, 2] {
                for index in (0..cap).rev() {
                    let id = 2 * index + first_id;
                    builder.add_node(id, 10, -20, [], None);
                }
                writer
                    .write_primitive_block(builder.take().expect("encode").expect("nodes"))
                    .expect("write nodes");
            }
        });
        compare(&input, cap.unsigned_abs(), |baseline, partitioned, _| {
            assert_eq!(
                std::fs::read(baseline).expect("serial bytes"),
                std::fs::read(partitioned).expect("range bytes"),
            );
        });
    }

    #[test]
    fn history_keeps_versions_and_occurrences_in_file_order_within_ties() {
        let dir = pbfhogg_test_scratch::scratch();
        let input = dir.path().join("history.pbf");
        let header = HeaderBuilder::new()
            .historical()
            .optional_feature(crate::HeaderBlock::LOCATIONS_ON_WAYS);
        fixture(&input, header, |writer| {
            let mut builder = BlockBuilder::new();
            for frame in [
                &[
                    (8, 1, "last"),
                    (4, 3, "v3"),
                    (4, 1, "first"),
                    (4, 1, "again"),
                ][..],
                &[(4, 2, "v2"), (1, 1, "low"), (4, 1, "later frame")][..],
            ] {
                for &(id, version, name) in frame {
                    let metadata = Metadata {
                        version,
                        timestamp: 12_345,
                        changeset: 2,
                        uid: 3,
                        user: "mapper",
                        visible: version != 3,
                    };
                    builder.add_way_with_locations(
                        id,
                        [("name", name)],
                        &[1, 2],
                        &[(12, 34), (56, 78)],
                        Some(&metadata),
                    );
                }
                writer
                    .write_primitive_block(builder.take().expect("encode").expect("ways"))
                    .expect("write ways");
            }
        });
        compare(&input, 1, |_, partitioned, stats| {
            assert_eq!(stats.ways, 7);
            let mut names = Vec::new();
            read(partitioned, |element| {
                let Element::Way(way) = element else {
                    panic!("expected way")
                };
                if way.id() == 4 {
                    let (_, name) = way.tags().next().expect("name tag");
                    names.push(name.to_owned());
                }
            });
            assert_eq!(names, ["first", "again", "later frame", "v2", "v3"]);
        });
    }

    #[test]
    fn signed_ids_use_osm_order_including_extremes() {
        let dir = pbfhogg_test_scratch::scratch();
        let input = dir.path().join("signed.pbf");
        let frames = [[i64::MIN, -2, 0, 21], [-1, i64::MAX, -i64::MAX, 1]];
        fixture(&input, HeaderBuilder::new(), |writer| {
            let mut builder = BlockBuilder::new();
            for frame in frames {
                for id in frame {
                    builder.add_node(id, 1, 2, [], None);
                }
                writer
                    .write_primitive_block(builder.take().expect("encode").expect("nodes"))
                    .expect("write nodes");
            }
        });
        compare(&input, 1, |_, partitioned, _| {
            let mut seen = Vec::new();
            read(partitioned, |element| {
                let Element::DenseNode(node) = element else {
                    panic!("expected dense node")
                };
                seen.push(node.id());
            });
            let mut expected: Vec<_> = frames.into_iter().flatten().collect();
            expected.sort_by_key(|&id| osm_id_ordinal(id));
            assert_eq!(seen, expected);
        });
    }

    #[test]
    fn mixed_groups_and_kinds_are_partitioned_in_kind_order() {
        let dir = pbfhogg_test_scratch::scratch();
        let input = dir.path().join("mixed.pbf");
        fixture(&input, HeaderBuilder::new(), |writer| {
            for ids in [[8, 1], [5, 3]] {
                let mut group = Vec::new();
                for id in ids {
                    let mut way = Vec::new();
                    encode_int64_field(&mut way, 1, id);
                    encode_bytes_field(&mut group, 3, &way);
                    let mut node = Vec::new();
                    encode_sint64_field(&mut node, 1, id);
                    encode_sint64_field(&mut node, 8, 10);
                    encode_sint64_field(&mut node, 9, -20);
                    encode_bytes_field(&mut group, 1, &node);
                    let mut relation = Vec::new();
                    encode_int64_field(&mut relation, 1, id);
                    let mut member = Vec::new();
                    encode_varint(&mut member, zigzag_encode_64(id));
                    encode_bytes_field(&mut relation, 8, &[1]); // role string index
                    encode_bytes_field(&mut relation, 9, &member);
                    encode_bytes_field(&mut relation, 10, &[1]); // member is a way
                    encode_bytes_field(&mut group, 4, &relation);
                }
                let mut block = Vec::new();
                encode_bytes_field(&mut block, 1, b"\x0a\x00\x0a\x05outer");
                encode_bytes_field(&mut block, 2, &group);
                writer
                    .write_primitive_block_no_indexdata(&block)
                    .expect("mixed blob");
            }
        });
        compare(&input, 1, |_, _, stats| {
            assert_eq!((stats.nodes, stats.ways, stats.relations), (4, 4, 4));
            assert_eq!(stats.blobs_rewritten, 2);
        });
    }

    #[test]
    fn sorted_indexed_frames_still_pass_through() {
        let dir = pbfhogg_test_scratch::scratch();
        let input = dir.path().join("ordered.pbf");
        fixture(&input, HeaderBuilder::new().sorted(), |writer| {
            let mut builder = BlockBuilder::new();
            for ids in [[1, 2], [3, 4]] {
                for id in ids {
                    builder.add_node(id, 2, 3, [], None);
                }
                writer
                    .write_primitive_block(builder.take().expect("encode").expect("nodes"))
                    .expect("write nodes");
            }
        });
        compare(&input, 1, |baseline, partitioned, stats| {
            assert_eq!((stats.blobs_passthrough, stats.blobs_rewritten), (2, 0));
            assert_eq!(
                std::fs::read(baseline).expect("serial bytes"),
                std::fs::read(partitioned).expect("range bytes"),
            );
        });
    }
}

#[cfg(test)]
#[cfg(feature = "linux-direct-io")]
mod tests {
    use super::*;
    use crate::block_builder::{BlockBuilder, HeaderBuilder};
    use crate::read::header_walker::tests::direct_opens;
    use crate::test_support::direct_reads_supported;
    use crate::writer::{Compression, PbfWriter};
    use std::path::Path;

    /// An indexed input whose header does not claim sorted order, so pass 1
    /// reads and scans every payload, with two overlapping node blobs and a
    /// way, so pass 2 sweeps a run.
    fn write_unsorted(path: &Path) {
        let file = std::fs::File::create(path).expect("create fixture");
        let mut writer = PbfWriter::new(
            std::io::BufWriter::with_capacity(crate::write::IO_BUF_BYTES, file),
            Compression::default(),
        );
        writer
            .write_header(&HeaderBuilder::new().build().expect("header"))
            .expect("write header");
        let none = std::iter::empty::<(&str, &str)>;
        let mut bb = BlockBuilder::new();
        for ids in [&[5_i64, 9][..], &[1, 2, 7][..]] {
            for &id in ids {
                bb.add_node(id, 10, 20, [("k", "v")].iter().copied(), None);
            }
            let bytes = bb.take().expect("encode").expect("block");
            writer.write_primitive_block(bytes).expect("write block");
        }
        bb.add_way(10, none(), &[1, 2], None);
        let bytes = bb.take().expect("encode").expect("block");
        writer.write_primitive_block(bytes).expect("write block");
        writer.flush().expect("flush fixture");
    }

    fn run(input: &Path, output: &Path, direct_reads: bool) -> Vec<u8> {
        let host_owner = crate::host::Host::for_tests();
        let host = host_owner.entered();
        let out = crate::output::Output::new(
            output,
            crate::output::Overwrite::Refuse,
            &crate::host::Diagnostics::discard(),
        )
        .expect("output");
        let opts = WriteOptions {
            direct_reads,
            ..WriteOptions::default()
        };
        let stats = sort(input, out, &opts, &HeaderOverrides::default(), &host).expect("sort");
        assert_eq!((stats.nodes, stats.ways, stats.blobs_rewritten), (5, 1, 2));
        std::fs::read(output).expect("read output")
    }

    /// `--direct-io` reaches pass 1: its walk opens the input `O_DIRECT` (the
    /// count is of direct walks, which the front read never opens), and the
    /// output is the buffered run's, byte for byte.
    #[test]
    fn direct_reads_walk_pass_1_direct() {
        let dir = crate::path_guard::tests::scratch();
        if !direct_reads_supported(dir.path(), "the whole test") {
            return;
        }
        let input = dir.path().join("unsorted.osm.pbf");
        write_unsorted(&input);
        let before = direct_opens();
        let buffered = run(&input, &dir.path().join("buffered.osm.pbf"), false);
        assert_eq!(direct_opens(), before, "a buffered run walked direct");
        let direct = run(&input, &dir.path().join("direct.osm.pbf"), true);
        assert_eq!(direct_opens(), before + 1, "pass 1 did not walk direct");
        assert_eq!(direct, buffered);
    }
}
