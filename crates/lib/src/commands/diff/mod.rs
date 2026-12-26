//! Compare two PBF files and output human-readable differences, as `osmium diff` does.
//!
//! Requires both inputs to declare `Sort.Type_then_ID`. Indexed inputs are
//! compared by the block-pair merge over work units streamed from both
//! inputs (`units`), at every `-j`. Inputs without indexdata use ordered
//! decode read-ahead, with selected kinds compared in validated ranges
//! when more than one worker is available. Memory is bounded by the
//! units and decoded blocks in flight.
//!
//! # Design: content equality, not version ordering
//!
//! Unlike osmium's diff, which uses a version/timestamp comparator to order elements and
//! can produce wrong output when inputs have mismatched metadata (osmium-tool#93), pbfhogg
//! diff uses content equality: two elements with the same type+ID are compared field by
//! field (coordinates, tags, refs, members). This makes diff output deterministic regardless
//! of whether metadata (version, timestamp, changeset, uid) is present, partial, or absent.

pub mod derive;
mod merge_join;
mod ranges;
mod seq;
mod units;
mod view;

use super::Result;
use crate::Element;
use crate::ElementKind;
use crate::coord_fmt::{format_coord, from_decimicro};
use crate::owned::TypeFilter;
use crate::read::input::{InputSource, PinnedInput};
use crate::text_quote::{MemberLabel, Quoted};
use merge_join::{
    BlockMergeAction, ChangeElement, ElementDetail, MergeDetails, MergeSink, StreamingBlocks,
    stream_merge_phase,
};
use std::collections::{HashMap, VecDeque};
use std::io::Write;

// ---------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------

// `require_sorted` is defined in `super::mod` and re-used here.

// ---------------------------------------------------------------------------
// Public types
// ---------------------------------------------------------------------------

/// How [`diff`] and [`diff_stats`] compare two files.
///
/// The default compares every kind of element by its content, without way
/// locations.
#[derive(Clone, Copy, Debug)]
pub struct CompareOptions {
    /// Compare only these kinds of element, by default all. It has to be one at
    /// least: see [`validate`](Self::validate).
    pub type_filter: TypeFilter,
    /// Compare the locations that ways carry too: a way is then also
    /// modified when its locations differ at 1e-7 degrees. Both files must
    /// declare `LocationsOnWays`.
    pub locations: bool,
    /// Worker threads. `Auto` uses one per core of the host. The answer does
    /// not depend on it.
    pub parallelism: crate::Parallelism,
    /// Read both files with `O_DIRECT`. Refused in a build without the
    /// `linux-direct-io` feature.
    pub direct_reads: bool,
}

impl Default for CompareOptions {
    fn default() -> Self {
        Self {
            type_filter: TypeFilter::all(),
            locations: false,
            parallelism: crate::Parallelism::default(),
            direct_reads: false,
        }
    }
}

impl CompareOptions {
    /// Check that there is something to compare. [`diff`] and [`diff_stats`] do
    /// this too, before they open a file.
    ///
    /// # Errors
    ///
    /// [`InvalidArgument`](crate::ErrorKind::InvalidArgument) if
    /// [`type_filter`](Self::type_filter) takes no kind of element. Such a
    /// comparison would find no difference between any two files.
    pub fn validate(&self) -> Result<()> {
        if self.type_filter == TypeFilter::none() {
            return Err(crate::Error::invalid_argument(
                "the type filter of a comparison takes no kind of element, so any two files \
                 would compare as equal",
            ));
        }
        Ok(())
    }
}

/// Options of [`diff`].
///
/// The default writes a line for every element, unchanged ones included.
#[derive(Clone, Copy, Debug, Default)]
pub struct DiffOptions {
    /// What is compared, and how.
    pub compare: CompareOptions,
    /// Leave out the lines of unchanged elements. The comparison can then
    /// skip data that is byte for byte the same in both files and believe
    /// its indexdata, as [`diff_stats`] does.
    pub suppress_common: bool,
    /// Follow every modified element with lines saying what changed in it.
    pub verbose: bool,
}

impl DiffOptions {
    fn relation(&self) -> crate::content::Relation {
        if self.compare.locations {
            crate::content::Relation::ContentLocations
        } else {
            crate::content::Relation::Content
        }
    }

    /// The worker count this run uses: the fixed count, else one per core.
    fn workers(&self, host: &crate::host::Entered<'_>) -> usize {
        resolve_workers(self.compare.parallelism, host)
    }
}

/// The worker count of a diff or derive (`--format osc`) run: the fixed
/// count, else one per core the host reports (one when it reports none).
pub(crate) fn resolve_workers(
    parallelism: crate::Parallelism,
    host: &crate::host::Entered<'_>,
) -> usize {
    parallelism.resolve(|| {
        host.resources
            .parallelism()
            .map_or(1, std::num::NonZeroUsize::get)
    })
}

/// How many elements [`diff`] or [`diff_stats`] found the same and not.
///
/// An ID that occurs several times counts by occurrence, and one that occurs
/// more often in one file counts there as created or deleted.
#[derive(Clone, Copy, Debug, Default)]
#[non_exhaustive]
pub struct DiffStats {
    /// Elements in both files with the same content, but for those in
    /// [`common_claimed`](Self::common_claimed).
    pub common: u64,
    /// Elements in the pairs of blobs that were skipped because they are the
    /// same in both files, as their indexdata has it. Nobody counted them: where
    /// the indexdata is wrong, so is this number. Always 0 for a comparison that
    /// writes a line for every element.
    pub common_claimed: u64,
    /// Elements only in the new file.
    pub created: u64,
    /// Elements in both files with different content.
    pub modified: u64,
    /// Elements only in the old file.
    pub deleted: u64,
}

impl DiffStats {
    /// Whether the comparison found a difference.
    pub fn has_differences(&self) -> bool {
        self.created > 0 || self.modified > 0 || self.deleted > 0
    }

    /// Fold a unit's counts into these. They are counted, so they fit;
    /// `common_claimed` has no part in it (see [`SkippedPair`]).
    fn add_counted(&mut self, unit: &Self) {
        self.common += unit.common;
        self.created += unit.created;
        self.modified += unit.modified;
        self.deleted += unit.deleted;
    }

    /// The command line's summary text. It does not call the files identical:
    /// they can differ in kinds that were left out, in metadata, and in way
    /// locations where these were not compared.
    #[doc(hidden)]
    pub fn write_summary(&self, w: &mut impl std::io::Write) -> std::io::Result<()> {
        let total = self.created + self.modified + self.deleted;
        if total == 0 {
            write!(w, "No differences in what was compared")?;
        } else {
            write!(
                w,
                "{total} differences: {} created, {} modified, {} deleted",
                self.created, self.modified, self.deleted,
            )?;
        }
        writeln!(w, " ({} common elements counted)", self.common)?;
        self.write_claimed(w)
    }

    /// The command line's summary text in the form of osmium's `diff -s`. Its four
    /// classes exclude each other: elements only in the left file, only in the
    /// right one, the same in both, and different in both.
    #[doc(hidden)]
    pub fn write_osmium_summary(&self, w: &mut impl std::io::Write) -> std::io::Result<()> {
        writeln!(
            w,
            "Summary: left={} right={} same={} different={}",
            self.deleted, self.created, self.common, self.modified,
        )?;
        self.write_claimed(w)
    }

    /// The line of either summary for what nobody counted.
    fn write_claimed(&self, w: &mut impl std::io::Write) -> std::io::Result<()> {
        if self.common_claimed > 0 {
            writeln!(
                w,
                "  plus {} common elements in blob pairs skipped without decoding, per their \
                 indexdata (unverified)",
                self.common_claimed,
            )?;
        }
        Ok(())
    }
}

// ---------------------------------------------------------------------------
// Public API
// ---------------------------------------------------------------------------

/// Compare two PBFs and write the differences as text.
///
/// Both files must be sorted by type then ID and declare it. Elements are
/// the same when their content is: coordinates, tags, way nodes, members.
/// Metadata such as version and timestamp is not compared. The text has one
/// line per element, in the files' order: a mark, the kind and ID, and the
/// version where the file has one.
///
/// ```text
///  n1 v3
/// +n2 v1
/// -w10 v4
/// *r7 v2 -> v3
/// ```
///
/// The marks are a space for unchanged, `+` for created, `-` for deleted and
/// `*` for modified. Under [`verbose`](DiffOptions::verbose), indented lines
/// after a modified element say what changed. To get only the counts, call
/// [`diff_stats`]; to get the changes as a change file, call
/// [`derive_changes`](crate::changes::derive_changes).
///
/// Memory use does not grow with the files. Files without indexdata are
/// decoded in full. The files are pinned for the run, `old` first: see
/// [`InputSource::pin`]. An ID that occurs several times in a file is
/// compared occurrence by occurrence.
///
/// The text goes to `output` as the run goes, so a run that fails leaves
/// what it had written by then. `output` is not flushed.
///
/// # Errors
///
/// Besides the [errors every operation shares](crate::changes#errors), by
/// [`ErrorKind`](crate::ErrorKind):
///
/// - [`Unsorted`](crate::ErrorKind::Unsorted): a file does not declare the
///   order, or was found not to hold it.
/// - [`InvalidArgument`](crate::ErrorKind::InvalidArgument): a file is not a
///   regular file, [`locations`](CompareOptions::locations) is set and a
///   file does not declare `LocationsOnWays`, or the options fail
///   [`validate`](CompareOptions::validate).
/// - [`InvalidData`](crate::ErrorKind::InvalidData): files with indexdata
///   repeat one ID over so many blobs, a gigabyte of them, that the
///   comparison cannot be divided. Or, with
///   [`suppress_common`](DiffOptions::suppress_common), the skipped blobs claim
///   more elements than fit a `u64`.
/// - [`MissingIndexdata`](crate::ErrorKind::MissingIndexdata): only some of a
///   file's blobs have indexdata.
/// - [`IndexdataMismatch`](crate::ErrorKind::IndexdataMismatch): a decoded
///   blob is not what its indexdata claims.
/// - [`Io`](crate::ErrorKind::Io): writing to `output` failed.
///
/// # Example
///
/// Write a report to a file that appears only if the comparison succeeds.
/// [`Host`](crate::host::Host#example) shows how to build `host`.
///
/// ```rust,no_run
/// use std::path::Path;
///
/// use pbfhogg::changes::{DiffOptions, diff};
/// use pbfhogg::{Output, Overwrite};
///
/// # fn run(host: &pbfhogg::host::Host) -> pbfhogg::Result<()> {
/// let report = Output::new(
///     Path::new("report.txt"),
///     Overwrite::Refuse,
///     &host.diagnostics,
/// )?
/// .bind(&host.invocation)?;
/// let mut text = report.writer()?;
/// let options = DiffOptions {
///     suppress_common: true,
///     ..DiffOptions::default()
/// };
/// let stats = diff(
///     Path::new("old.osm.pbf"),
///     Path::new("new.osm.pbf"),
///     &mut text,
///     &options,
///     host,
/// )?;
/// text.finish()?;
/// report.publish()?;
/// println!("{} modified", stats.modified);
/// # Ok(())
/// # }
/// ```
#[cfg_attr(feature = "hotpath", hotpath::measure)]
pub fn diff<'a, 'b>(
    old: impl Into<InputSource<'a>>,
    new: impl Into<InputSource<'b>>,
    output: &mut impl Write,
    options: &DiffOptions,
    host: &crate::host::Host,
) -> Result<DiffStats> {
    let host = &host.enter()?;
    host.invocation.check()?;
    options.compare.validate()?;
    let [old, new] = pin_pair(old.into(), new.into(), host)?;
    let stats = compare(&old, &new, Some(output), options, host)?;
    // The completion decision: a cancellation observed by now is reported
    // as one, whatever reached the caller's writer.
    host.invocation.check()?;
    Ok(stats)
}

/// Count the differences between two PBFs.
///
/// The comparison is that of [`diff`] with
/// [`suppress_common`](DiffOptions::suppress_common) set, without the text.
/// Where both files have indexdata, a pair of blobs with the same bytes and
/// the same claims can be skipped undecoded, and those claims are believed:
/// [`common_claimed`](DiffStats::common_claimed) is made of them, damage that both
/// files share goes unnoticed, and a false ID range there can change how the
/// elements around the blobs pair up. The other counts are exact when the
/// claims are true.
///
/// # Errors
///
/// Those of [`diff`], except that nothing is written. Versions are not read
/// for printing, so a damaged one that fails `diff` can pass here.
///
/// # Example
///
/// [`Host`](crate::host::Host#example) shows how to build `host`.
///
/// ```rust,no_run
/// use std::path::Path;
///
/// use pbfhogg::changes::{CompareOptions, diff_stats};
///
/// # fn run(host: &pbfhogg::host::Host) -> pbfhogg::Result<()> {
/// let stats = diff_stats(
///     Path::new("old.osm.pbf"),
///     Path::new("new.osm.pbf"),
///     &CompareOptions::default(),
///     host,
/// )?;
/// if stats.has_differences() {
///     println!("{} created, {} deleted", stats.created, stats.deleted);
/// }
/// # Ok(())
/// # }
/// ```
#[cfg_attr(feature = "hotpath", hotpath::measure)]
pub fn diff_stats<'a, 'b>(
    old: impl Into<InputSource<'a>>,
    new: impl Into<InputSource<'b>>,
    options: &CompareOptions,
    host: &crate::host::Host,
) -> Result<DiffStats> {
    let host = &host.enter()?;
    host.invocation.check()?;
    options.validate()?;
    // Nothing is printed, so byte-equal blobs may be skipped (see above).
    // Every blob that is decoded has its claim checked exact; only the
    // indexed metadata checks that supply printed versions are omitted.
    let options = DiffOptions {
        compare: *options,
        suppress_common: true,
        verbose: false,
    };
    let [old, new] = pin_pair(old.into(), new.into(), host)?;
    let stats = compare::<std::io::Sink>(&old, &new, None, &options, host)?;
    host.invocation.check()?;
    Ok(stats)
}

/// Pin both inputs, `old` first, before either is read: a path spelled
/// exactly as the other shares its pin, a caller's pin is used as it is
/// (see `read::input::pin_sources`). Shared by the text diff and derive.
pub(super) fn pin_pair(
    old: InputSource<'_>,
    new: InputSource<'_>,
    host: &crate::host::Entered<'_>,
) -> Result<[PinnedInput; 2]> {
    let pins = crate::read::input::pin_sources(&[old, new], host)?;
    <[PinnedInput; 2]>::try_from(pins)
        .map_err(|_| crate::Error::internal("diff: two inputs must yield two pins"))
}

/// The comparison shared by [`diff`] and [`diff_stats`]: input checks, path
/// selection and the per-path drivers. `output` is `None` for a count-only
/// run, which formats nothing. The caller owns the entry and completion
/// cancellation checks, and has pinned both inputs: every open below is
/// derived from a pin.
fn compare<W: Write>(
    old: &PinnedInput,
    new: &PinnedInput,
    output: Option<&mut W>,
    options: &DiffOptions,
    host: &crate::host::Entered<'_>,
) -> Result<DiffStats> {
    let jobs = options.workers(host);
    let direct_io = options.compare.direct_reads;
    let filter = options.compare.type_filter;
    let (old_path, new_path) = (old.path(), new.path());

    // Sorted headers, the LocationsOnWays claim and indexdata from one front
    // read of each input.
    let (old_sorted, old_locations, old_indexed) = front_facts(old, direct_io, host)?;
    let (new_sorted, new_locations, new_indexed) = front_facts(new, direct_io, host)?;
    if options.compare.locations {
        for (declared, path, label) in [
            (old_locations, old_path, "Old PBF"),
            (new_locations, new_path, "New PBF"),
        ] {
            if !declared {
                return Err(crate::Error::invalid_argument(format!(
                    "{label} {} does not declare LocationsOnWays; a diff comparing inline way \
                     coordinates needs both inputs to declare them",
                    path.display()
                )));
            }
        }
    }
    crate::commands::input_front::require_sorted(
        old_sorted,
        old_path,
        "Old PBF",
        "Streaming diff merge-walks both inputs in id order.",
    )?;
    crate::commands::input_front::require_sorted(
        new_sorted,
        new_path,
        "New PBF",
        "Streaming diff merge-walks both inputs in id order.",
    )?;
    let both_indexed = old_indexed && new_indexed;
    // Preserve the existing unindexed-route note. The verifier matches
    // its rendered line at a fixed `--jobs 2`.
    if jobs > 1 && !both_indexed {
        crate::host::diag!(
            host.diagnostics,
            Note,
            "diff.sequential_fallback",
            "Using sequential comparison: missing indexdata"
        );
        host.invocation.counter("diff_sequential_fallback", 1);
    }

    host.invocation.marker("DIFF_SCAN_START");

    // Path selection depends on the inputs only, never on whether text is
    // wanted. Unit cuts may follow the output: a text run printing common
    // elements cuts by every frame's elements (see `units::run`), which
    // moves only scheduling, never the answer.
    let stats = if both_indexed {
        diff_block_pair(old, new, output, options, &filter, jobs, direct_io, host)?
    } else {
        diff_element_stream(old, new, output, options, direct_io, &filter, jobs, host)?
    };
    Ok(finish_scan(stats, &host.invocation))
}

/// One front read of an input: whether its header claims
/// `Sort.Type_then_ID`, whether it declares `LocationsOnWays`, and the
/// indexdata hint.
fn front_facts(
    input: &PinnedInput,
    direct_io: bool,
    host: &crate::host::Entered<'_>,
) -> Result<(bool, bool, bool)> {
    let mut front = super::input_front::InputFront::open(input, direct_io, host)?;
    let sorted = front.is_sorted()?;
    let locations = front.header()?.has_locations_on_ways();
    let indexed = front.indexed()?;
    Ok((sorted, locations, indexed))
}

/// Close the scan: the end marker and the result counters, on every path.
fn finish_scan(stats: DiffStats, invocation: &crate::host::Recorder) -> DiffStats {
    invocation.marker("DIFF_SCAN_END");
    // Both together, as in earlier records, so only an estimate.
    invocation.counter(
        "diff_common",
        stats.common.saturating_add(stats.common_claimed),
    );
    invocation.counter("diff_created", stats.created);
    invocation.counter("diff_modified", stats.modified);
    invocation.counter("diff_deleted", stats.deleted);
    stats
}

/// The diff of two indexed inputs: the block-pair merge over work units
/// streamed from both inputs (see `units`). Zero String allocation for
/// unchanged elements.
///
/// `output` is `None` for a count-only run: blocks are read, decoded and
/// merged as for a text run with `suppress_common` (the byte-equal fast path
/// follows `suppress_common`, not the absence of text, and `diff_stats` sets
/// it, so a byte-identical pair is eligible to be skipped undecoded), only nothing is
/// formatted and no version is read for printing. A text run's workers hand their text
/// over in chunks, written to `output` in unit order as the run goes.
#[allow(clippy::too_many_arguments)]
#[cfg_attr(feature = "hotpath", hotpath::measure)]
fn diff_block_pair<W: Write>(
    old: &PinnedInput,
    new: &PinnedInput,
    output: Option<&mut W>,
    options: &DiffOptions,
    filter: &TypeFilter,
    jobs: usize,
    direct_io: bool,
    host: &crate::host::Entered<'_>,
) -> Result<DiffStats> {
    // DIFF_SCAN_START/END and the diff_* result counters are the caller's.
    let phases: Vec<units::Phase> = [
        (
            ElementKind::Node,
            filter.nodes,
            "DIFF_PHASE_NODE_START",
            "DIFF_PHASE_NODE_END",
        ),
        (
            ElementKind::Way,
            filter.ways,
            "DIFF_PHASE_WAY_START",
            "DIFF_PHASE_WAY_END",
        ),
        (
            ElementKind::Relation,
            filter.relations,
            "DIFF_PHASE_REL_START",
            "DIFF_PHASE_REL_END",
        ),
    ]
    .into_iter()
    .filter(|&(_, enabled, _, _)| enabled)
    .map(|(kind, _, start_marker, end_marker)| units::Phase {
        kind,
        start_marker,
        end_marker,
    })
    .collect();

    let text = output.is_some();
    let (chunk_bytes, overflow_cap) = text_unit_limits(&host.invocation);
    let overflow = TextOverflow::new(overflow_cap);
    let make_sink = |_unit: usize| TextUnitSink {
        state: DiffState::new(options),
        pieces: text.then(|| TextPieces::new(chunk_bytes, &overflow)),
    };
    let mut consumer = TextConsumer {
        output,
        stats: DiffStats::default(),
        old: old.path(),
        options: std::marker::PhantomData,
    };
    let merge_stats = units::run(
        old,
        new,
        &phases,
        jobs,
        direct_io,
        options.suppress_common,
        text && !options.suppress_common,
        &make_sink,
        &mut consumer,
        host,
    )?;
    emit_merge_stats_counters(&merge_stats, &host.invocation);
    if text {
        use std::sync::atomic::Ordering;
        host.invocation.counter(
            "diff_text_overflow_chunks",
            overflow.held.load(Ordering::Relaxed),
        );
        host.invocation.counter(
            "diff_text_overflow_peak_bytes",
            overflow.peak.load(Ordering::Relaxed),
        );
    }
    Ok(consumer.stats)
}

/// Where a diff's merge actions go: the counts, and the text when there is
/// an output. One sink for every path - each shard of the block-pair merge
/// and the unindexed element stream - so a difference prints the same line
/// (and, under `verbose`, the same details) at any shard count and whether
/// or not the inputs carried indexdata.
struct DiffState<'a> {
    options: &'a DiffOptions,
    /// What was counted: `common_claimed` stays 0 here.
    stats: DiffStats,
    /// The pairs of blobs that were skipped as equal, in file order.
    skipped: Vec<SkippedPair>,
}

/// A pair of blobs skipped as equal: the number of elements it claims, and where
/// the old file has it.
///
/// A unit lists its pairs, and the calling thread adds the claims up in file
/// order, so that the refusal of claims that do not fit names the blob where the
/// sum overflows. The list is small beside the unit, which holds two frames and their
/// bodies for each entry.
struct SkippedPair {
    claimed: u64,
    blob_index: u64,
    frame_offset: u64,
}

/// What a unit hands back at its end.
struct UnitCounts {
    counted: DiffStats,
    skipped: Vec<SkippedPair>,
}

impl<'a> DiffState<'a> {
    fn new(options: &'a DiffOptions) -> Self {
        Self {
            options,
            stats: DiffStats::default(),
            skipped: Vec::new(),
        }
    }

    fn details(&self, text: bool) -> MergeDetails {
        let compact = if text {
            ElementDetail::Version
        } else {
            ElementDetail::Id
        };
        let modified = if text && self.options.verbose {
            ElementDetail::Content
        } else {
            compact
        };
        MergeDetails {
            common_version: text && !self.options.suppress_common,
            modified: [modified; 2],
            only: [compact; 2],
        }
    }

    fn record(
        &mut self,
        output: Option<&mut impl Write>,
        kind: ElementKind,
        action: BlockMergeAction<'_>,
    ) -> Result<()> {
        let type_char = kind.type_char();
        match action {
            BlockMergeAction::BlobEqual {
                count,
                blob_index,
                frame_offset,
                ..
            } => self.skipped.push(SkippedPair {
                claimed: count,
                blob_index,
                frame_offset,
            }),
            // A single-sided run's count is counted from the decoded block;
            // count-only runs skip the element walk that exists only to
            // format each line.
            BlockMergeAction::BlobOldOnly(run) => {
                self.stats.deleted += run.count;
                if let Some(out) = output {
                    run.try_for_each(ElementDetail::Version, |elem| {
                        write_compact_line(out, '-', type_char, elem.id(), elem.version())
                    })?;
                }
            }
            BlockMergeAction::BlobNewOnly(run) => {
                self.stats.created += run.count;
                if let Some(out) = output {
                    run.try_for_each(ElementDetail::Version, |elem| {
                        write_compact_line(out, '+', type_char, elem.id(), elem.version())
                    })?;
                }
            }
            BlockMergeAction::ElementEqual { id, version } => {
                if !self.options.suppress_common
                    && let Some(out) = output
                {
                    write_compact_line(out, ' ', type_char, id, version)?;
                }
                self.stats.common += 1;
            }
            BlockMergeAction::ElementModified { old, new } => {
                if let Some(out) = output {
                    write_modified_line(out, type_char, old.id(), old.version(), new.version())?;
                    if self.options.verbose {
                        let (old, new) = (old.content()?, new.content()?);
                        write_modified_details_borrowed(out, old, new)?;
                        if self.options.compare.locations
                            && let (Element::Way(ow), Element::Way(nw)) = (old, new)
                        {
                            write_way_location_details(out, ow, nw)?;
                        }
                    }
                }
                self.stats.modified += 1;
            }
            BlockMergeAction::ElementOldOnly(o) => {
                if let Some(out) = output {
                    write_compact_line(out, '-', type_char, o.id(), o.version())?;
                }
                self.stats.deleted += 1;
            }
            BlockMergeAction::ElementNewOnly(n) => {
                if let Some(out) = output {
                    write_compact_line(out, '+', type_char, n.id(), n.version())?;
                }
                self.stats.created += 1;
            }
        }
        Ok(())
    }
}

struct DiffSink<'a, O> {
    output: Option<O>,
    state: DiffState<'a>,
}

impl<O: Write> MergeSink for DiffSink<'_, O> {
    fn record(&mut self, kind: ElementKind, action: BlockMergeAction<'_>) -> Result<()> {
        self.state.record(self.output.as_mut(), kind, action)
    }

    fn equality(&self) -> crate::content::Equality {
        crate::content::Equality::Relation(self.state.options.relation())
    }

    fn details(&self) -> MergeDetails {
        self.state.details(self.output.is_some())
    }
}

/// The text diff's run-wide allowance for chunks held past a full channel
/// ([`crate::tunables::DIFF_TEXT_OVERFLOW_BYTES`]), shared by every unit.
struct TextOverflow {
    cap: usize,
    used: std::sync::atomic::AtomicUsize,
    /// The most `used` ever reached, and how many chunks were ever held
    /// (sidecar counters).
    peak: std::sync::atomic::AtomicUsize,
    held: std::sync::atomic::AtomicUsize,
}

impl TextOverflow {
    fn new(cap: usize) -> Self {
        Self {
            cap,
            used: std::sync::atomic::AtomicUsize::new(0),
            peak: std::sync::atomic::AtomicUsize::new(0),
            held: std::sync::atomic::AtomicUsize::new(0),
        }
    }

    /// Charge `bytes` if the allowance has room for all of it, never past
    /// the cap (checked update, so concurrent units cannot oversubscribe).
    fn reserve(&self, bytes: usize) -> bool {
        use std::sync::atomic::Ordering;
        let reserved = self
            .used
            .try_update(Ordering::AcqRel, Ordering::Acquire, |used| {
                used.checked_add(bytes).filter(|&n| n <= self.cap)
            });
        match reserved {
            Ok(before) => {
                self.peak.fetch_max(before + bytes, Ordering::Relaxed);
                self.held.fetch_add(1, Ordering::Relaxed);
                true
            }
            Err(_) => false,
        }
    }
}

/// One chunk held past its unit's full channel, owning its charge on the
/// allowance: dropping it, sent or not (an error, a cancellation, a caught
/// panic), releases what it was charged.
struct HeldChunk<'r> {
    chunk: Vec<u8>,
    charged: usize,
    overflow: &'r TextOverflow,
}

impl Drop for HeldChunk<'_> {
    fn drop(&mut self) {
        self.overflow
            .used
            .fetch_sub(self.charged, std::sync::atomic::Ordering::AcqRel);
    }
}

/// A text diff unit's worker side formats directly into owned chunks
/// (`None` counting only). When the unit's channel is full a piece is held in
/// memory against the run's [`TextOverflow`] allowance instead of blocking,
/// so a unit the consumer is not reading yet keeps formatting; once the
/// allowance is spent it blocks as before. Held pieces go out strictly in
/// order, ahead of any newer piece.
struct TextUnitSink<'a> {
    state: DiffState<'a>,
    pieces: Option<TextPieces<'a>>,
}

struct TextPieces<'a> {
    pending: Vec<u8>,
    chunk_bytes: usize,
    overflow: &'a TextOverflow,
    held: VecDeque<HeldChunk<'a>>,
}

impl<'a> TextPieces<'a> {
    fn new(chunk_bytes: usize, overflow: &'a TextOverflow) -> Self {
        Self {
            pending: Vec::new(),
            chunk_bytes,
            overflow,
            held: VecDeque::new(),
        }
    }

    /// Send held pieces, oldest first, while the channel has room.
    fn drain_held(&mut self, out: &mut dyn units::UnitOut<Vec<u8>>) -> Result<()> {
        // loop-ends: sends one held piece per pass and stops at the first
        // full channel; never waits
        while let Some(mut front) = self.held.pop_front() {
            let chunk = std::mem::take(&mut front.chunk);
            if let Some(back) = out.try_send(chunk)? {
                front.chunk = back;
                self.held.push_front(front);
                break;
            }
            // Sent: the channel owns the bytes now; `front` releases its
            // charge here.
        }
        Ok(())
    }

    /// Send every held piece, blocking, each keeping its charge until its
    /// send returns.
    fn flush_held(&mut self, out: &mut dyn units::UnitOut<Vec<u8>>) -> Result<()> {
        while let Some(mut front) = self.held.pop_front() {
            out.send(std::mem::take(&mut front.chunk))?;
        }
        Ok(())
    }

    /// Hand one piece over: straight to the channel when nothing is held
    /// and it has room, else held against the allowance, else (allowance
    /// spent) after every held piece, blocking.
    fn emit(&mut self, piece: Vec<u8>, out: &mut dyn units::UnitOut<Vec<u8>>) -> Result<()> {
        self.drain_held(out)?;
        let piece = if self.held.is_empty() {
            match out.try_send(piece)? {
                None => return Ok(()),
                Some(piece) => piece,
            }
        } else {
            piece
        };
        let charged = piece.capacity();
        if self.overflow.reserve(charged) {
            self.held.push_back(HeldChunk {
                chunk: piece,
                charged,
                overflow: self.overflow,
            });
            return Ok(());
        }
        self.flush_held(out)?;
        out.send(piece)
    }
}

/// Format directly into the allocation the channel will own. Fill and
/// hand off a piece even when a single action spans several pieces.
struct TextChunkWriter<'w, 'a> {
    pieces: &'w mut TextPieces<'a>,
    out: &'w mut dyn units::UnitOut<Vec<u8>>,
}

impl Write for TextChunkWriter<'_, '_> {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        let pieces = &mut self.pieces;
        if bytes.is_empty() {
            return Ok(0);
        }
        if pieces.pending.capacity() == 0 {
            // Reserve a full piece once so growth cannot recopy its prefix.
            pieces.pending = Vec::with_capacity(pieces.chunk_bytes);
        }
        let written = bytes.len().min(pieces.chunk_bytes - pieces.pending.len());
        pieces.pending.extend_from_slice(&bytes[..written]);
        if pieces.pending.len() == pieces.chunk_bytes {
            let piece = std::mem::take(&mut pieces.pending);
            pieces.emit(piece, self.out).map_err(std::io::Error::from)?;
        }
        Ok(written)
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

impl units::UnitSink for TextUnitSink<'_> {
    type Item = Vec<u8>;
    type Stats = UnitCounts;

    fn equality(&self) -> crate::content::Equality {
        crate::content::Equality::Relation(self.state.options.relation())
    }

    fn details(&self) -> MergeDetails {
        self.state.details(self.pieces.is_some())
    }

    fn record_into(
        &mut self,
        kind: ElementKind,
        action: BlockMergeAction<'_>,
        out: &mut dyn units::UnitOut<Vec<u8>>,
    ) -> Result<()> {
        let mut writer = if let Some(pieces) = self.pieces.as_mut() {
            // Free held pieces as the channel drains and detect abandonment.
            if !pieces.held.is_empty() {
                pieces.drain_held(out)?;
            }
            Some(TextChunkWriter { pieces, out })
        } else {
            None
        };
        self.state.record(writer.as_mut(), kind, action)
    }

    fn finish_into(self, out: &mut dyn units::UnitOut<Vec<u8>>) -> Result<UnitCounts> {
        if let Some(mut pieces) = self.pieces {
            pieces.flush_held(out)?;
            if !pieces.pending.is_empty() {
                // The consumer retains the allocation, so trim the unused
                // capacity of the last piece before handing it over.
                out.send(pieces.pending.into_boxed_slice().into_vec())?;
            }
        }
        Ok(UnitCounts {
            counted: self.state.stats,
            skipped: self.state.skipped,
        })
    }
}

/// A text diff unit's chunk size and the run's overflow allowance: the
/// tunables, or the fault plan's overrides in a test-hooks build.
fn text_unit_limits(invocation: &crate::host::Recorder) -> (usize, usize) {
    let (mut chunk, mut overflow) = (
        crate::tunables::DIFF_OUTPUT_CHUNK_BYTES,
        crate::tunables::DIFF_TEXT_OVERFLOW_BYTES,
    );
    #[cfg(pbfhogg_test_hooks)]
    {
        use std::sync::atomic::Ordering;
        let faults = invocation.faults();
        let forced = faults.diff_text_chunk_bytes.load(Ordering::Relaxed);
        if forced > 0 {
            chunk = forced;
        }
        let forced = faults.diff_text_overflow_bytes.load(Ordering::Relaxed);
        if forced > 0 {
            overflow = forced;
        }
    }
    #[cfg(not(pbfhogg_test_hooks))]
    let _ = (invocation, &mut chunk, &mut overflow);
    (chunk, overflow)
}

/// The text diff's side on the calling thread: chunks to the caller's
/// writer (nothing, counting only), counts folded in unit order.
struct TextConsumer<'w, 'o, W: Write> {
    output: Option<&'w mut W>,
    stats: DiffStats,
    /// The old file, to locate the pair whose claim does not fit.
    old: &'w std::path::Path,
    /// The options the workers' sinks borrow.
    options: std::marker::PhantomData<&'o DiffOptions>,
}

impl<'o, W: Write> units::UnitConsumer for TextConsumer<'_, 'o, W> {
    type Sink = TextUnitSink<'o>;

    const WORKER: &'static str = "diff unit worker";

    /// A failed write - the reader of a stdout pipe going away is the
    /// ordinary case (`diff a b | head`) - ends the run.
    fn item(&mut self, item: Vec<u8>) -> Result<()> {
        if let Some(out) = self.output.as_mut() {
            out.write_all(&item)?;
        }
        Ok(())
    }

    /// Counts come from units that ended well, after their text, which streams
    /// while they work. So a caller's writer can hold the text of a unit whose
    /// claims are refused here, as it can that of any run that fails.
    fn finish_unit(&mut self, unit: UnitCounts) -> Result<()> {
        self.stats.add_counted(&unit.counted);
        for pair in unit.skipped {
            self.stats.common_claimed = crate::blob_meta::add_claimed(
                self.stats.common_claimed,
                pair.claimed,
                "blobs skipped because both files have them",
            )
            .map_err(|e| {
                e.locate(crate::error::Location::new(
                    Some(&std::sync::Arc::from(self.old)),
                    Some(pair.blob_index),
                    Some(crate::ByteOffset(pair.frame_offset)),
                ))
            })?;
        }
        Ok(())
    }

    fn on_kind_end(
        &mut self,
        kind: ElementKind,
        units: usize,
        _max_blobs: usize,
        _min_blobs: usize,
        invocation: &crate::host::Recorder,
    ) {
        let name = match kind {
            ElementKind::Node => "diffpar_node_units",
            ElementKind::Way => "diffpar_way_units",
            ElementKind::Relation => "diffpar_rel_units",
        };
        invocation.counter(name, units);
    }

    #[cfg(pbfhogg_test_hooks)]
    fn panic_hook(faults: &crate::test_hooks::FaultPlan) -> &std::sync::atomic::AtomicUsize {
        &faults.diff_unit_panic
    }

    #[cfg(pbfhogg_test_hooks)]
    fn panic_message(idx: usize) -> String {
        format!("test-hooks: diff unit {idx} panicking")
    }
}

/// Emit `mergejoin_shadow_*` counters accumulated across all shards and
/// phases. Shadow-only - no code-path change. Shared by the text diff and
/// derive (`--format osc`), which both drive the block-pair merge and
/// report the same shadow view.
fn emit_merge_stats_counters(
    s: &merge_join::BlockPairMergeStats,
    invocation: &crate::host::Recorder,
) {
    invocation.counter("mergejoin_shadow_pairs_byte_equal", s.pairs_byte_equal);
    invocation.counter(
        "mergejoin_shadow_elements_byte_equal",
        s.elements_byte_equal,
    );
    invocation.counter(
        "mergejoin_shadow_pairs_overlapping_decoded",
        s.pairs_overlapping_decoded,
    );
    invocation.counter(
        "mergejoin_shadow_elements_overlapping_decoded",
        s.elements_overlapping_decoded,
    );
    invocation.counter("mergejoin_shadow_blobs_old_only", s.blobs_old_only);
    invocation.counter("mergejoin_shadow_elements_old_only", s.elements_old_only);
    invocation.counter("mergejoin_shadow_blobs_new_only", s.blobs_new_only);
    invocation.counter("mergejoin_shadow_elements_new_only", s.elements_new_only);
}

/// Fallback diff path for inputs without indexdata: the element-level
/// streaming merge, fed through the same [`DiffSink`] as the block-pair
/// path. `output` is `None` for a count-only run, which merges exactly the
/// same elements.
#[cfg_attr(feature = "hotpath", hotpath::measure)]
#[allow(clippy::too_many_arguments)]
fn diff_element_stream<W: Write>(
    old: &PinnedInput,
    new: &PinnedInput,
    output: Option<&mut W>,
    options: &DiffOptions,
    direct_io: bool,
    filter: &TypeFilter,
    jobs: usize,
    host: &crate::host::Entered<'_>,
) -> Result<DiffStats> {
    let mut sink = DiffSink {
        output,
        state: DiffState::new(options),
    };

    let phases = [
        (
            ElementKind::Node,
            filter.nodes,
            "DIFF_PHASE_NODE_START",
            "DIFF_PHASE_NODE_END",
        ),
        (
            ElementKind::Way,
            filter.ways,
            "DIFF_PHASE_WAY_START",
            "DIFF_PHASE_WAY_END",
        ),
        (
            ElementKind::Relation,
            filter.relations,
            "DIFF_PHASE_REL_START",
            "DIFF_PHASE_REL_END",
        ),
    ];
    let range_kinds = if jobs > 1 {
        *filter
    } else {
        TypeFilter::none()
    };
    let (decode, compare) = if range_kinds != TypeFilter::none() {
        ranges::worker_split(jobs)
    } else {
        (jobs, 0)
    };
    StreamingBlocks::with_pair(
        old,
        new,
        direct_io,
        decode,
        range_kinds,
        host,
        |old_src, new_src| {
            for (kind, enabled, start, end) in phases {
                if enabled {
                    host.invocation.marker(start);
                    if compare == 0
                        || diff_ranges(
                            old_src,
                            new_src,
                            kind,
                            compare,
                            &mut sink,
                            &host.invocation,
                        )?
                    {
                        stream_merge_phase(old_src, new_src, kind, &mut sink)?;
                    }
                    host.invocation.marker(end);
                } else {
                    skip_kind(old_src, new_src, kind)?;
                }
            }
            // This route decodes everything, so it skips no pair.
            Ok(sink.state.stats)
        },
    )
}

/// Keep the caller's Write operations on the caller thread, in the same
/// order and with the same arguments as the serial merge. Common rows
/// without output only add to the counts. Verbose modifications refer
/// back to rows of the unit's accepted blocks, named where the worker met
/// them, so the caller rebuilds only those rows; their claimed versions
/// travel beside, since a rebuilt row carries no metadata.
enum RangeTextAction {
    Equal(i64, Option<i32>),
    OldOnly(i64, Option<i32>),
    NewOnly(i64, Option<i32>),
    Modified(i64, Option<i32>, Option<i32>),
    /// An index into [`RangeText::verbose`]. Kept to one word: the
    /// planner charges every text row this enum's size, and a second
    /// variant as wide as `Modified` would cost it its niche layout.
    VerboseModified(usize),
}

const _: () = assert!(size_of::<RangeTextAction>() <= 24);

/// A verbose modification's two rows, old then new, with the versions the
/// worker read from them.
#[derive(Clone, Copy)]
struct VerbosePair {
    rows: [ranges::RangeRow; 2],
    versions: [Option<i32>; 2],
}

struct RangeText {
    range: ranges::KeyRange,
    actions: Vec<RangeTextAction>,
    verbose: Vec<VerbosePair>,
    counts: DiffStats,
    result: Result<()>,
}

impl<W: Write> crate::ordered_pool::StreamConsumer<(), RangeText> for DiffSink<'_, W> {
    fn item(&mut self, _: usize, (): ()) -> Result<()> {
        Ok(())
    }

    fn finish_task(&mut self, _: usize, unit: RangeText) -> Result<()> {
        let compact = |id, version| ChangeElement::Compact { id, version };
        for action in unit.actions {
            let action = match action {
                RangeTextAction::Equal(id, version) => {
                    BlockMergeAction::ElementEqual { id, version }
                }
                RangeTextAction::OldOnly(id, version) => {
                    BlockMergeAction::ElementOldOnly(compact(id, version))
                }
                RangeTextAction::NewOnly(id, version) => {
                    BlockMergeAction::ElementNewOnly(compact(id, version))
                }
                RangeTextAction::Modified(id, old, new) => BlockMergeAction::ElementModified {
                    old: compact(id, old),
                    new: compact(id, new),
                },
                RangeTextAction::VerboseModified(index) => {
                    let VerbosePair {
                        rows: [old_row, new_row],
                        versions: [old, new],
                    } = *unit
                        .verbose
                        .get(index)
                        .ok_or_else(|| crate::Error::internal("diff action outside its range"))?;
                    BlockMergeAction::ElementModified {
                        old: ChangeElement::Content {
                            element: unit.range.attach(0, old_row)?,
                            version: old,
                        },
                        new: ChangeElement::Content {
                            element: unit.range.attach(1, new_row)?,
                            version: new,
                        },
                    }
                }
            };
            self.record(unit.range.kind, action)?;
        }
        self.state.stats.add_counted(&unit.counts);
        unit.result
    }
}

fn diff_ranges<'feed, W: Write>(
    old: &mut StreamingBlocks<'feed>,
    new: &mut StreamingBlocks<'feed>,
    kind: ElementKind,
    workers: usize,
    sink: &mut DiffSink<'_, W>,
    invocation: &crate::host::Recorder,
) -> Result<bool> {
    let options = sink.state.options;
    let details = sink.details();
    let equality = sink.equality();
    let text = sink.output.is_some();
    ranges::run(
        [old, new],
        kind,
        workers,
        // At most one verbose pair per two accepted rows, so a pair per row
        // leaves room for the vector's doubling.
        if text {
            2 * size_of::<RangeTextAction>()
                + if options.verbose {
                    size_of::<VerbosePair>()
                } else {
                    0
                }
        } else {
            0
        },
        invocation,
        |range, _| {
            let mut actions = Vec::new();
            let mut verbose = Vec::new();
            let mut state = DiffState::new(options);
            let on_action = |action: BlockMergeAction<'_>, rows: Option<[ranges::RangeRow; 2]>| {
                if !text {
                    return state.record(None::<&mut std::io::Sink>, kind, action);
                }
                let action = match action {
                    BlockMergeAction::ElementEqual { id, version } => {
                        if options.suppress_common {
                            state.stats.common += 1;
                            return Ok(());
                        }
                        RangeTextAction::Equal(id, version)
                    }
                    BlockMergeAction::ElementOldOnly(o) => {
                        RangeTextAction::OldOnly(o.id(), o.version())
                    }
                    BlockMergeAction::ElementNewOnly(n) => {
                        RangeTextAction::NewOnly(n.id(), n.version())
                    }
                    BlockMergeAction::ElementModified { old, new } => {
                        if options.verbose {
                            let rows = rows.ok_or_else(|| {
                                crate::Error::internal("diff modification without both rows")
                            })?;
                            verbose.push(VerbosePair {
                                rows,
                                versions: [old.version(), new.version()],
                            });
                            RangeTextAction::VerboseModified(verbose.len() - 1)
                        } else {
                            RangeTextAction::Modified(old.id(), old.version(), new.version())
                        }
                    }
                    _ => {
                        return Err(crate::Error::internal("diff range emitted a blob action"));
                    }
                };
                actions.push(action);
                Ok(())
            };
            // Only verbose text rebuilds rows, so only it names them.
            let locate = text && options.verbose;
            let result = range.compare(equality, details.common_version, locate, on_action);
            // Writes before an equality error still reach the output, and
            // a failure in that prefix takes precedence over the error.
            Ok(RangeText {
                range,
                actions,
                verbose,
                counts: state.stats,
                result,
            })
        },
        sink,
    )
}

/// Advance both cursors past a kind the type filter excludes, wherever it
/// sits: before a selected kind, so the next phase starts at its own first
/// block, or after the last one, so a misplaced block of a selected kind in
/// the tail is refused rather than left unread. Excluded blocks are
/// classified and dropped without converting their elements; see
/// [`StreamingBlocks::skip_kind`] for what that does and does not check.
fn skip_kind(
    old_src: &mut StreamingBlocks<'_>,
    new_src: &mut StreamingBlocks<'_>,
    kind: ElementKind,
) -> Result<()> {
    old_src.skip_kind(kind)?;
    new_src.skip_kind(kind)
}

// ---------------------------------------------------------------------------
// Output formatting -- compact lines
// ---------------------------------------------------------------------------

pub(super) fn write_compact_line(
    output: &mut impl Write,
    prefix: char,
    type_char: char,
    id: i64,
    version: Option<i32>,
) -> Result<()> {
    match version {
        Some(v) => writeln!(output, "{prefix}{type_char}{id} v{v}")?,
        None => writeln!(output, "{prefix}{type_char}{id}")?,
    }
    Ok(())
}

pub(super) fn write_modified_line(
    output: &mut impl Write,
    type_char: char,
    id: i64,
    old_version: Option<i32>,
    new_version: Option<i32>,
) -> Result<()> {
    match (old_version, new_version) {
        (Some(ov), Some(nv)) if ov != nv => writeln!(output, "*{type_char}{id} v{ov} -> v{nv}")?,
        (_, Some(v)) => writeln!(output, "*{type_char}{id} v{v}")?,
        (Some(v), None) => writeln!(output, "*{type_char}{id} v{v}")?,
        (None, None) => writeln!(output, "*{type_char}{id}")?,
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// Verbose details
// ---------------------------------------------------------------------------

/// Write verbose modification details using borrowed element references.
///
/// Every string is resolved through the checked lookups: a tag key, value
/// or member role whose string index is past the block's string table is an
/// error, not a silently shortened detail list.
pub(super) fn write_modified_details_borrowed(
    output: &mut dyn Write,
    old: &Element<'_>,
    new: &Element<'_>,
) -> Result<()> {
    match (old, new) {
        (Element::DenseNode(_) | Element::Node(_), Element::DenseNode(_) | Element::Node(_)) => {
            write_node_details_borrowed(output, old, new)
        }
        (Element::Way(ow), Element::Way(nw)) => write_way_details_borrowed(output, ow, nw),
        (Element::Relation(or), Element::Relation(nr)) => {
            write_relation_details_borrowed(output, or, nr)
        }
        _ => Ok(()),
    }
}

fn write_node_details_borrowed(
    output: &mut dyn Write,
    old: &Element<'_>,
    new: &Element<'_>,
) -> Result<()> {
    let (o_lat, o_lon) = match old {
        Element::DenseNode(dn) => (dn.decimicro_lat()?, dn.decimicro_lon()?),
        Element::Node(n) => (n.decimicro_lat()?, n.decimicro_lon()?),
        _ => return Ok(()),
    };
    let (n_lat, n_lon) = match new {
        Element::DenseNode(dn) => (dn.decimicro_lat()?, dn.decimicro_lon()?),
        Element::Node(n) => (n.decimicro_lat()?, n.decimicro_lon()?),
        _ => return Ok(()),
    };
    if o_lat != n_lat || o_lon != n_lon {
        let mut buf = String::new();
        format_coord(&mut buf, from_decimicro(o_lat));
        let old_lat = buf.clone();
        format_coord(&mut buf, from_decimicro(o_lon));
        let old_lon = buf.clone();
        format_coord(&mut buf, from_decimicro(n_lat));
        let new_lat = buf.clone();
        format_coord(&mut buf, from_decimicro(n_lon));
        writeln!(
            output,
            "  coordinates: ({old_lat}, {old_lon}) -> ({new_lat}, {buf})",
        )?;
    }
    write_tag_diff_borrowed(output, old, new)?;
    Ok(())
}

fn write_way_details_borrowed(
    output: &mut dyn Write,
    old: &crate::Way<'_>,
    new: &crate::Way<'_>,
) -> Result<()> {
    let old_refs: Vec<i64> = old.refs().collect();
    let new_refs: Vec<i64> = new.refs().collect();
    write_seq_edit(output, "ref", "refs", &old_refs, &new_refs, |w, id| {
        write!(w, "n{id}")
    })?;
    write_tag_diff_iter(output, old.tags(), new.tags())?;
    Ok(())
}

/// `diff --locations -v`: one line per ref position whose inline location
/// differs, naming the ref on each side and its coordinates, or `absent`
/// where a side has no location there (a list shorter than the other, or
/// none at all). Positions run to the longest of both sides' refs and
/// location lists, so a missing list never hides a position.
fn write_way_location_details(
    output: &mut dyn Write,
    old: &crate::Way<'_>,
    new: &crate::Way<'_>,
) -> Result<()> {
    let old_refs: Vec<i64> = old.refs().collect();
    let new_refs: Vec<i64> = new.refs().collect();
    let old_locs: Vec<(i64, i64)> = crate::content::way_locations(old).collect::<Result<_>>()?;
    let new_locs: Vec<(i64, i64)> = crate::content::way_locations(new).collect::<Result<_>>()?;
    let positions = old_refs
        .len()
        .max(new_refs.len())
        .max(old_locs.len())
        .max(new_locs.len());
    let differing: Vec<usize> = (0..positions)
        .filter(|&i| old_locs.get(i) != new_locs.get(i))
        .collect();
    if differing.is_empty() {
        return Ok(());
    }
    if differing.len() > crate::tunables::VERBOSE_SEQUENCE_DIFF_MAX_EDITS {
        writeln!(
            output,
            "  locations: {} of {positions} positions differ (details omitted)",
            differing.len()
        )?;
        return Ok(());
    }
    let side = |refs: &[i64], locs: &[(i64, i64)], i: usize| {
        let r = refs
            .get(i)
            .map_or_else(|| "-".to_owned(), |r| format!("n{r}"));
        let l = locs.get(i).map_or_else(
            || "absent".to_owned(),
            |&(lat, lon)| format!("({}, {})", format_e7(lat), format_e7(lon)),
        );
        format!("{r} {l}")
    };
    for i in differing {
        writeln!(
            output,
            "  location {i}: {} -> {}",
            side(&old_refs, &old_locs, i),
            side(&new_refs, &new_locs, i)
        )?;
    }
    Ok(())
}

/// A decimicrodegree value as exact decimal degrees, seven places, in
/// integer arithmetic: an `i64` far outside the geographic domain prints as
/// what it is, never aliased or rounded.
fn format_e7(v: i64) -> String {
    let sign = if v < 0 { "-" } else { "" };
    let a = v.unsigned_abs();
    format!("{sign}{}.{:07}", a / 10_000_000, a % 10_000_000)
}

fn write_relation_details_borrowed(
    output: &mut dyn Write,
    old: &crate::Relation<'_>,
    new: &crate::Relation<'_>,
) -> Result<()> {
    write_member_diff_borrowed(output, old, new)?;
    write_tag_diff_iter(output, old.tags(), new.tags())?;
    Ok(())
}

/// Tag diff using borrowed, checked tag iterators. No String allocation for
/// key/value data.
fn write_tag_diff_iter<'a>(
    output: &mut dyn Write,
    old_tags: impl Iterator<Item = (&'a str, &'a str)>,
    new_tags: impl Iterator<Item = (&'a str, &'a str)>,
) -> Result<()> {
    let old_vec: Vec<(&str, &str)> = old_tags.collect();
    let new_vec: Vec<(&str, &str)> = new_tags.collect();
    let old_map: HashMap<&str, &str> = old_vec.iter().copied().collect();
    let new_map: HashMap<&str, &str> = new_vec.iter().copied().collect();

    // A duplicate key makes the keyed view ambiguous: fall back to the
    // ordered (key, value) sequence diff, which accounts for every copy.
    if old_map.len() != old_vec.len() || new_map.len() != new_vec.len() {
        return write_seq_edit(output, "tag", "tags", &old_vec, &new_vec, |w, (k, v)| {
            write!(w, "{}={}", Quoted(k), Quoted(v))
        });
    }

    // Count before writing: an omitted detail must never look like a
    // complete keyed diff with only its tail silently missing.
    let removed = old_vec
        .iter()
        .filter(|(k, _)| !new_map.contains_key(k))
        .count();
    let changed = new_vec
        .iter()
        .filter(|(k, v)| old_map.get(k) != Some(v))
        .count();
    let common_old = old_vec.iter().filter(|(k, _)| new_map.contains_key(k));
    let common_new = new_vec.iter().filter(|(k, _)| old_map.contains_key(k));
    let reordered = !common_old.map(|(k, _)| k).eq(common_new.map(|(k, _)| k));
    if removed + changed + usize::from(reordered) > crate::tunables::VERBOSE_SEQUENCE_DIFF_MAX_EDITS
    {
        writeln!(
            output,
            "  tags: {} -> {} (details omitted)",
            old_vec.len(),
            new_vec.len()
        )?;
        return Ok(());
    }

    for (k, v) in &old_vec {
        if !new_map.contains_key(k) {
            writeln!(output, "  -{}={}", Quoted(k), Quoted(v))?;
        }
    }
    for (k, v) in &new_vec {
        if !old_map.contains_key(k) {
            writeln!(output, "  +{}={}", Quoted(k), Quoted(v))?;
        }
    }
    for (k, new_v) in &new_vec {
        if let Some(old_v) = old_map.get(k)
            && old_v != new_v
        {
            writeln!(
                output,
                "  ~{}: {} -> {}",
                Quoted(k),
                Quoted(old_v),
                Quoted(new_v)
            )?;
        }
    }
    // Tag order is element content, so a reorder needs a line of its own.
    // Only keys present on both sides are compared, so a plain insertion or
    // removal is not mistaken for a reorder.
    if reordered {
        writeln!(output, "  tags: order changed")?;
    }
    Ok(())
}

/// Tag diff dispatching across DenseNode/Node tag iterator types.
fn write_tag_diff_borrowed(
    output: &mut dyn Write,
    old: &Element<'_>,
    new: &Element<'_>,
) -> Result<()> {
    match (old, new) {
        (Element::DenseNode(da), Element::DenseNode(db)) => {
            write_tag_diff_iter(output, da.tags(), db.tags())
        }
        (Element::DenseNode(da), Element::Node(nb)) => {
            write_tag_diff_iter(output, da.tags(), nb.tags())
        }
        (Element::Node(na), Element::DenseNode(db)) => {
            write_tag_diff_iter(output, na.tags(), db.tags())
        }
        (Element::Node(na), Element::Node(nb)) => write_tag_diff_iter(output, na.tags(), nb.tags()),
        _ => Ok(()),
    }
}

/// Member diff using borrowed relation references.
fn write_member_diff_borrowed(
    output: &mut dyn Write,
    old: &crate::Relation<'_>,
    new: &crate::Relation<'_>,
) -> Result<()> {
    let old_members: Vec<(crate::MemberId, &str)> = old
        .members()
        .map(|m| m.role().map(|role| (m.id, role)))
        .collect::<Result<_>>()?;
    let new_members: Vec<(crate::MemberId, &str)> = new
        .members()
        .map(|m| m.role().map(|role| (m.id, role)))
        .collect::<Result<_>>()?;

    // Members are content in order with multiplicity, so the detail is an
    // ordered edit script: a move or a dropped duplicate is a -member and/or
    // +member line, never an empty detail.
    write_seq_edit(
        output,
        "member",
        "members",
        &old_members,
        &new_members,
        |w, (id, role)| write!(w, "{} {}", MemberLabel(*id), Quoted(role)),
    )
}

/// Print the ordered edit script between two sequences: every removal as
/// `  -{item} @{old index} {value}`, then every insertion as
/// `  +{item} @{new index} {value}`, positions zero-based into the original
/// old and final new lists. A script too long or too costly to itemise
/// prints one line instead, `  {list}: N -> M, old @a..b -> new @c..d
/// replaced (details omitted)`, ranges half-open; the replacement is
/// faithful but does not claim every item in the ranges differs. Equal
/// sequences print nothing.
fn write_seq_edit<T: Eq>(
    output: &mut dyn Write,
    item: &str,
    list: &str,
    old: &[T],
    new: &[T],
    value: impl Fn(&mut dyn Write, &T) -> std::io::Result<()>,
) -> Result<()> {
    match seq::seq_diff(old, new) {
        seq::SeqEdit::Exact { removed, inserted } => {
            for i in removed {
                write!(output, "  -{item} @{i} ")?;
                value(output, &old[i])?;
                writeln!(output)?;
            }
            for i in inserted {
                write!(output, "  +{item} @{i} ")?;
                value(output, &new[i])?;
                writeln!(output)?;
            }
        }
        seq::SeqEdit::Replaced { old: o, new: n } => writeln!(
            output,
            "  {list}: {} -> {}, old @{}..{} -> new @{}..{} replaced (details omitted)",
            old.len(),
            new.len(),
            o.start,
            o.end,
            n.start,
            n.end,
        )?,
    }
    Ok(())
}

#[cfg(test)]
mod text_unit_sink_tests {
    #![allow(clippy::unwrap_used)]
    use super::*;
    use std::sync::atomic::Ordering;

    /// A unit's channel under the test's control: `room` free slots for
    /// `try_send`; a blocking `send` stands for the consumer reaching the
    /// unit, and fails when `fail_send` is set.
    #[derive(Default)]
    struct Channel {
        room: usize,
        fail_send: bool,
        sent: Vec<Vec<u8>>,
    }

    impl units::UnitOut<Vec<u8>> for Channel {
        fn send(&mut self, item: Vec<u8>) -> Result<()> {
            if self.fail_send {
                return Err(crate::error::Error::internal("test: consumer gone"));
            }
            self.sent.push(item);
            Ok(())
        }
        fn try_send(&mut self, item: Vec<u8>) -> Result<Option<Vec<u8>>> {
            if self.room == 0 {
                return Ok(Some(item));
            }
            self.room -= 1;
            self.sent.push(item);
            Ok(None)
        }
        fn abandoned(&self) -> bool {
            false
        }
    }

    #[test]
    fn keyed_tag_details_respect_line_cap() {
        let keys: Vec<String> = (0..1001).map(|i| format!("key{i}")).collect();
        let old: Vec<(&str, &str)> = keys.iter().map(|k| (k.as_str(), "old")).collect();
        let new: Vec<(&str, &str)> = keys.iter().map(|k| (k.as_str(), "new")).collect();
        let render = |a: &[(&str, &str)], b: &[(&str, &str)]| {
            let mut out = Vec::new();
            write_tag_diff_iter(&mut out, a.iter().copied(), b.iter().copied()).unwrap();
            String::from_utf8(out).unwrap()
        };
        assert_eq!(
            render(&old, &new),
            "  tags: 1001 -> 1001 (details omitted)\n"
        );
        assert_eq!(render(&[], &new), "  tags: 0 -> 1001 (details omitted)\n");
        assert_eq!(render(&old, &[]), "  tags: 1001 -> 0 (details omitted)\n");
        let at_cap = render(&old[..1000], &new[..1000]);
        assert_eq!(at_cap.lines().count(), 1000);
        assert!(!at_cap.contains("omitted"));
        let mut reversed = new[..1000].to_vec();
        reversed.reverse();
        assert_eq!(
            render(&old[..1000], &reversed),
            "  tags: 1000 -> 1000 (details omitted)\n"
        );
        // The cap is shared by all keyed change kinds, not each kind alone.
        assert_eq!(
            render(&old[..1000], &new[500..1001]),
            "  tags: 1000 -> 501 (details omitted)\n"
        );
        // A large unchanged list needs no omission line.
        assert_eq!(render(&old, &old), "");
    }

    fn options() -> DiffOptions {
        DiffOptions {
            suppress_common: false,
            verbose: false,
            compare: CompareOptions {
                parallelism: crate::Parallelism::from_jobs(1),
                ..CompareOptions::default()
            },
        }
    }

    fn piece(byte: u8) -> Vec<u8> {
        vec![byte; 4]
    }

    /// Pieces refused by a full channel are held, charged, and sent oldest
    /// first, ahead of the piece that finds the channel open again.
    #[test]
    fn held_pieces_go_out_in_order_and_release_their_charge() {
        let overflow = TextOverflow::new(1 << 20);
        let mut s = TextPieces::new(4, &overflow);
        let mut ch = Channel::default();
        for b in 0..3 {
            s.emit(piece(b), &mut ch).unwrap();
        }
        assert!(ch.sent.is_empty());
        assert_eq!(overflow.used.load(Ordering::Relaxed), 12);
        ch.room = 2;
        s.emit(piece(3), &mut ch).unwrap();
        // Two held pieces fit; the third and the new one stay held, in order.
        assert_eq!(ch.sent, vec![piece(0), piece(1)]);
        ch.room = 10;
        s.emit(piece(4), &mut ch).unwrap();
        assert_eq!(ch.sent, (0..5).map(piece).collect::<Vec<_>>());
        assert_eq!(overflow.used.load(Ordering::Relaxed), 0);
        assert_eq!(overflow.peak.load(Ordering::Relaxed), 12);
    }

    /// A spent allowance makes the unit block: every held piece first, then
    /// the new one, and nothing stays charged.
    #[test]
    fn a_spent_allowance_blocks_after_the_held_pieces() {
        let overflow = TextOverflow::new(6);
        let mut s = TextPieces::new(4, &overflow);
        let mut ch = Channel::default();
        s.emit(piece(0), &mut ch).unwrap();
        assert_eq!(overflow.used.load(Ordering::Relaxed), 4);
        s.emit(piece(1), &mut ch).unwrap();
        assert_eq!(ch.sent, vec![piece(0), piece(1)]);
        assert_eq!(overflow.used.load(Ordering::Relaxed), 0);
    }

    /// A failed send and a sink dropped with pieces still held both give
    /// every charge back.
    #[test]
    fn failures_release_every_charge() {
        let overflow = TextOverflow::new(8);
        let mut s = TextPieces::new(4, &overflow);
        let mut ch = Channel::default();
        s.emit(piece(0), &mut ch).unwrap();
        s.emit(piece(1), &mut ch).unwrap();
        ch.fail_send = true;
        let mut writer = TextChunkWriter {
            pieces: &mut s,
            out: &mut ch,
        };
        crate::test_support::assert_err_kind!(
            writer.write_all(&piece(2)).map_err(crate::Error::from),
            crate::ErrorKind::Internal { msg, .. } if msg == "test: consumer gone",
        );
        drop(s);
        assert_eq!(overflow.used.load(Ordering::Relaxed), 0);

        let mut s = TextPieces::new(4, &overflow);
        let mut ch = Channel::default();
        s.emit(piece(0), &mut ch).unwrap();
        drop(s);
        assert_eq!(overflow.used.load(Ordering::Relaxed), 0);
    }

    #[test]
    fn writes_span_chunks_and_the_tail_follows_held_pieces() {
        let (options, overflow) = (options(), TextOverflow::new(8));
        let mut ch = Channel::default();
        let mut pieces = TextPieces::new(4, &overflow);
        let mut writer = TextChunkWriter {
            pieces: &mut pieces,
            out: &mut ch,
        };
        writer.write_all(b"a").unwrap();
        let first = writer.pieces.pending.as_ptr();
        writer.write_all(b"bcdefghij").unwrap();
        assert_eq!(pieces.held[0].chunk.as_ptr(), first);
        assert_eq!(overflow.used.load(Ordering::Relaxed), 8);
        let sink = TextUnitSink {
            state: DiffState::new(&options),
            pieces: Some(pieces),
        };
        units::UnitSink::finish_into(sink, &mut ch).unwrap();
        assert_eq!(
            ch.sent,
            [b"abcd".to_vec(), b"efgh".to_vec(), b"ij".to_vec()]
        );
        assert_eq!(ch.sent[2].capacity(), 2);
        assert_eq!(overflow.used.load(Ordering::Relaxed), 0);
    }
}
