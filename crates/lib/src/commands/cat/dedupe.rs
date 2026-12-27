//! Merge multiple sorted PBF files into one: pbfhogg's `osmium merge`, with a
//! different survivor among copies of one (type, ID, version) and no refusal
//! of a repeat inside one input (DEVIATIONS.md, "cat --dedupe").
//!
//! Two-pass blob-level merge through the engine shared with `sort`
//! (`commands::blob_merge`):
//!   Pass 1: Build blob index from all pinned sources, in argument order
//!   Pass 2: Write in sorted order - passthrough for non-overlapping blobs,
//!           sweep merge with dedup for overlapping blobs.
//!
//! Exact duplicates (same type, ID, version) across input files are removed.
//! This is common when merging geographic extracts that share border elements.
//! A normally ordered, single-kind blob with an isolated ID range keeps its
//! internal duplicates. Repeated pinned inputs still overlap, even when
//! their frames can share a decode.
//!
//! The output header is reconciled across every input's header by the same
//! owner every command uses (`commands::output_header::build`).

use crate::commands::blob_merge::{self, IndexPolicy, Plan};
use crate::commands::header_overrides::HeaderOverrides;
use crate::commands::pbf_output::writer_from_header_bytes;
use crate::error::{Error, Result};
use crate::read::input::{InputSource, PinnedInput};
use crate::write::OutputBackend;
use crate::writer::Compression;

/// Options of [`merge`].
#[derive(Clone, Debug, Default)]
pub struct MergeOptions {
    /// Compression of the blobs that are encoded. Blobs that are copied keep
    /// the compression they have.
    pub compression: Compression,
    /// How the output is written. `None`, the default, is the
    /// [`Buffered`](OutputBackend::Buffered) backend.
    pub backend: Option<OutputBackend>,
    /// Read the inputs with `O_DIRECT`. Needs the `linux-direct-io` feature.
    ///
    /// This covers every read of an input, and none of the temporary files.
    pub direct_reads: bool,
    /// Accept inputs without indexdata, at the cost of decoding every blob
    /// that has none.
    ///
    /// The first blob for elements decides whether an input has indexdata, even
    /// if it is empty.
    /// Later blobs without it are accepted whatever this says.
    pub allow_unindexed: bool,
    /// Header fields to write instead of the ones [`merge`] works out.
    pub header: HeaderOverrides,
}

/// What [`merge`] wrote.
///
/// Each input blob with elements was copied or rewritten, and counts as one of
/// these.
#[non_exhaustive]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct MergeStats {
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
    /// Copies of an element that were left out.
    pub duplicates_removed: u64,
    /// Input blobs written with their data as it was, if with new indexdata.
    pub blobs_copied: u64,
    /// Input blobs that could not simply be copied: their range of IDs
    /// overlaps that of another, their elements are out of order, or no
    /// indexdata can describe them. One counts here even where its data came
    /// out unchanged in the end.
    pub blobs_rewritten: u64,
    /// Input blobs left out because they hold no element.
    pub blobs_omitted: u64,
}

impl MergeStats {
    /// All input blobs that can hold elements.
    #[must_use]
    pub fn total_blobs(&self) -> u64 {
        self.blobs_copied + self.blobs_rewritten + self.blobs_omitted
    }

    /// The command line's summary.
    #[doc(hidden)]
    pub fn write_summary(&self, w: &mut impl std::io::Write) -> std::io::Result<()> {
        let total = self.nodes_written + self.ways_written + self.relations_written;
        writeln!(
            w,
            "Merged {total} elements: {} nodes, {} ways, {} relations \
             ({} blobs: {} passthrough, {} rewritten{}, {} duplicates removed)",
            self.nodes_written,
            self.ways_written,
            self.relations_written,
            self.total_blobs(),
            self.blobs_copied,
            self.blobs_rewritten,
            blob_merge::omitted_clause(self.blobs_omitted),
            self.duplicates_removed,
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

/// Combine sorted PBFs into one sorted PBF, without the copies of elements that
/// they share.
///
/// This is for files that share elements, such as extracts of neighbouring
/// regions. Records with the same kind, ID and version are copies of one
/// element, whatever else they hold; one without a version counts as version 0.
/// Of the copies in several inputs, the one in the input named first is
/// written. Different versions of an element are all kept.
///
/// It is not a check, nor a way to clean up a single file. An input that holds
/// a copy twice itself can keep both, and versions of one element that are out
/// of order in an input can stay so. [`sort`](crate::transform::sort) with
/// [`distrust_blob_indexes`](crate::transform::SortOptions::distrust_blob_indexes)
/// puts them in order.
///
/// # Input
///
/// Every input must declare that it is sorted.
///
/// A blob with indexdata whose range of IDs overlaps no other is copied without
/// looking into it: the merge trusts the indexdata, and the declaration. Where
/// either is wrong, the output can be out of order or keep copies without an
/// error. A blob without indexdata is searched for what it holds, and gets some
/// if it can be copied. It cannot if its elements are out of order, or if
/// [indexdata cannot describe it](crate::transform#indexdata); an empty one is
/// left out.
///
/// The inputs are read more than once, and pinned for the run: see
/// [`InputSource::pin`](crate::InputSource::pin). That takes a
/// file descriptor for each entry of `inputs`, also if they name the same file,
/// and some more. The run asks
/// [`Host::process`](crate::host::Host::process) for them before it reads
/// anything, and never raises the limit of the process itself.
///
/// # Output
///
/// The output has a header of its own, which declares it sorted. It has history
/// if any input does. The bounding box takes in those of all inputs, and is left
/// out if one has none. The source and the replication state are kept where all
/// inputs agree on them. If all inputs declare `LocationsOnWays`, so does the
/// output, and its ways keep their locations. [`header`](MergeOptions::header)
/// comes last.
///
/// Elements of blobs that are not copied are encoded anew, which rounds
/// coordinates to 10^-7 degree and times to the second, and drops fields that
/// pbfhogg does not know. Blobs that hold something other than a header or
/// elements are not written.
///
/// Where two large inputs overlap a lot, the merge can write temporary files of
/// up to 4 GiB for each stretch that overlaps, to the directory of the
/// unfinished output. If they would be larger or there is no room for them, it
/// goes on without, more slowly.
///
/// # Errors
///
/// Besides the [errors every operation shares](crate::transform#errors), by
/// [`ErrorKind`](crate::ErrorKind):
///
/// - [`InvalidArgument`](crate::ErrorKind::InvalidArgument): `inputs` is empty,
///   an input is not a regular file, the host allows too few file
///   descriptors, or this build lacks the feature that the output backend
///   needs.
/// - [`Unsorted`](crate::ErrorKind::Unsorted): an input does not declare that
///   it is sorted, or was seen not to be. Not every such input is noticed.
/// - [`MissingIndexdata`](crate::ErrorKind::MissingIndexdata): an input has no
///   indexdata and [`allow_unindexed`](MergeOptions::allow_unindexed) is off.
/// - [`IndexdataMismatch`](crate::ErrorKind::IndexdataMismatch): a decoded blob
///   was seen not to be what its indexdata claims. Not every such blob is
///   noticed.
/// - [`UnlocatedWay`](crate::ErrorKind::UnlocatedWay): all inputs declare
///   `LocationsOnWays`, but a way that a merged blob holds lacks locations for its
///   nodes.
/// - [`InvalidData`](crate::ErrorKind::InvalidData), besides for a PBF that
///   cannot be decoded: the copied blobs claim more elements than fit a `u64`.
///
/// # Example
///
/// Put two neighbouring extracts together.
/// [`Host`](crate::host::Host#example) shows how to build `host`.
///
/// ```rust,no_run
/// use std::path::Path;
///
/// use pbfhogg::transform::{MergeOptions, merge};
/// use pbfhogg::{Output, Overwrite};
///
/// # fn run(host: &pbfhogg::host::Host) -> pbfhogg::Result<()> {
/// let stats = merge(
///     &[Path::new("denmark.osm.pbf"), Path::new("sweden.osm.pbf")],
///     Output::new(Path::new("both.osm.pbf"), Overwrite::Refuse, &host.diagnostics)?,
///     &MergeOptions::default(),
///     host,
/// )?;
/// println!("left out {} copies", stats.duplicates_removed);
/// # Ok(())
/// # }
/// ```
pub fn merge<'a, S: Into<InputSource<'a>> + Copy>(
    inputs: &[S],
    output: impl crate::output::BindOutput,
    options: &MergeOptions,
    host: &crate::host::Host,
) -> Result<MergeStats> {
    let host = &host.enter()?;
    let output = crate::output::bind_unissued(output, &host.invocation)?;
    host.invocation.check()?;
    let result = merge_pbf_to(inputs, &output, options, host)?;
    output.publish_with(result)
}

/// [`merge`] writing to a borrowed output it does not publish.
#[cfg_attr(feature = "hotpath", hotpath::measure)]
fn merge_pbf_to<'a, S: Into<InputSource<'a>> + Copy>(
    inputs: &[S],
    output: &crate::output::BoundOutput,
    opts: &MergeOptions,
    host: &crate::host::Entered<'_>,
) -> Result<MergeStats> {
    let sources: Vec<InputSource<'a>> = inputs.iter().map(|&input| input.into()).collect();
    if sources.is_empty() {
        return Err(Error::invalid_argument("no input files specified"));
    }
    // Every input is opened three times (the indexdata probe, pass 1's
    // index walk, pass 2's source), so every input is pinned up front. The
    // pins are held until pass 2 has opened its sources, one per argument
    // and held for the whole of pass 2, so the run asks for one descriptor
    // per argument, and holds the reservation here, across both passes. A
    // caller's pin counts too: pass 2 opens a new description of it.
    let _reservation = super::admit_descriptors(
        sources.len(),
        &format!(
            "a deduplicating cat holds a file descriptor per input argument through its second pass: {} \
             input files",
            sources.len()
        ),
        host,
    )?;
    let plan = plan_merge(&sources, opts, host)?;
    write_merge(plan, output, opts, host)
}

/// What pass 1 learned, and everything pass 2 needs from it. The inputs
/// travel with the plan, so an entry's `source` can only ever be resolved
/// against the list it was indexed from.
struct MergePlan {
    /// One pin per argument, in argument order (a repeated argument shares
    /// its pin), consumed by pass 2's [`blob_merge::open_sources`].
    inputs: Vec<PinnedInput>,
    headers: Vec<crate::HeaderBlock>,
    plan: Plan,
}

/// Pass 1: check the inputs, index every blob, order the index and find the
/// overlap runs. The caller has admitted the descriptors.
fn plan_merge(
    inputs: &[InputSource<'_>],
    opts: &MergeOptions,
    host: &crate::host::Entered<'_>,
) -> Result<MergePlan> {
    let pins = crate::read::input::pin_sources(inputs, host)?;

    // Validate inputs have indexdata
    for input in &pins {
        crate::read::probe::require_indexdata(
            input,
            opts.direct_reads,
            opts.allow_unindexed,
            "input PBF has no blob-level indexdata. Without indexdata, every blob must be \
             decompressed to scan element IDs (significantly slower).",
            host,
        )?;
    }

    // MERGEPBF_START/END span both passes, from here (after the descriptor
    // admission, the pins and the indexdata probes) to the writer's flush
    // (before publication). Inside it MERGEPBF_PASS1 spans the index walk
    // and the plan, MERGEPBF_PASS2 the rest, with MERGEPBF_WRITE_LOOP (the
    // ordered write and the overlap sweeps beside it, the pool's join
    // included) and MERGEPBF_FLUSH (the writer draining) nested in it, as
    // sort's SORT_* phases are.
    host.invocation.marker("MERGEPBF_START");
    host.invocation.marker("MERGEPBF_PASS1_START");
    crate::host::diag!(
        host.diagnostics,
        Progress,
        "cat.dedupe.pass1",
        "Pass 1: indexing blobs..."
    );
    // A partially indexed input is accepted, because cat is the remedy for
    // one: each blob without indexdata is scanned, so the plan rests on
    // observed ranges for it (reference/indexdata-trust.md, "Missing and
    // partial indexdata").
    let (headers, indexed) = blob_merge::index_merge_inputs(
        &pins,
        &IndexPolicy {
            require_sorted: Some(
                "Cat dedupe requires sorted inputs so it can merge them in type-then-ID order.",
            ),
            accept_partial_index: true,
            distrust_metadata: false,
            order_versions: false,
        },
        opts.direct_reads,
        host,
    )?;
    crate::host::diag!(
        host.diagnostics,
        Progress,
        "cat.dedupe.indexed",
        "  {} OSMData blobs indexed from {} files",
        indexed.frames.len() as u64 + indexed.omitted,
        inputs.len()
    );

    let plan = blob_merge::plan(indexed, &headers);
    if plan.blobs_rewritten > 0 {
        crate::host::diag!(
            host.diagnostics,
            Progress,
            "cat.dedupe.overlap_runs",
            "  {} blobs in overlap runs (decode + merge + dedup)",
            plan.blobs_rewritten
        );
    }
    if plan.restructured > 0 {
        crate::host::diag!(
            host.diagnostics,
            Note,
            "cat.dedupe.restructured",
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
            "cat.dedupe.omitted",
            "{} blobs held no elements and were omitted, with any unknown fields they \
             carried",
            plan.omitted
        );
    }
    host.invocation
        .counter("cat_dedupe_blobs_total", plan.blobs_total());
    host.invocation
        .counter("cat_dedupe_blobs_omitted", plan.omitted);
    host.invocation
        .counter("cat_dedupe_overlap_runs", plan.runs.len());
    host.invocation.marker("MERGEPBF_PASS1_END");

    Ok(MergePlan {
        inputs: pins,
        headers,
        plan,
    })
}

/// Pass 2: write the planned blobs in order, re-reading each frame from the
/// input pass 1 found it in. A frame that no longer reads or decodes (the
/// file changed between passes) fails located at that input and the frame's
/// offset.
fn write_merge(
    merge: MergePlan,
    output: &crate::output::BoundOutput,
    opts: &MergeOptions,
    host: &crate::host::Entered<'_>,
) -> Result<MergeStats> {
    let ranges = blob_merge::RangeConfig {
        parent: output
            .path()
            .parent()
            .unwrap_or_else(|| std::path::Path::new(".")),
        min_records: crate::tunables::SORT_RANGE_MIN_RECORDS,
        target_records: crate::tunables::SORT_RANGE_TARGET_RECORDS,
        mode: blob_merge::RangeMode::Dedupe {
            max_spill_bytes: crate::tunables::DEDUPE_RANGE_MAX_SPILL_BYTES,
        },
    };
    write_merge_with_ranges(merge, output, opts, ranges, host)
}

fn write_merge_with_ranges(
    merge: MergePlan,
    output: &crate::output::BoundOutput,
    opts: &MergeOptions,
    ranges: blob_merge::RangeConfig<'_>,
    host: &crate::host::Entered<'_>,
) -> Result<MergeStats> {
    let MergePlan {
        inputs,
        headers,
        plan,
    } = merge;

    host.invocation.marker("MERGEPBF_PASS2_START");
    crate::host::diag!(
        host.diagnostics,
        Progress,
        "cat.dedupe.pass2",
        "Pass 2: writing merged output..."
    );
    // Reconciled across every input, not taken from the first: the merge's
    // header has to describe the merge. Always sorted - every input passed
    // the sortedness check and the sweep emits in type-then-ID order.
    let header = crate::commands::output_header::build(
        &headers,
        &crate::commands::output_header::OutputFacts::sorted(plan.ways()),
        &opts.header,
        host,
    )?;
    let backend = opts.backend.unwrap_or(OutputBackend::Buffered);
    let mut writer =
        writer_from_header_bytes(output, opts.compression, &header.bytes, backend, host)?;

    let sources = blob_merge::open_sources(
        inputs,
        opts.direct_reads,
        backend.supports_copy_range(),
        &host.invocation,
    )?;
    host.invocation.marker("MERGEPBF_WRITE_LOOP_START");
    let counts = blob_merge::write_dedupe_plan(
        &plan,
        &sources,
        &mut writer,
        opts.compression,
        ranges,
        host,
    )?;
    host.invocation.marker("MERGEPBF_WRITE_LOOP_END");
    // Input blobs, not output blocks: a rewritten blob is counted once
    // however many runs its kinds joined, and a run emits its own blocks.
    host.invocation
        .counter("cat_dedupe_blobs_passthrough", counts.blobs_passthrough);
    host.invocation
        .counter("cat_dedupe_blobs_rewritten", counts.blobs_rewritten);
    host.invocation
        .counter("cat_dedupe_copy_range_calls", counts.copy_range_calls);
    host.invocation.counter(
        "cat_dedupe_copy_range_coalesced",
        counts.copy_range_coalesced,
    );
    host.invocation
        .counter("cat_dedupe_duplicates_removed", counts.duplicates_removed);
    host.invocation.marker("MERGEPBF_FLUSH_START");
    writer.flush()?;
    host.invocation.marker("MERGEPBF_FLUSH_END");
    host.invocation.marker("MERGEPBF_PASS2_END");
    host.invocation.marker("MERGEPBF_END");
    Ok(MergeStats {
        nodes_written: counts.nodes,
        ways_written: counts.ways,
        relations_written: counts.relations,
        elements_copied_claimed: counts.passthrough_claimed,
        duplicates_removed: counts.duplicates_removed,
        blobs_copied: counts.blobs_passthrough,
        blobs_rewritten: counts.blobs_rewritten,
        blobs_omitted: plan.omitted,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ElementKind;
    use crate::block_builder::BlockBuilder;
    use crate::commands::blob_merge::Frame;
    use crate::writer::PbfWriter;
    use std::path::Path;

    /// Kind of the one data blob a fixture writes into its own block.
    enum Blob<'a> {
        Nodes(&'a [i64]),
        Way(i64),
        Relation(i64),
    }

    /// A sorted, indexed PBF holding `blobs`, one block each, in order.
    fn write_fixture(path: &Path, blobs: &[Blob<'_>]) {
        write_fixture_indexed(path, blobs, true);
    }

    /// [`write_fixture`], the blobs carrying indexdata only when `indexed`.
    fn write_fixture_indexed(path: &Path, blobs: &[Blob<'_>], indexed: bool) {
        use crate::write::HeaderBuilder;
        let file = std::fs::File::create(path).expect("create fixture");
        let mut writer = PbfWriter::new(
            std::io::BufWriter::with_capacity(crate::write::IO_BUF_BYTES, file),
            Compression::default(),
        );
        writer
            .write_header(&HeaderBuilder::new().sorted().build().expect("header"))
            .expect("write header");
        let none = std::iter::empty::<(&str, &str)>;
        let mut bb = BlockBuilder::new();
        for blob in blobs {
            match blob {
                Blob::Nodes(ids) => {
                    for &id in *ids {
                        bb.add_node(id, 0, 0, none(), None);
                    }
                }
                Blob::Way(id) => bb.add_way(*id, none(), &[1, 2], None),
                Blob::Relation(id) => bb.add_relation(*id, none(), &[], None),
            }
            let bytes = bb.take().expect("encode").expect("non-empty block");
            if indexed {
                writer.write_primitive_block(bytes).expect("write block");
            } else {
                writer
                    .write_primitive_block_no_indexdata(bytes)
                    .expect("write block");
            }
        }
        writer.flush().expect("flush fixture");
    }

    /// Input A: nodes 1..=3 and a way, input B: nodes 2..=4 (overlapping
    /// A's node blob) and a relation that overlaps nothing.
    fn fixtures(dir: &Path) -> (std::path::PathBuf, std::path::PathBuf) {
        let a = dir.join("a.osm.pbf");
        let b = dir.join("b.osm.pbf");
        write_fixture(&a, &[Blob::Nodes(&[1, 2, 3]), Blob::Way(10)]);
        write_fixture(&b, &[Blob::Nodes(&[2, 3, 4]), Blob::Relation(100)]);
        (a, b)
    }

    fn plan(a: &Path, b: &Path) -> MergePlan {
        plan_merge(
            &[a.into(), b.into()],
            &MergeOptions::default(),
            &crate::host::Host::for_tests().entered(),
        )
        .expect("pass 1")
    }

    /// Pass 1 runs each input's header helpers from that input's walk, and
    /// joins them, not only stops them, before the next input opens: the
    /// helper scope holds no unjoined thread when either input opens.
    #[cfg(pbfhogg_test_hooks)]
    #[test]
    fn pass_1_joins_each_inputs_helpers_before_the_next_opens() {
        use std::sync::atomic::Ordering::SeqCst;
        let dir = crate::path_guard::tests::scratch();
        let (a, b) = fixtures(dir.path());
        let host_owner = crate::host::Host::for_tests();
        let host = host_owner.entered();
        plan_merge(&[(&a).into(), (&b).into()], &MergeOptions::default(), &host).expect("pass 1");
        let faults = host.invocation.faults();
        assert!(
            faults.optional_spawns.load(SeqCst) > 0,
            "no input had helpers"
        );
        assert_eq!(
            *faults
                .blob_merge_unjoined_at_input
                .lock()
                .expect("unjoined counts"),
            [0, 0],
            "an input opened beside the helpers of the one before"
        );
    }

    /// A worker refused before pass 1's pool starts: the walk still runs to
    /// its end, helped only after every required spawn was made, and its own
    /// refusal outranks the spawn refusal; on inputs that walk cleanly the
    /// spawn refusal is the run's.
    #[cfg(pbfhogg_test_hooks)]
    #[test]
    fn a_refused_pass_1_worker_yields_to_a_refusal_the_walk_meets() {
        use std::sync::atomic::Ordering::SeqCst;
        let dir = crate::path_guard::tests::scratch();
        let (a, b) = fixtures(dir.path());
        let refused_run = |a: &Path, b: &Path| {
            let host_owner = crate::host::Host::for_tests();
            let host = host_owner.entered();
            let faults = host.invocation.faults();
            faults.scoped_spawn_refuse_at.store(0, SeqCst);
            let err = match plan_merge(&[a.into(), b.into()], &MergeOptions::default(), &host) {
                Ok(_) => panic!("pass 1 ran with its first worker refused"),
                Err(e) => e,
            };
            assert!(
                faults.scoped_spawn_refused.load(SeqCst),
                "no spawn was refused"
            );
            let at_first = faults.scoped_spawns_at_first_optional.load(SeqCst);
            assert!(
                at_first == usize::MAX || at_first == faults.scoped_spawns.load(SeqCst),
                "a helper started before a required spawn"
            );
            err.to_string()
        };
        assert!(
            refused_run(&a, &b).contains(crate::test_hooks::INJECTED_SCOPED_SPAWN_REFUSAL),
            "a clean walk did not return the spawn refusal"
        );
        let mut bytes = std::fs::read(&b).expect("read b");
        bytes.truncate(bytes.len() - 10);
        std::fs::write(&b, &bytes).expect("truncate b");
        let walk_refusal = {
            let host_owner = crate::host::Host::for_tests();
            let host = host_owner.entered();
            let mut walker =
                crate::read::header_walker::HeaderWalker::open(&b, &host).expect("open b");
            // loop-ends: the truncated input fails the walk at its last frame
            loop {
                match walker.next_header() {
                    Ok(Some(_)) => {}
                    Ok(None) => panic!("the truncated input walked cleanly"),
                    Err(e) => break e.to_string(),
                }
            }
        };
        assert_eq!(refused_run(&a, &b), walk_refusal);
    }

    fn run_pass2(dir: &Path, plan: MergePlan) -> Result<MergeStats> {
        let output = crate::output::Output::new(
            dir.join("merged.osm.pbf"),
            crate::output::Overwrite::Refuse,
            &crate::host::Diagnostics::discard(),
        )?;
        let host_owner = crate::host::Host::for_tests();
        let host = host_owner.entered();
        let output = output.bind(&host.invocation)?;
        write_merge(plan, &output, &MergeOptions::default(), &host)
    }

    /// The frame of the entry of `kind` that pass 1 indexed from input
    /// `source`, and whether that entry is in an overlap run.
    fn entry_of(merge: &MergePlan, kind: ElementKind, source: usize) -> (&Frame, bool) {
        let frames = &merge.plan.frames;
        let (entry, &rewrite) = merge
            .plan
            .entries
            .iter()
            .zip(&merge.plan.rewrite)
            .find(|(e, _)| e.index.kind == kind && frames[e.frame].source == source)
            .expect("planned entry");
        (&frames[entry.frame], rewrite)
    }

    /// `--direct-io` reaches both passes: every input is walked `O_DIRECT`
    /// (the count is of direct walks, which the indexdata probe never
    /// opens), an unindexed input's payloads read through it, pass 2 reads
    /// its frames direct on an output that cannot splice, and the plan and
    /// the merge are the buffered run's.
    #[cfg(feature = "linux-direct-io")]
    #[test]
    fn direct_reads_walk_every_input_direct_in_pass_1() {
        use crate::read::header_walker::tests::direct_opens;
        let dir = crate::path_guard::tests::scratch();
        if !crate::test_support::direct_reads_supported(dir.path(), "the whole test") {
            return;
        }
        let (a, b) = fixtures(dir.path());
        let c = dir.path().join("c.osm.pbf");
        write_fixture_indexed(&c, &[Blob::Nodes(&[3, 4, 5]), Blob::Way(11)], false);
        let host_owner = crate::host::Host::for_tests();
        let host = host_owner.entered();
        let opts = |direct_reads| MergeOptions {
            direct_reads,
            allow_unindexed: true,
            ..MergeOptions::default()
        };
        let summary = |merge: &MergePlan| {
            let frames = &merge.plan.frames;
            merge
                .plan
                .entries
                .iter()
                .zip(&merge.plan.rewrite)
                .map(|(e, &rewrite)| {
                    let f = &frames[e.frame];
                    (
                        (f.source, f.file_offset, f.frame_len, f.reindex.is_some()),
                        (e.index.kind, e.index.min_id, e.index.max_id, e.index.count),
                        (e.index_scanned, e.intra_unsorted, e.restructured, rewrite),
                    )
                })
                .collect::<Vec<_>>()
        };
        let before = direct_opens();
        let sources: [InputSource<'_>; 3] = [(&a).into(), (&b).into(), (&c).into()];
        let buffered = plan_merge(&sources, &opts(false), &host).expect("buffered pass 1");
        assert_eq!(direct_opens(), before, "a buffered run walked direct");
        let direct = plan_merge(&sources, &opts(true), &host).expect("direct pass 1");
        assert_eq!(
            direct_opens(),
            before + 3,
            "pass 1 did not walk every input direct"
        );
        assert_eq!(summary(&direct), summary(&buffered));
        assert!(
            summary(&direct)
                .iter()
                .any(|(_, _, (scanned, ..))| *scanned),
            "the unindexed input's payloads were scanned"
        );

        let merged = |merge, opts: &MergeOptions, name: &str| {
            merged_output(dir.path(), &host, merge, opts, name).expect("pass 2")
        };
        let direct_pass2 = MergeOptions {
            backend: Some(crate::write::OutputBackend::Direct),
            ..opts(true)
        };
        assert_eq!(
            merged(direct, &direct_pass2, "direct.osm.pbf"),
            merged(buffered, &MergeOptions::default(), "buffered.osm.pbf")
        );
    }

    /// What a merge wrote: its counts and the output's bytes.
    #[cfg(feature = "linux-direct-io")]
    type Merged = ((u64, u64, u64), (u64, u64), Vec<u8>);

    /// Run pass 2 of `merge` into `dir/name` under `opts`.
    #[cfg(feature = "linux-direct-io")]
    fn merged_output(
        dir: &std::path::Path,
        host: &crate::host::Entered<'_>,
        merge: MergePlan,
        opts: &MergeOptions,
        name: &str,
    ) -> crate::Result<Merged> {
        let path = dir.join(name);
        let output = crate::output::Output::new(
            path.clone(),
            crate::output::Overwrite::Refuse,
            &crate::host::Diagnostics::discard(),
        )?;
        let output = output.bind(&host.invocation)?;
        let stats = write_merge(merge, &output, opts, host)?;
        output.publish()?;
        Ok((
            (
                stats.nodes_written,
                stats.ways_written,
                stats.relations_written,
            ),
            (stats.blobs_rewritten, stats.duplicates_removed),
            std::fs::read(&path)?,
        ))
    }

    /// `--direct-io` beside an output that splices: pass 2's sources open
    /// direct and the passthrough frames the plan copies are read through
    /// aligned spans (the buffered and parallel sinks' userspace copy,
    /// io_uring's read into its buffers), writing what the buffered run
    /// writes.
    #[cfg(feature = "linux-direct-io")]
    #[test]
    fn direct_sources_copy_through_a_splicing_output() {
        let dir = crate::path_guard::tests::scratch();
        if !crate::test_support::direct_reads_supported(dir.path(), "the whole test") {
            return;
        }
        let (a, b) = fixtures(dir.path());
        let host_owner = crate::host::Host::for_tests();
        let host = host_owner.entered();
        let sources: [InputSource<'_>; 2] = [(&a).into(), (&b).into()];
        let buffered = plan_merge(&sources, &MergeOptions::default(), &host).expect("pass 1");
        assert!(
            buffered
                .plan
                .entries
                .iter()
                .zip(&buffered.plan.rewrite)
                .any(|(e, &rewrite)| !rewrite && buffered.plan.frames[e.frame].reindex.is_none()),
            "the plan copies a frame through"
        );
        let expected = merged_output(
            dir.path(),
            &host,
            buffered,
            &MergeOptions::default(),
            "buffered.osm.pbf",
        )
        .expect("buffered pass 2");
        #[cfg_attr(not(feature = "linux-io-uring"), allow(unused_mut))]
        let mut splicing = vec![
            crate::write::OutputBackend::Buffered,
            crate::write::OutputBackend::Parallel,
        ];
        #[cfg(feature = "linux-io-uring")]
        splicing.push(crate::write::OutputBackend::Uring);
        // Held across every pass: the io_uring one registers locked memory.
        let _bound = pbfhogg_test_scratch::HangBound::arm(
            crate::tunables::TEST_HANG_BOUND,
            crate::tunables::TEST_HANG_REPORT_GRACE,
            "splicing outputs over direct sources",
        );
        let _lease = pbfhogg_test_scratch::locked_memory_lease();
        let registered = || {
            host.invocation
                .metrics()
                .writer
                .uring_registered_buffers
                .load(std::sync::atomic::Ordering::Relaxed)
        };
        for backend in splicing {
            assert!(backend.supports_copy_range());
            let registered_before = registered();
            let spliced = MergeOptions {
                backend: Some(backend),
                direct_reads: true,
                ..MergeOptions::default()
            };
            let merge = plan_merge(&sources, &spliced, &host).expect("direct pass 1");
            let name = format!("{backend:?}.osm.pbf");
            // Read after pass 1, so its walk cannot stand in for pass 2's
            // sources.
            let direct_reads = || {
                host.invocation
                    .metrics()
                    .direct_io
                    .read_opens
                    .load(std::sync::atomic::Ordering::Relaxed)
            };
            let reads_before = direct_reads();
            match merged_output(dir.path(), &host, merge, &spliced, &name) {
                Ok(copied) => {
                    assert_eq!(copied, expected, "{backend:?}");
                    assert!(
                        direct_reads() > reads_before,
                        "{backend:?}: pass 2 opened no source O_DIRECT"
                    );
                    // Only the io_uring pass registers a pool, and it must:
                    // the witness that the cell ran that backend.
                    let uring = matches!(backend, crate::write::OutputBackend::Uring);
                    assert_eq!(
                        registered() > registered_before,
                        uring,
                        "{backend:?}: registered pool"
                    );
                }
                // Only a typed io_uring setup refusal of the io_uring pass
                // skips.
                Err(e)
                    if matches!(backend, crate::write::OutputBackend::Uring)
                        && crate::test_support::refused(
                            crate::test_support::Backend::IoUring,
                            &e,
                            &["io-uring"],
                        ) =>
                {
                    crate::test_support::skip(format!("the io_uring pass 2: {e}"));
                }
                Err(e) => panic!("{backend:?} pass 2: {e:?}"),
            }
        }
    }

    /// The untouched plan merges: the two shared nodes are deduped.
    #[test]
    fn pass2_merges_an_unchanged_plan() {
        let dir = crate::path_guard::tests::scratch();
        let (a, b) = fixtures(dir.path());
        let stats = run_pass2(dir.path(), plan(&a, &b)).expect("pass 2");
        assert_eq!(stats.nodes_written, 4);
        assert_eq!(stats.duplicates_removed, 2);
        assert_eq!(stats.blobs_rewritten, 2);
        assert_eq!(stats.blobs_copied, 2);
    }

    #[cfg(unix)]
    mod aliases {
        use super::*;
        use crate::block_builder::Metadata;
        use crate::write::HeaderBuilder;
        use std::sync::Arc;
        use std::sync::atomic::{AtomicI64, Ordering};

        #[derive(Default)]
        struct Counters {
            saved: AtomicI64,
            copied: AtomicI64,
            ranges: AtomicI64,
            range_fallbacks: AtomicI64,
        }

        impl crate::debug::InstrumentSink for Counters {
            fn marker(&self, _name: &str) {}

            fn counter(&self, name: &str, value: i64) {
                match name {
                    "overlap_run_aliased_decodes_saved" => {
                        self.saved.store(value, Ordering::Relaxed);
                    }
                    "overlap_run_frames_copied" => {
                        self.copied.store(value, Ordering::Relaxed);
                    }
                    "dedupe_ranges" | "dedupe_way_ranges" => {
                        self.ranges.store(value, Ordering::Relaxed);
                    }
                    "dedupe_range_legacy_fallback" | "dedupe_way_range_legacy_fallback" => {
                        self.range_fallbacks.store(value, Ordering::Relaxed);
                    }
                    _ => {}
                }
            }
        }

        type NodeBlob<'a> = (&'a [(i64, Option<i32>)], bool);

        fn write_nodes(path: &Path, blobs: &[NodeBlob<'_>], compression: Compression) {
            let file = std::fs::File::create(path).expect("create fixture");
            let mut writer = PbfWriter::new(std::io::BufWriter::new(file), compression);
            writer
                .write_header(&HeaderBuilder::new().sorted().build().expect("header"))
                .expect("write header");
            let mut builder = BlockBuilder::new();
            let mut lat = 0;
            for &(nodes, indexed) in blobs {
                for &(id, version) in nodes {
                    lat += 1; // Also distinguishes conflicting copies of the same ID/version.
                    let meta = version.map(|version| Metadata {
                        version,
                        timestamp: 1_000,
                        changeset: 1,
                        uid: 1,
                        user: "mapper",
                        visible: true,
                    });
                    builder.add_node(id, lat, -lat, [], meta.as_ref());
                }
                // Match the sweep's framing. The scanning writer emits an
                // empty tag index for these untagged blocks, which the sweep
                // omits and therefore cannot copy byte-for-byte.
                let block = builder.take_owned().expect("encode").expect("block");
                if indexed {
                    writer
                        .write_primitive_block_owned(block)
                        .expect("write block");
                } else {
                    writer
                        .write_primitive_block_owned_no_indexdata(block)
                        .expect("write bare block");
                }
            }
            writer.flush().expect("flush fixture");
        }

        fn run(
            inputs: &[&Path],
            output: &Path,
            compression: Compression,
        ) -> (MergeStats, Vec<u8>, i64, i64) {
            let counters = Arc::new(Counters::default());
            let mut host = crate::host::Host::for_tests();
            host.invocation = crate::host::Invocation::with_sink(
                Arc::clone(&counters) as Arc<dyn crate::debug::InstrumentSink>
            );
            let bound = crate::output::Output::new(
                output,
                crate::output::Overwrite::Refuse,
                &crate::host::Diagnostics::discard(),
            )
            .expect("output");
            let stats = merge(
                inputs,
                bound,
                &MergeOptions {
                    compression,
                    ..MergeOptions::default()
                },
                &host,
            )
            .expect("merge");
            (
                stats,
                std::fs::read(output).expect("read merged output"),
                counters.saved.load(Ordering::Relaxed),
                counters.copied.load(Ordering::Relaxed),
            )
        }

        fn canonical_nodes(path: &Path) -> Vec<u8> {
            let mut records = Vec::new();
            let file = std::fs::File::open(path).expect("open output");
            crate::ElementReader::for_tests(std::io::BufReader::new(file))
                .expect("read header")
                .for_each(|element| {
                    let id = match &element {
                        crate::Element::Node(node) => node.id(),
                        crate::Element::DenseNode(node) => node.id(),
                        _ => panic!("non-node in output"),
                    };
                    crate::content::write_full_record(
                        &element,
                        id,
                        crate::content::Prepass::default(),
                        None,
                        &mut records,
                    )
                    .expect("canonical record");
                })
                .expect("read output nodes");
            records
        }

        fn merge_ranges(
            plan: MergePlan,
            destination: &Path,
            ranges: blob_merge::RangeConfig<'_>,
        ) -> Result<(MergeStats, i64, i64)> {
            let counters = Arc::new(Counters::default());
            let mut owner = crate::host::Host::for_tests();
            owner.invocation = crate::host::Invocation::with_sink(
                Arc::clone(&counters) as Arc<dyn crate::debug::InstrumentSink>
            );
            let output = crate::output::Output::new(
                destination,
                crate::output::Overwrite::Refuse,
                &owner.diagnostics,
            )?
            .bind(&owner.invocation)?;
            let stats = write_merge_with_ranges(
                plan,
                &output,
                &MergeOptions {
                    compression: Compression::None,
                    ..MergeOptions::default()
                },
                ranges,
                &owner.entered(),
            )?;
            output.publish()?;
            for entry in std::fs::read_dir(ranges.parent)? {
                assert!(
                    !entry?
                        .file_name()
                        .to_string_lossy()
                        .starts_with(".pbfhogg-run-")
                );
            }
            Ok((
                stats,
                counters.ranges.load(Ordering::Relaxed),
                counters.range_fallbacks.load(Ordering::Relaxed),
            ))
        }

        #[test]
        fn node_ranges_keep_versions_and_input_precedence_with_a_bounded_spill() {
            let dir = crate::path_guard::tests::scratch();
            let path = |name| dir.path().join(name);
            let a = path("a.osm.pbf");
            let b = path("b.osm.pbf");
            let compression = Compression::None;
            write_nodes(
                &a,
                &[
                    (
                        &[(1, Some(2)), (1, Some(1)), (1, Some(1)), (3, Some(1))],
                        true,
                    ),
                    (&[(4, Some(1)), (6, Some(3))], true),
                ],
                compression,
            );
            write_nodes(
                &b,
                &[
                    (&[(2, Some(1)), (4, Some(1)), (4, Some(2))], true),
                    (&[(5, Some(1)), (6, Some(3))], true),
                ],
                compression,
            );

            let merge = |name, min_records, max_spill_bytes| {
                let destination = path(name);
                let ranges = blob_merge::RangeConfig {
                    parent: dir.path(),
                    min_records,
                    target_records: 2,
                    mode: blob_merge::RangeMode::Dedupe { max_spill_bytes },
                };
                let (stats, ranges, fallbacks) =
                    merge_ranges(plan(&a, &b), &destination, ranges).expect("merge");
                assert_eq!((stats.nodes_written, stats.duplicates_removed), (8, 3));
                assert_eq!((stats.blobs_rewritten, stats.blobs_copied), (4, 0));
                (canonical_nodes(&destination), ranges, fallbacks)
            };
            let (serial, _, _) = merge("serial.pbf", u64::MAX, u64::MAX);
            let (parallel, ranges, fallbacks) = merge("parallel.pbf", 1, u64::MAX);
            assert!(ranges > 1, "expected multiple ranges");
            assert_eq!(fallbacks, 0);
            assert_eq!(parallel, serial);
            // This fits the key index for 11 inputs, so the preparation
            // starts, but runs out of budget once it adds the bodies.
            let (limited, ranges, fallbacks) = merge("limited.pbf", 1, 176);
            assert_eq!((ranges, fallbacks), (0, 1));
            assert_eq!(limited, serial);
        }

        fn write_way_history(path: &Path, second: bool, declare: bool, bad_loser: bool) {
            use crate::read::wire_fixtures::{Group, block, field_bytes, field_varint};

            let file = std::fs::File::create(path).expect("create fixture");
            let mut writer = PbfWriter::new(std::io::BufWriter::new(file), Compression::None);
            let mut header = HeaderBuilder::new().sorted();
            if declare {
                header = header.optional_feature(crate::HeaderBlock::LOCATIONS_ON_WAYS);
            }
            writer
                .write_header(&header.build().expect("header"))
                .expect("write header");
            let cap = crate::tunables::DEFAULT_ELEMENT_CAP.get() as u64;
            let step = cap - if second { 11 } else { 3 };
            let end = 2 * cap + 6;
            let mut start = 1;
            while start < end {
                let mut ways = Vec::new();
                for id in start..end.min(start + step) {
                    let versions: &[u8] = match (id == cap, second) {
                        (false, _) => &[1],
                        (true, false) => &[2, 1, 1],
                        (true, true) => &[1, 3],
                    };
                    for (occurrence, &version) in versions.iter().enumerate() {
                        let mut way = Vec::new();
                        field_varint(&mut way, 1, id);
                        field_bytes(&mut way, 2, &[1]);
                        field_bytes(
                            &mut way,
                            3,
                            &[if second || occurrence == 2 { 3 } else { 2 }],
                        );
                        field_bytes(&mut way, 4, &[8, version]);
                        let refs: &[u8] = if id == 1 { &[0x82, 0, 0] } else { &[2, 0] };
                        field_bytes(&mut way, 8, refs);
                        if !(bad_loser && id == 10) {
                            field_bytes(&mut way, 9, &[2 + 2 * u8::from(second), 0]);
                            field_bytes(&mut way, 10, &[0, 0]);
                        }
                        ways.push(way);
                    }
                }
                let group = Group {
                    ways,
                    ..Group::default()
                };
                writer
                    .write_primitive_block(&block(
                        &["", "highway", "primary", "secondary"],
                        &[group],
                    ))
                    .expect("write indexed way block");
                start += step;
            }
            writer.flush().expect("flush fixture");
        }

        #[test]
        fn way_ranges_match_sweep_bytes_and_validate_losing_locations() {
            let dir = crate::path_guard::tests::scratch();
            let a = dir.path().join("a.pbf");
            let b = dir.path().join("b.pbf");
            write_way_history(&a, false, true, false);
            let config = |min_records| blob_merge::RangeConfig {
                parent: dir.path(),
                min_records,
                target_records: 2,
                mode: blob_merge::RangeMode::Dedupe {
                    max_spill_bytes: u64::MAX,
                },
            };
            let merge = |name, min_records| {
                let destination = dir.path().join(name);
                let result = merge_ranges(plan(&a, &b), &destination, config(min_records));
                result.map(|(stats, ranges, fallbacks)| {
                    assert_eq!(
                        stats.ways_written,
                        2 * crate::tunables::DEFAULT_ELEMENT_CAP.get() as u64 + 7
                    );
                    (
                        std::fs::read(destination).expect("output bytes"),
                        ranges,
                        fallbacks,
                    )
                })
            };
            for (index, declare) in [false, true].into_iter().enumerate() {
                write_way_history(&b, true, declare, false);
                let (serial, _, _) = merge(format!("serial-{index}.pbf"), u64::MAX).expect("sweep");
                let (parallel, ranges, fallbacks) =
                    merge(format!("ranged-{index}.pbf"), 1).expect("ranges");
                // The first block boundary falls inside ID 8000's versions.
                assert_eq!((ranges, fallbacks), (2, 0));
                assert!(
                    parallel == serial,
                    "output bytes changed with keep_locations={declare}"
                );
            }
            write_way_history(&b, true, true, true);
            let refusal = |name, min| {
                let MergePlan { inputs, plan, .. } = plan(&a, &b);
                let owner = crate::host::Host::for_tests();
                let host = owner.entered();
                let sources = blob_merge::open_sources(inputs, false, false, &host.invocation)
                    .expect("open merge inputs");
                let compression = Compression::None;
                let output = crate::output::Output::new(
                    dir.path().join(name),
                    crate::output::Overwrite::Refuse,
                    &owner.diagnostics,
                )
                .expect("scratch output")
                .bind(&owner.invocation)
                .expect("bind output");
                let header = HeaderBuilder::new()
                    .sorted()
                    .optional_feature(crate::HeaderBlock::LOCATIONS_ON_WAYS)
                    .build()
                    .expect("header");
                let mut writer = writer_from_header_bytes(
                    &output,
                    compression,
                    &header,
                    crate::write::OutputBackend::Buffered,
                    &host,
                )
                .expect("open scratch writer");
                let result = blob_merge::write_dedupe_plan(
                    &plan,
                    &sources,
                    &mut writer,
                    compression,
                    config(min),
                    &host,
                );
                // Keep the writer here so unit tests can settle it even on
                // the expected failure path.
                writer.flush().expect("settle scratch writer");
                match result {
                    Err(error) => error.to_string(),
                    Ok(_) => panic!("accepted losing way without declared locations"),
                }
            };
            let expected = refusal("bad-sweep.pbf", u64::MAX);
            assert!(expected.contains("way 10"));
            assert_eq!(refusal("bad-range.pbf", 1), expected);
        }

        #[test]
        fn canonical_raw_self_merge_copies_frames_but_other_compression_rewrites() {
            let dir = crate::path_guard::tests::scratch();
            let path = |name| dir.path().join(name);
            let a = path("a.osm.pbf");
            let b = path("b.osm.pbf");
            write_nodes(
                &a,
                &[
                    (&[(0, None), (-1, None), (-4, None), (2, None)], true),
                    (&[(3, None), (8, None)], true),
                ],
                Compression::None,
            );
            std::fs::copy(&a, &b).expect("copy to distinct inode for the oracle");
            for (compression, expected_copies) in
                [(Compression::None, 2), (Compression::default(), 0)]
            {
                let (stats, bytes, saved, copied) =
                    run(&[&a, &a], &path("aliased.osm.pbf"), compression);
                let (old, expected, _, _) = run(&[&a, &b], &path("oracle.osm.pbf"), compression);
                assert!(
                    bytes == expected,
                    "output bytes changed with {compression:?}"
                );
                assert_eq!(
                    (
                        stats.nodes_written,
                        stats.duplicates_removed,
                        stats.total_blobs()
                    ),
                    (6, 6, 4)
                );
                assert_eq!(stats.blobs_rewritten, old.blobs_rewritten);
                assert_eq!(
                    (saved, copied),
                    (2, expected_copies),
                    "(aliased decodes saved, frames copied) with {compression:?}"
                );
                std::fs::remove_file(path("aliased.osm.pbf")).expect("remove iteration output");
                std::fs::remove_file(path("oracle.osm.pbf")).expect("remove oracle output");
            }
        }

        #[test]
        fn self_merge_keeps_the_sweep_at_repeated_ids_and_blob_boundaries() {
            let dir = crate::path_guard::tests::scratch();
            let path = |name| dir.path().join(name);
            let a = path("a.osm.pbf");
            let b = path("b.osm.pbf");
            write_nodes(
                &a,
                &[
                    (&[(1, None), (1, None)], true),
                    (&[(2, Some(3)), (2, Some(1)), (3, Some(1))], true),
                    (&[(3, Some(1)), (3, Some(2)), (4, Some(1))], false),
                    (&[(5, None), (7, None)], true),
                ],
                Compression::None,
            );
            std::fs::copy(&a, &b).expect("copy to distinct inode for the oracle");
            let (stats, actual, saved, copied) =
                run(&[&a, &a], &path("aliased.osm.pbf"), Compression::None);
            let (old, expected, _, _) = run(&[&a, &b], &path("oracle.osm.pbf"), Compression::None);
            assert!(actual == expected, "output bytes changed at a repeated ID");
            assert_eq!((stats.nodes_written, stats.duplicates_removed), (8, 12));
            assert_eq!(stats.blobs_rewritten, old.blobs_rewritten);
            assert_eq!(
                (saved, copied),
                (4, 1),
                "(aliased decodes saved, frames copied)"
            );
        }

        #[test]
        fn hard_link_aliases_keep_argument_precedence_with_other_inputs() {
            let dir = crate::path_guard::tests::scratch();
            let path = |name| dir.path().join(name);
            let a = path("a.osm.pbf");
            let other = path("other.osm.pbf");
            let link = path("hard-link.osm.pbf");
            let b = path("b.osm.pbf");
            let c = path("c.osm.pbf");
            let compression = Compression::default();
            write_nodes(
                &a,
                &[(&[(1, None), (3, None), (5, None)], true)],
                compression,
            );
            write_nodes(
                &other,
                &[(&[(1, None), (2, None), (3, None)], true)],
                compression,
            );
            std::fs::hard_link(&a, &link).expect("hard link to the first inode");
            std::fs::copy(&a, &b).expect("distinct inode");
            std::fs::copy(&a, &c).expect("distinct inode");
            let (stats, actual, saved, copied) = run(
                &[&a, &other, &link, &a],
                &path("aliased.osm.pbf"),
                compression,
            );
            let (_, expected, _, _) =
                run(&[&a, &other, &b, &c], &path("oracle.osm.pbf"), compression);
            assert!(actual == expected, "hard link changed argument precedence");
            assert_eq!(
                (
                    stats.nodes_written,
                    stats.duplicates_removed,
                    stats.total_blobs()
                ),
                (4, 8, 4)
            );
            assert_eq!((saved, copied), (2, 0));
        }
    }

    // The two failure cases drive pass 2's frame reads (`read_block` for an
    // overlap run, `FrameBuf::read` for a passthrough blob) over a real pass-1
    // plan rather than `write_merge` itself: an error return drops pass 2's
    // `PbfWriter` unflushed, which this crate's unit-test builds assert
    // against (see the writer's `Drop`).

    /// A blob of an overlap run that no longer decodes when pass 2 re-reads
    /// it fails located at its input and its frame's offset - the second
    /// input, at a nonzero offset, so first-input attribution cannot pass.
    #[test]
    fn pass2_decode_failure_names_the_input_and_frame() {
        let dir = crate::path_guard::tests::scratch();
        let (a, b) = fixtures(dir.path());
        let merge = plan(&a, &b);
        let (entry, rewrite) = entry_of(&merge, ElementKind::Node, 1);
        assert!(rewrite, "B's node blob overlaps A's");
        assert!(entry.file_offset > 0, "the header blob precedes it");

        // Keep the length and the BlobHeader; make the Blob unparseable.
        let mut bytes = std::fs::read(&b).expect("read B");
        let start = usize::try_from(entry.file_offset).expect("offset");
        let header_len = u32::from_be_bytes(bytes[start..start + 4].try_into().expect("prefix"));
        let payload = start + 4 + header_len as usize;
        let end = start + usize::try_from(entry.frame_len).expect("frame len");
        bytes[payload..end].fill(0xff);
        std::fs::write(&b, &bytes).expect("corrupt B");

        for direct in pass2_transports(dir.path()) {
            let sources = blob_merge::open_sources(
                merge.inputs.clone(),
                direct,
                false,
                &crate::host::Call::detached(),
            )
            .expect("open inputs");
            // Every source's transport, not any one: a pass-2 input left
            // buffered beside a direct one fails here.
            assert_eq!(sources.direct(), vec![direct; merge.inputs.len()]);
            let mut buf = blob_merge::FrameBuf::default();
            let call = crate::host::Call::detached();
            let err = match blob_merge::read_block(&sources[entry.source], entry, &mut buf, &call) {
                Ok(_) => panic!("a corrupt blob must fail pass 2"),
                Err(err) => err,
            };
            assert!(
                matches!(
                    err.kind(),
                    crate::ErrorKind::WireFormat {
                        msg: "varint overflows u64"
                    }
                ),
                "direct {direct}: expected the Blob decode failure, got {err:?}"
            );
            assert_eq!(err.source_path(), Some(b.as_path()));
            assert_eq!(
                err.byte_offset(),
                Some(crate::ByteOffset(entry.file_offset))
            );
        }
    }

    /// The pass-2 transports this host can run: buffered, plus direct where
    /// the build and the scratch filesystem allow it.
    fn pass2_transports(dir: &std::path::Path) -> Vec<bool> {
        #[cfg_attr(not(feature = "linux-direct-io"), allow(unused_mut))]
        let mut transports = vec![false];
        #[cfg(feature = "linux-direct-io")]
        if crate::test_support::direct_reads_supported(dir, "the direct pass-2 read") {
            transports.push(true);
        }
        let _ = dir;
        transports
    }

    /// A passthrough frame that is gone when pass 2 re-reads it (the input
    /// was truncated between passes) fails located at its input and offset.
    #[test]
    fn pass2_read_failure_names_the_input_and_frame() {
        let dir = crate::path_guard::tests::scratch();
        let (a, b) = fixtures(dir.path());
        let merge = plan(&a, &b);
        let (entry, rewrite) = entry_of(&merge, ElementKind::Relation, 1);
        assert!(!rewrite, "B's relation blob passes through");

        let file = std::fs::OpenOptions::new()
            .write(true)
            .open(&b)
            .expect("open B");
        file.set_len(entry.file_offset)
            .expect("truncate B at the relation frame");
        drop(file);

        for direct in pass2_transports(dir.path()) {
            // The transport is the request's, whether or not the output
            // splices the frames this plan copies through.
            for splice in [false, true] {
                let opened = blob_merge::open_sources(
                    merge.inputs.clone(),
                    direct,
                    splice,
                    &crate::host::Call::detached(),
                )
                .expect("open inputs");
                assert_eq!(
                    opened.direct(),
                    vec![direct; merge.inputs.len()],
                    "splice {splice}"
                );
            }
            let sources = blob_merge::open_sources(
                merge.inputs.clone(),
                direct,
                false,
                &crate::host::Call::detached(),
            )
            .expect("open inputs");
            let mut buf = blob_merge::FrameBuf::default();
            let err = match buf.read(&sources[entry.source], entry) {
                Ok(_) => panic!("a missing frame must fail pass 2"),
                Err(err) => err,
            };
            assert!(
                matches!(err.kind(), crate::ErrorKind::Io(io) if io.kind() == std::io::ErrorKind::UnexpectedEof),
                "direct {direct}: expected the frame read to hit end of file, got {err:?}"
            );
            assert_eq!(err.source_path(), Some(b.as_path()));
            assert_eq!(
                err.byte_offset(),
                Some(crate::ByteOffset(entry.file_offset))
            );
        }
    }
}
