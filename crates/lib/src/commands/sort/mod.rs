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
use crate::write::OutputBackend;
use crate::writer::Compression;

use super::Result;
use crate::commands::header_overrides::HeaderOverrides;
use crate::commands::pbf_output::writer_from_header_bytes;

/// Options of [`sort`].
#[derive(Clone, Debug, Default)]
pub struct SortOptions {
    /// Decode every blob, instead of trusting what the header says about the
    /// order, and what the indexdata and the lists of tag keys say about the
    /// blobs.
    ///
    /// Use this for a file that says it is sorted but is not, or whose
    /// indexdata is wrong. The order of the elements in each blob is checked,
    /// and indexdata and tag keys that do not fit are replaced. To replace all
    /// of them and leave the order alone, see
    /// [`reindex`](crate::transform::reindex).
    ///
    /// Input without indexdata, or with indexdata on only some of its blobs, is
    /// then accepted too, and needs no
    /// [`allow_unindexed`](Self::allow_unindexed).
    pub distrust_blob_indexes: bool,
    /// Compression of the blobs that are encoded. Blobs that are copied keep
    /// the compression they have.
    pub compression: Compression,
    /// How the output is written. `None`, the default, is the
    /// [`Buffered`](OutputBackend::Buffered) backend.
    pub backend: Option<OutputBackend>,
    /// Read the input with `O_DIRECT`. Needs the `linux-direct-io` feature.
    ///
    /// This covers every read of the input, and none of the temporary files.
    pub direct_reads: bool,
    /// Accept input without indexdata, at the cost of decoding every blob.
    /// Input with indexdata on only some of its blobs is refused all the
    /// same, unless [`distrust_blob_indexes`](Self::distrust_blob_indexes) is
    /// on.
    pub allow_unindexed: bool,
    /// Header fields to write instead of the ones [`sort`] carries over.
    pub header: HeaderOverrides,
}

/// What [`sort`] wrote.
///
/// Each input blob with elements was copied or rewritten, and counts as one of
/// these.
#[non_exhaustive]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct SortStats {
    /// Nodes written, but for those in
    /// [`elements_copied_claimed`](Self::elements_copied_claimed).
    pub nodes_written: u64,
    /// Ways written, with the same exception.
    pub ways_written: u64,
    /// Relations written, with the same exception.
    pub relations_written: u64,
    /// Elements in the blobs that were copied without decoding them, as
    /// their indexdata has it. Nobody counted them: where the indexdata is
    /// wrong, so is this number.
    pub elements_copied_claimed: u64,
    /// Input blobs written with their data as it was, if with new indexdata.
    pub blobs_copied: u64,
    /// Input blobs that could not simply be copied: their range of IDs
    /// overlaps that of another, their elements are out of order, or no
    /// indexdata can describe them.
    pub blobs_rewritten: u64,
    /// Input blobs left out because they hold no element.
    pub blobs_omitted: u64,
}

impl SortStats {
    /// All input blobs that can hold elements.
    #[must_use]
    pub fn total_blobs(&self) -> u64 {
        self.blobs_copied + self.blobs_rewritten + self.blobs_omitted
    }

    /// The command line's summary.
    #[doc(hidden)]
    pub fn write_summary(&self, w: &mut impl std::io::Write) -> std::io::Result<()> {
        writeln!(
            w,
            "Sorted {} nodes, {} ways, {} relations ({} blobs: {} passthrough, {} rewritten{})",
            self.nodes_written,
            self.ways_written,
            self.relations_written,
            self.total_blobs(),
            self.blobs_copied,
            self.blobs_rewritten,
            blob_merge::omitted_clause(self.blobs_omitted),
        )?;
        if self.elements_copied_claimed > 0 {
            writeln!(
                w,
                "  plus {} elements in blobs copied through without decoding, per \
                 their indexdata (unverified)",
                self.elements_copied_claimed,
            )?;
        }

        Ok(())
    }
}

/// Put the elements of a PBF in the standard order: nodes, then ways, then
/// relations, each by ID.
///
/// - IDs come in the order 0, -1, -2 and so on, then 1, 2 and so on.
/// - Every record is kept. Those of one ID, as in a file with history, are put
///   in the order of their versions, and of the same version in the order the
///   input has them.
/// - An input with indexdata that says it is sorted, and has no blobs that
///   overlap, takes little more than copying it.
///
/// # Input
///
/// The input is read more than once, and pinned for the run: see
/// [`InputSource::pin`](crate::InputSource::pin).
///
/// If its header says that it is sorted, the elements in each blob are believed
/// to be in order, and the blobs to hold the IDs that their indexdata claims.
/// Where either is wrong, the output can be out of order without an error; see
/// [`distrust_blob_indexes`](SortOptions::distrust_blob_indexes). If the header
/// does not say so, every blob is decoded to check both.
///
/// # Output
///
/// The output has a header of its own, which declares it sorted. It carries over
/// whether the input has history, the source, the replication state and the
/// bounding box. If the input declares `LocationsOnWays`, so does the output,
/// and its ways keep their locations. What else pbfhogg can store with ways for
/// later runs is declared only if all blobs of ways are copied.
/// [`header`](SortOptions::header) comes last.
///
/// Blobs whose range of IDs overlaps no other, and whose elements are in order,
/// are copied; one without indexdata gets some. The elements of the others, and
/// of blobs that [indexdata cannot describe](crate::transform#indexdata), are
/// encoded anew. Coordinates are cut to 7 decimals
/// of a degree (toward zero) and times rounded down to the second. Fields
/// that pbfhogg does not know are dropped. Blobs that hold something other
/// than a header or elements are not written.
///
/// Where blobs with very many elements in all overlap, the sort writes temporary
/// files to the directory of the unfinished output. They can take more space
/// than the input, and the sort fails if there is no room for them.
///
/// # Errors
///
/// Besides the [errors every operation shares](crate::transform#errors), by
/// [`ErrorKind`](crate::ErrorKind):
///
/// - [`InvalidArgument`](crate::ErrorKind::InvalidArgument): the input is not a
///   regular file, or this build lacks the feature that the output backend
///   needs.
/// - [`MissingIndexdata`](crate::ErrorKind::MissingIndexdata): the input has no
///   indexdata and [`allow_unindexed`](SortOptions::allow_unindexed) is off, or
///   only some of the blobs have it. Neither is refused with
///   [`distrust_blob_indexes`](SortOptions::distrust_blob_indexes).
/// - [`Unsorted`](crate::ErrorKind::Unsorted): the header says that the input
///   is sorted, and a blob that had to be decoded is not. Not every such blob
///   is noticed.
/// - [`IndexdataMismatch`](crate::ErrorKind::IndexdataMismatch): a decoded blob
///   was seen not to be what its indexdata claims. Not every such blob is
///   noticed.
/// - [`UnlocatedWay`](crate::ErrorKind::UnlocatedWay): the input declares
///   `LocationsOnWays`, but a way that has to be encoded lacks locations for its
///   nodes.
/// - [`InvalidData`](crate::ErrorKind::InvalidData), besides for a PBF that
///   cannot be decoded: the copied blobs claim more elements than fit a `u64`.
///
/// # Example
///
/// [`Host`](crate::host::Host#example) shows how to build `host`.
///
/// ```rust,no_run
/// use std::path::Path;
///
/// use pbfhogg::transform::{SortOptions, sort};
/// use pbfhogg::{Output, Overwrite};
///
/// # fn run(host: &pbfhogg::host::Host) -> pbfhogg::Result<()> {
/// sort(
///     Path::new("survey.osm.pbf"),
///     Output::new(Path::new("sorted.osm.pbf"), Overwrite::Refuse, &host.diagnostics)?,
///     &SortOptions {
///         // For a file without indexdata.
///         allow_unindexed: true,
///         ..SortOptions::default()
///     },
///     host,
/// )?;
/// # Ok(())
/// # }
/// ```
pub fn sort<'a>(
    input: impl Into<InputSource<'a>>,
    output: impl crate::output::BindOutput,
    options: &SortOptions,
    host: &crate::host::Host,
) -> Result<SortStats> {
    let host = &host.enter()?;
    let output = crate::output::bind_unissued(output, &host.invocation)?;
    host.invocation.check()?;
    let result = sort_to(input, &output, options, host)?;
    output.publish_with(result)
}

/// [`sort`] writing to a borrowed output it does not publish.
#[cfg_attr(feature = "hotpath", hotpath::measure)]
fn sort_to<'a>(
    input: impl Into<InputSource<'a>>,
    output: &crate::output::BoundOutput,
    opts: &SortOptions,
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
    sort_to_with_ranges(input, output, opts, Some(ranges), host)
}

#[allow(clippy::too_many_lines)]
fn sort_to_with_ranges<'a>(
    input: impl Into<InputSource<'a>>,
    output: &crate::output::BoundOutput,
    opts: &SortOptions,
    ranges: Option<blob_merge::RangeConfig<'_>>,
    host: &crate::host::Entered<'_>,
) -> Result<SortStats> {
    let SortOptions {
        distrust_blob_indexes: distrust_metadata,
        compression,
        backend,
        direct_reads: direct_io,
        allow_unindexed,
        header: ref overrides,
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
                allow_unindexed,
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
    // refuses a partially indexed input unless metadata is distrusted; a
    // wholly unindexed one takes the payload scan.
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
    let backend = backend.unwrap_or(OutputBackend::Buffered);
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
        nodes_written: counts.nodes,
        ways_written: counts.ways,
        relations_written: counts.relations,
        elements_copied_claimed: counts.passthrough_claimed,
        blobs_copied: counts.blobs_passthrough,
        blobs_rewritten: counts.blobs_rewritten,
        blobs_omitted: plan.omitted,
    })
}

#[cfg(test)]
mod range_tests {
    use super::*;
    use crate::block_builder::{BlockBuilder, Metadata};
    use crate::content::{Prepass, write_full_record};
    use crate::osm_id::osm_id_ordinal;
    use crate::write::HeaderBuilder;
    use crate::writer::PbfWriter;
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
            allow_unindexed: true,
            ..SortOptions::default()
        };
        let ranges = target.map(|target_records| blob_merge::RangeConfig {
            parent: input.parent().expect("fixture directory"),
            min_records: 1,
            target_records,
            mode: blob_merge::RangeMode::Sort,
        });
        let stats = sort_to_with_ranges(input, &output, &options, ranges, &host)?;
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
        assert_eq!(actual.nodes_written, expected.nodes_written);
        assert_eq!(actual.ways_written, expected.ways_written);
        assert_eq!(actual.relations_written, expected.relations_written);
        assert_eq!(actual.blobs_rewritten, expected.blobs_rewritten);
        assert_eq!(actual.blobs_copied, expected.blobs_copied);
        assert_eq!(
            actual.elements_copied_claimed,
            expected.elements_copied_claimed
        );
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
            assert_eq!((stats.nodes_written, stats.blobs_rewritten), (2400, 24));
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
            assert_eq!(stats.ways_written, 7);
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
            assert_eq!(
                (
                    stats.nodes_written,
                    stats.ways_written,
                    stats.relations_written
                ),
                (4, 4, 4)
            );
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
            assert_eq!((stats.blobs_copied, stats.blobs_rewritten), (2, 0));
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
    use crate::block_builder::BlockBuilder;
    use crate::read::header_walker::tests::direct_opens;
    use crate::test_support::direct_reads_supported;
    use crate::write::HeaderBuilder;
    use crate::writer::PbfWriter;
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
        let opts = SortOptions {
            direct_reads,
            ..SortOptions::default()
        };
        let stats = sort(input, out, &opts, &host).expect("sort");
        assert_eq!(
            (
                stats.nodes_written,
                stats.ways_written,
                stats.blobs_rewritten
            ),
            (5, 1, 2)
        );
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
