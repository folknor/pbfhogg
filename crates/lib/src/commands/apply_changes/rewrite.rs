//! Apply-changes entry point: build the descriptor-first streaming
//! pipeline, join scanner and workers with the drain, and surface stats.

use std::path::Path;
use std::sync::{Arc, Mutex, OnceLock, mpsc};

use rustc_hash::FxHashMap;

use crate::write::OutputBackend;
use crate::write::compression::Compression;

use crate::commands::header_overrides::HeaderOverrides;
use crate::commands::input_front::InputFront;
use crate::commands::output_header::{Bbox, OutputFacts, Replication, Ways};
use crate::commands::pbf_output::writer_from_header_bytes;
use crate::read::input::InputSource;

use super::descriptor::{DrainMessage, Route};
use super::drain::{self, DrainChannels, DrainConfig, DrainCounters, DrainLocations, LocMapHandle};
use super::failure::FailureSlot;
use super::node_locations::NodeLocationIndex;
use super::refresh::StaleProbe;
use super::scanner::{self, ScannerChannels, ScannerConfig, ScannerLocations};
use super::stats::{ApplyChangesStats, LocationStats, MergeStats};
use super::streaming::{
    self, CoordSlots, StreamingChannels, StreamingConfig, WorkerCounters, WorkerLocations,
};

use super::Result;

use crate::tunables::{
    APPLY_CHANGES_WORKERS_FALLBACK, APPLY_CHANGES_WORKERS_MIN, APPLY_CHANGES_WORKERS_RESERVED,
    CANDIDATE_CHANNEL_CAPACITY, DRAIN_CHANNEL_CAPACITY,
};

/// Keep the way locations of a base that carries them current: a setting of
/// [`ApplyChangesOptions`].
#[derive(Clone, Copy, Debug, Default)]
pub struct LocationsOnWays {
    /// Write `(0, 0)` for a node that a created or modified way references
    /// and that is in neither file or deleted by the changes, instead of failing
    /// with [`MissingNodeLocations`](crate::ErrorKind::MissingNodeLocations).
    pub ignore_missing_nodes: bool,
}

/// Options of [`apply_changes`].
///
/// The default compresses what it encodes with zlib, writes with the
/// parallel writer, reads the base through the page cache and refuses a base
/// without indexdata.
#[derive(Clone, Debug, Default)]
pub struct ApplyChangesOptions {
    /// Compression of the blobs that are encoded. A blob of the base that is
    /// copied keeps the compression it has.
    pub compression: Compression,
    /// How the output is written. `None`, the default, is the
    /// [`Parallel`](OutputBackend::Parallel) backend.
    pub backend: Option<OutputBackend>,
    /// Read the base with `O_DIRECT`, whatever the output backend. The change
    /// file is read through the page cache all the same. The call fails in a
    /// build without the `linux-direct-io` feature and where the system
    /// refuses the open; a file system can accept it and still use the page
    /// cache.
    pub direct_reads: bool,
    /// Accept a base without indexdata, at the cost of decoding every blob of
    /// it. A base with indexdata on only some of its blobs is refused all the
    /// same.
    pub allow_unindexed: bool,
    /// Header fields to write instead of the ones [`apply_changes`] works
    /// out, the replication position among them.
    pub header: HeaderOverrides,
    /// Keep the locations that the base's ways carry. `Some` requires a base
    /// that declares `LocationsOnWays` and has indexdata: where an untouched
    /// way carries a location for a node the changes move, it gets the new
    /// one, created and modified ways are written with locations, and the
    /// output declares the feature too. `None`, the default, declares no locations, and a way that is
    /// written anew carries none.
    pub locations_on_ways: Option<LocationsOnWays>,
    /// Accept changes that go back in version; the last change of an object
    /// then wins whatever its version is. Off by default, since it usually
    /// means that changes are missing or in the wrong order. Without it, a
    /// change must not have a lower version than an earlier change of the
    /// same object, and the highest version among an object's changes must
    /// not be lower than the base's. A change without a version claims none.
    pub allow_version_regression: bool,
    /// Worker threads that rewrite blobs, beside one that reads the base and
    /// one that writes. `Auto` leaves two of the host's cores to those and
    /// uses at least two workers. `Fixed(n)` also caps the jobs a large
    /// change file is parsed with.
    pub parallelism: crate::host::Parallelism,
    #[cfg(test)]
    rewrite_mode: RewriteMode,
}

/// Only Wire exists outside tests, so the worker mode carries no runtime
/// state in a production build.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) enum RewriteMode {
    #[default]
    Wire,
    #[cfg(test)]
    Builder,
    #[cfg(test)]
    WholeTable,
}

impl RewriteMode {
    pub(super) fn compacts_builder_tables(self) -> bool {
        match self {
            Self::Wire => true,
            #[cfg(test)]
            Self::Builder => true,
            #[cfg(test)]
            Self::WholeTable => false,
        }
    }
}

impl ApplyChangesOptions {
    /// Check that the options do not contradict each other.
    /// [`apply_changes`] does this first; call it yourself to refuse a
    /// request before preparing an output for it. It says nothing about the
    /// input, or about what this build and system support.
    ///
    /// # Errors
    ///
    /// [`InvalidArgument`](crate::ErrorKind::InvalidArgument) for
    /// `allow_unindexed` with `locations_on_ways`, which cannot do without
    /// the indexdata.
    pub fn validate(&self) -> Result<()> {
        // Without indexdata the scanner cannot tell node blobs from way
        // blobs, which defeats the node-to-way barrier.
        if self.allow_unindexed && self.locations_on_ways.is_some() {
            return Err(crate::Error::invalid_argument(
                "allow_unindexed has no effect with locations_on_ways, which \
                 requires an indexed base (an unindexed base would silently lose \
                 LocationsOnWays on base ways)",
            ));
        }
        Ok(())
    }
}

fn build_header_bytes(
    header: &crate::HeaderBlock,
    locations_on_ways: bool,
    overrides: &HeaderOverrides,
    host: &crate::host::Entered<'_>,
) -> Result<Vec<u8>> {
    // apply-changes requires Sort.Type_then_ID on the base PBF
    // regardless of --locations-on-ways: the upsert slicing in
    // `streaming::upsert_slice` computes per-block `osm_id_key`
    // bounds that assume canonical ordering, and
    // `rewrite_block.rs::rewrite_block` advances its `upsert_cursor`
    // using `osm_id_cmp` against the iterating element, which only
    // produces correct output if elements arrive in canonical order.
    // Previously the check only fired for --locations-on-ways; the
    // general path silently dropped creates on malformed unsorted
    // input.
    if !header.is_sorted() {
        return Err(crate::error::new_unsorted(
            "apply-changes requires a sorted base PBF (Sort.Type_then_ID). \
             All nodes must precede all ways, and elements within a kind \
             must be ordered by ID.",
        ));
    }
    // A history file holds several versions of one object, and the rewrite
    // replaces or deletes every record of a changed ID (it keys on kind and
    // ID, which is right for a snapshot's undeclared repeats): applied to a
    // history base it would overwrite every past version with the new state.
    // Applying changes to history is a different operation (a union ordered
    // by version, as osmium's history mode does) that this pipeline does not
    // implement.
    if header.has_historical_information() {
        return Err(crate::Error::invalid_data(
            "apply-changes applies changes to a snapshot, and the base PBF declares \
             HistoricalInformation: every version of a changed object would be replaced. \
             Make a snapshot first (time-filter at the point the changes start from) \
             and apply the changes to that.",
        ));
    }
    if locations_on_ways && !header.has_locations_on_ways() {
        return Err(crate::Error::invalid_data(
            "apply-changes with locations_on_ways requires the base PBF to have LocationsOnWays. \
             Run add-locations-to-ways first to bootstrap coordinates, with its \
             keep_untagged_nodes option set: later runs need the node records of \
             untagged nodes that changed ways reference.",
        ));
    }
    // Sorted by construction. Under -l every OSC way gets inline
    // coordinates, and every surviving base way keeps the ones it carries
    // (one written without coordinate arrays stays without them), refreshed
    // wherever the OSC moves a node it uses (`refresh.rs`); the prepass fields of spliced blobs are stale against the
    // changed relations and ways, so they are not declared. Without -l a
    // rewritten way blob loses its coordinates. An OSC can create or move a
    // node outside the base's bbox, so no bbox is declared. The output is
    // past the base's replication position, at one the OSC cannot name (it
    // has no sequence number, nor proof it follows the base without a gap),
    // so only the feed's base URL is kept; the caller stamps the new
    // position with `HeaderOverrides` when it knows it. osmium apply-changes
    // drops all three fields; keeping the URL keeps pyosmium-up-to-date and
    // osm2pgsql-replication on the base's feed instead of their planet
    // default when they fall back to the newest object timestamp.
    let facts = OutputFacts {
        bbox: Bbox::Drop,
        replication: Replication::FeedOnly,
        ..OutputFacts::sorted(if locations_on_ways {
            Ways::ReencodedWithLocations
        } else {
            Ways::Reencoded
        })
    };
    Ok(crate::commands::output_header::build_one(header, &facts, overrides, host)?.bytes)
}

/// What `--locations-on-ways` derives from the diff before the pipeline
/// exists: the coordinate index and the refresh probe.
struct LocationsSetup {
    mode: LocationsOnWays,
    index: NodeLocationIndex,
    probe: StaleProbe,
}

/// Split one run's `--locations-on-ways` resources into the three stages'
/// shares. The barrier channel's two ends, the coordinate slots (one per
/// worker, the drain holding clones) and the map handle are created here
/// together, so no stage can hold part of the mode without the rest. The
/// caller moves each share into its stage before any thread starts and keeps
/// none of them: the scanner's boundary sender and the drain's barrier sender
/// signal by dropping with their stage.
fn wire_locations(
    setup: LocationsSetup,
    worker_count: usize,
    drain_tx: &super::descriptor::DrainTx,
) -> (ScannerLocations, WorkerLocations, DrainLocations) {
    let LocationsSetup { mode, index, probe } = setup;
    let (barrier_tx, barrier_rx) = mpsc::sync_channel::<()>(1);
    let coord_slots: CoordSlots = (0..worker_count)
        .map(|_| Arc::new(Mutex::new(FxHashMap::default())))
        .collect();
    let loc_map: LocMapHandle = Arc::new(OnceLock::new());
    let scanner = ScannerLocations {
        refresh_ways: probe.has_upserts(),
        requested: index.requested,
        barrier_rx,
        boundary_tx: Arc::clone(drain_tx),
    };
    let drain = DrainLocations {
        coord_slots: coord_slots.iter().map(Arc::clone).collect(),
        seeded: index.locations,
        barrier_tx,
        loc_map_out: Arc::clone(&loc_map),
        nodes_needed: index.total_referenced,
        ignore_missing_nodes: mode.ignore_missing_nodes,
    };
    let workers = WorkerLocations {
        coord_slots,
        loc_map,
        needed: Arc::new(index.needed_set),
        probe: Arc::new(probe),
    };
    (scanner, workers, drain)
}

/// Apply a change file to a PBF and write the updated PBF.
///
/// `base` is a snapshot: sorted by type then ID, declaring that order, and
/// with one state per object. `changes` is one OSC file, plain or gzipped.
/// For every object the changes name, the last change decides: a create or
/// modify replaces whatever the base holds under that ID, or adds it, and a
/// delete removes it. A create or modify marked `visible="false"` is the
/// object's deleted state and removes it as well. The output is sorted and
/// has indexdata.
///
/// Which blobs of the base the changes reach is decided by their indexdata,
/// and most others are copied without being decoded, so a base with false
/// indexdata can have a change missed. The changes are held in memory for the whole run.
/// To apply several files, put them together with
/// [`merge_changes`](crate::changes::merge_changes) or
/// [`simplify_changes`](crate::changes::simplify_changes) first.
///
/// The output header keeps the base's replication URL and drops its
/// replication timestamp, sequence number and bounding box, none of which
/// hold for the result. Set the new replication position through
/// [`ApplyChangesOptions::header`].
///
/// The base is read in several passes, and pinned for the run: see
/// [`InputSource::pin`](crate::read::input::InputSource::pin).
///
/// # Errors
///
/// Besides the [errors every operation shares](crate::changes#errors), by
/// [`ErrorKind`](crate::ErrorKind):
///
/// - [`Unsorted`](crate::ErrorKind::Unsorted): the base does not declare the
///   order, or was found not to hold it.
/// - [`MissingIndexdata`](crate::ErrorKind::MissingIndexdata): the base has
///   no indexdata and
///   [`allow_unindexed`](ApplyChangesOptions::allow_unindexed) is off, or
///   only some of its blobs have it.
/// - [`IndexdataMismatch`](crate::ErrorKind::IndexdataMismatch): a decoded
///   blob is not what its indexdata claims.
/// - [`VersionRegression`](crate::ErrorKind::VersionRegression): changes go
///   back in version, against each other or against the base, and
///   [`allow_version_regression`](ApplyChangesOptions::allow_version_regression)
///   is off.
/// - [`MissingNodeLocations`](crate::ErrorKind::MissingNodeLocations): under
///   [`locations_on_ways`](ApplyChangesOptions::locations_on_ways), created
///   or modified ways reference nodes that are in neither file or that the
///   changes delete.
/// - [`InvalidData`](crate::ErrorKind::InvalidData): the changes are
///   malformed, the base is a history file, or a blob without indexdata
///   mixes kinds of element. Under `locations_on_ways` also: the base does
///   not declare `LocationsOnWays`, or a node that a changed way needs lies
///   outside the world or is in the base at two locations.
/// - [`InvalidArgument`](crate::ErrorKind::InvalidArgument): the output is
///   the base, the base is not a regular file, the options fail
///   [`validate`](ApplyChangesOptions::validate), or this build lacks the
///   feature that the output backend needs.
/// - [`BlobTooLarge`](crate::ErrorKind::BlobTooLarge): an element, or the
///   header with the fields set through
///   [`header`](ApplyChangesOptions::header), does not fit a PBF blob on its
///   own.
///
/// # Example
///
/// Bring an extract up to date and record the new replication position.
/// [`Host`](crate::host::Host#example) shows how to build `host`.
///
/// ```rust,no_run
/// use std::path::Path;
///
/// use pbfhogg::changes::{ApplyChangesOptions, apply_changes};
/// use pbfhogg::{FieldOverride, HeaderOverrides, Output, Overwrite};
///
/// # fn run(host: &pbfhogg::host::Host) -> pbfhogg::Result<()> {
/// let output = Output::new(
///     Path::new("today.osm.pbf"),
///     Overwrite::Refuse,
///     &host.diagnostics,
/// )?;
/// let options = ApplyChangesOptions {
///     header: HeaderOverrides {
///         replication_sequence_number: FieldOverride::Set(4_920),
///         ..HeaderOverrides::default()
///     },
///     ..ApplyChangesOptions::default()
/// };
/// let stats = apply_changes(
///     Path::new("yesterday.osm.pbf"),
///     Path::new("4920.osc.gz"),
///     output,
///     &options,
///     host,
/// )?;
/// println!("{} elements, {} deleted", stats.total_elements(), stats.deleted);
/// # Ok(())
/// # }
/// ```
pub fn apply_changes<'a>(
    base: impl Into<InputSource<'a>>,
    changes: &Path,
    output: impl crate::output::BindOutput,
    options: &ApplyChangesOptions,
    host: &crate::host::Host,
) -> Result<ApplyChangesStats> {
    let host = &host.enter()?;
    let output = crate::output::bind_unissued(output, &host.invocation)?;
    host.invocation.check()?;
    let result = apply_changes_to(base, changes, &output, options, host)?;
    output.publish()?;
    Ok(result)
}

/// [`apply_changes`] writing to a borrowed output it does not publish.
///
/// Descriptor-first streaming pipeline: scanner walks blob headers via
/// `HeaderWalker` and emits `DrainItem::CopyRange` (splice fast-path)
/// or `ScannedBlob::Candidate` (overlap candidates, routed to workers).
/// Workers pread bodies, decompress, precise-check, and either rewrite
/// inline (`DrainItem::Rewritten`) or convert false positives to
/// `DrainItem::CopyRange`. The drain reorders the unified stream by seq
/// and writes the output PBF, coalescing contiguous `copy_file_range`
/// runs.
///
/// Under `locations_on_ways`, workers extract node coords during the
/// node phase into per-worker `Arc<Mutex<FxHashMap>>` slots; the drain
/// merges them at the node-to-way barrier and publishes the
/// `Arc<FxHashMap>` for way-phase workers via `LocMapHandle`. Missing nodes
/// are refused there, before any way is written.
#[allow(
    clippy::too_many_lines,
    clippy::cognitive_complexity,
    clippy::cast_precision_loss
)]
#[cfg_attr(feature = "hotpath", hotpath::measure)]
pub(crate) fn apply_changes_to<'a>(
    base_pbf: impl Into<InputSource<'a>>,
    osc_file: &Path,
    output_pbf: &crate::output::BoundOutput,
    opts: &ApplyChangesOptions,
    host: &crate::host::Entered<'_>,
) -> Result<ApplyChangesStats> {
    // Option refusals first: none of them needs the input.
    opts.validate()?;
    let base_source: InputSource<'_> = base_pbf.into();
    let base_pbf = base_source.path();

    // `apply_changes` is public library API, so direct callers need the same refusal
    // as CLI callers. Writing goes to a staging file, so the base is never
    // truncated, but publication would replace the base the run read from.
    // Identity is the destination's, never the staging file's. A
    // not-yet-created output cannot be the base, so the CLI's extra
    // planned-path check is not needed here.
    if crate::path_guard::same_file(base_pbf, output_pbf.destination())? {
        return Err(crate::Error::invalid_argument(format!(
            "apply-changes output '{}' aliases base input '{}'",
            output_pbf.destination().display(),
            base_pbf.display()
        )));
    }

    let &ApplyChangesOptions {
        compression,
        backend,
        direct_reads: direct_io,
        allow_unindexed,
        header: ref overrides,
        locations_on_ways: locations,
        parallelism,
        allow_version_regression,
        #[cfg(test)]
        rewrite_mode,
    } = opts;
    #[cfg(not(test))]
    let rewrite_mode = RewriteMode::Wire;
    // The header and the stats read the mode as this flag; the stages get
    // their shares of it from `wire_locations`.
    let locations_on_ways = locations.is_some();
    // `validate` refused `allow_unindexed` with `locations_on_ways`: there the
    // scanner tags every unindexed blob as a placeholder `Node` (its real
    // kind is not known until decompress), which defeats the node-to-way
    // barrier that gates the worker pool until the node-coord loc_map is
    // published. So with `-l` an unindexed base is always refused here.
    //
    // The base is read through several open file descriptions (the front
    // read here, the splice source, the scanner's header walker and the
    // worker pool's), and each is derived from this one pin, so a file
    // renamed over the base mid-run cannot be read partly from each: where
    // `/proc/self/fd` reopens the pin every open reaches the pinned file,
    // otherwise on Unix a replaced base fails the run (`PinnedInput` says
    // what it does off Unix). Taken before any other open of it.
    let base = base_source.pin(host)?;

    // One open answers both the indexdata question and the header, in that
    // order, so a forced run's Note and the missing-indexdata refusal still
    // precede a header decode failure. `merge_header_read_ms` therefore
    // times the whole front read: the open, the header frame, the probe to
    // the first data blob's header (one pread) and the decode, not the header
    // alone. The wider span is deliberate: the front read is one step that
    // answers both the indexdata question and the header, so timing the
    // header alone would time a fragment of it. Values recorded before
    // `a3f1a1bc` exclude the probe and are not comparable with later ones.
    let header_start = crate::counters::Stopwatch::start();
    let mut front = InputFront::open(&base, direct_io, host)?;
    front.require_indexdata(
        allow_unindexed,
        "base PBF has no blob-level indexdata. Without indexdata, every blob must be \
         decompressed to classify elements (significantly slower).",
        host,
    )?;

    // The base header's refusals (unsorted base, history base, `-l` without
    // LocationsOnWays) come before the OSC is parsed: the header read
    // happens either way, so ordering it first costs nothing and keeps a
    // multi-minute OSC parse from preceding a refusal it cannot change.
    let header_bytes = build_header_bytes(front.header()?, locations_on_ways, overrides, host)
        .map_err(|e| e.locate(crate::error::Location::in_file(base_pbf)))?;
    drop(front);
    let header_read_ms = header_start.elapsed_ms();

    host.invocation.marker("APPLY_OSC_INGEST_START");
    let osc_start = crate::counters::Stopwatch::start();
    crate::host::diag!(
        host.diagnostics,
        Progress,
        "apply_changes.parse_osc",
        "Parsing OSC diff: {}",
        osc_file.display()
    );
    let overlay = {
        let mut overlay = crate::osc::CompactDiffOverlay::new();
        overlay.allow_version_regression(allow_version_regression);
        // The shared parser also emits merge_changes_decompress_ns once per
        // file: input-reader time (file reads, plus decompression for gzip),
        // not the full parse wall measured by osc_start here. Its owner,
        // TimedRead in osc/xml_parse.rs, documents the attribution.
        // The output is a snapshot, so a `visible="false"` create or modify
        // is the object's deleted state: it is recorded as a versioned delete
        // (`HiddenUpserts::AsDelete` says why).
        // Daily-sized OSCs use the serial parser. A large regular file,
        // such as a merged backlog, is framed for the host's executor and
        // replayed into the same overlay in source order. Ingest completes
        // before the PBF rewrite pipeline starts.
        crate::osc::xml_parse::parse_apply_osc_path(osc_file, &mut overlay, host, parallelism)?;
        overlay
    };
    let osc_parse_ms = osc_start.elapsed_ms();

    // The pipeline reads the diff only in ID order and parses nothing more,
    // so the parse-time hash indexes, deleted sets, version floors and
    // interner lookup go here; `SortedDiff` (osc/sorted.rs) is the sorted
    // view every stage reads. `merge_diffranges_ms` keeps its name for the
    // sort.
    let diffranges_start = crate::counters::Stopwatch::start();
    let diff = Arc::new(overlay.into_sorted());
    let diffranges_ms = diffranges_start.elapsed_ms();
    host.invocation.marker("APPLY_OSC_INGEST_END");
    let diff_heap_bytes = diff.heap_bytes() as u64;
    {
        use crate::ElementKind::{Node, Relation, Way};
        crate::host::diag!(
            host.diagnostics,
            Progress,
            "apply_changes.diff_counts",
            "Diff: {} nodes, {} ways, {} relations ({} del nodes, {} del ways, {} del rels)",
            diff.upserts(Node).len(),
            diff.upserts(Way).len(),
            diff.upserts(Relation).len(),
            diff.deleted(Node).len(),
            diff.deleted(Way).len(),
            diff.deleted(Relation).len(),
        );
    }
    host.invocation
        .counter("merge_diff_arena_len_bytes", diff.arena_len_bytes());

    // --locations-on-ways setup. The descriptor-first pipeline fuses
    // prefill into the worker pool, so we no longer call
    // `prefill_from_base` here. Build_from_diff still produces the
    // OSC-pre-seeded coords (`locations`) and the still-needed-from-base
    // ID set (`needed_set`).
    let loc_setup = locations.map(|mode| {
        let index = NodeLocationIndex::build_from_diff(&diff);
        // Counted separately from the two maps: a referenced node the diff
        // deletes is in neither, and must still count as needed so that it
        // shows up as missing.
        let total_needed = index.total_referenced;
        let seeded = index.locations.len();
        let still_needed = index.needed_set.len();
        crate::host::diag!(
            host.diagnostics,
            Progress,
            "apply_changes.low_needed",
            "  locations on ways: {total_needed} node IDs needed, {seeded} from diff, {still_needed} from base"
        );
        // The refresh probe for surviving base ways (`refresh.rs`): every
        // node the OSC upserts or deletes, a filter over the diff's sorted
        // node lists, kept apart from the coordinate map published at the
        // barrier, whose size `loc_missing` is computed from.
        let probe = StaleProbe::from_diff(&diff);
        let probe_bytes = probe.heap_bytes();
        host.invocation
            .counter("merge_loc_refresh_probe_bytes", probe_bytes);
        #[allow(clippy::cast_precision_loss)]
        let probe_mb = probe_bytes as f64 / (1024.0 * 1024.0);
        crate::host::diag!(
            host.diagnostics,
            Progress,
            "apply_changes.refresh_probe",
            "  inline location refresh probe: {probe_mb:.1} MB"
        );
        LocationsSetup {
            mode,
            index,
            probe,
        }
    });
    let loc_stats_pre = loc_setup.as_ref().map_or((0, 0, 0), |s| {
        (
            s.index.total_referenced,
            s.index.locations.len() as u64,
            s.index.needed_set.len() as u64,
        )
    });

    let writer_setup_start = crate::counters::Stopwatch::start();
    // Apply-changes' output pass is writer-bound at default compression, so
    // a backend left open is the parallel writer.
    let backend = backend.unwrap_or(OutputBackend::Parallel);
    let mut writer =
        writer_from_header_bytes(output_pbf, compression, &header_bytes, backend, host)?;
    let writer_setup_ms = writer_setup_start.elapsed_ms();

    // copy_file_range input setup, opened only on the splice route (the
    // drain is its one reader; the `Direct` backend takes no CopyRange).
    // The handle is shared rather than borrowed: `write_raw_copy` queues the
    // splice into the writer thread, so the input has to stay open past the
    // point this function returns from the call.
    //
    // The base is opened again by the scanner's header walker
    // (`FADV_RANDOM`) and once for the whole worker pool (plain preads of
    // candidate bodies), besides this plain splice source; under direct
    // reads all three are `O_DIRECT` instead, with no advice. Separate open
    // file descriptions are kept here, so the walker's RANDOM advice and
    // each reader's readahead state stay off the others' reads. Whether the
    // pool would read as fast under RANDOM is unmeasured here: altw
    // external's per-blob dispatched stage 4 is indifferent to it, its
    // run-reading stage 2 is three times slower under it
    // (`InputSource::open_random_access`). All of them derive from `base`,
    // so they are descriptions of one file.
    let splice = backend.supports_copy_range();
    // Test-only: exercise the owned route on any backend.
    #[cfg(pbfhogg_test_hooks)]
    let splice = splice
        && !host
            .invocation
            .faults()
            .apply_changes_force_owned_route
            .load(std::sync::atomic::Ordering::Relaxed);
    // Under direct reads the splice source is `O_DIRECT` too: the range copy
    // reads a direct input in aligned spans and never hands it to
    // `copy_file_range` (`crate::write::copy_range`, and the io_uring
    // writer's aligned CopyRange read), so a copied range is a direct read.
    let splice_source = if splice {
        Some(crate::read::input::InputFile::for_reads(
            &base,
            direct_io,
            &host.invocation,
        )?)
    } else {
        None
    };

    // Worker count: a fixed parallelism if supplied, one included, else the
    // default `nproc - 2` heuristic (leaves two cores for the scanner and
    // drain threads; its minimum of two is a sizing choice, separate from
    // what an explicit count may be).
    //
    // A single worker is safe through the barrier and its shutdown: worker
    // panics are caught and published to FailureSlot, which sends a wake
    // message to the drain. The drain checks the slot after receiving, drops
    // its receiver and barrier sender, and merge joins both producers.
    // A failed worker's pool leaves its
    // scope and drops the candidate receiver, releasing a scanner blocked in
    // send. Barrier progress rests on the scanner's boundary message, the
    // drain's barrier check after each receive, and workers flushing coord
    // slots before sending node outputs, none of which needs a second
    // worker. `crates/lib/tests/fault_apply_changes.rs` runs a late boundary, empty,
    // node-only and way-only inputs, and failures while dispatch or the
    // barrier wait is blocked, on both routes, at one worker and more.
    let worker_count = parallelism.resolve(|| {
        crate::host::sized_workers(
            &*host.resources,
            APPLY_CHANGES_WORKERS_RESERVED,
            APPLY_CHANGES_WORKERS_MIN,
            APPLY_CHANGES_WORKERS_FALLBACK,
        )
    });
    host.invocation.counter("merge_worker_count", worker_count);

    // Channels.
    let (drain_tx, drain_rx) = mpsc::sync_channel::<DrainMessage>(DRAIN_CHANNEL_CAPACITY);
    // Owned behind one `Arc`, so the drain's wake can hold it weakly.
    let drain_tx: super::descriptor::DrainTx = Arc::new(drain_tx);
    let wake = super::descriptor::DrainWake::new(&drain_tx);
    let (candidate_tx, candidate_rx) =
        mpsc::sync_channel::<super::descriptor::ScannedBlob>(CANDIDATE_CHANNEL_CAPACITY);
    // Sequence admission: bounds seqs reserved and not yet processed, the
    // reorder map included. The drain owns the only token sender.
    let (window_admit, window_return) =
        super::window::seq_window(crate::tunables::APPLY_CHANGES_SEQ_WINDOW);
    // One decision, three views of it: the scanner holds a passthrough drain
    // sender only on the splice route (its node-boundary sender under
    // `--locations-on-ways`, below, is separate), the workers learn which route false positives
    // take, and the drain gets the input file to splice from. Only clone the
    // sender for the scanner if we're going to use it: otherwise the unused
    // clone keeps `drain_rx` alive past worker exit and the drain thread
    // deadlocks waiting for a sender that will never drop until this function
    // returns - which only happens after the drain joins.
    let (scanner_route, worker_route, drain_route) = match splice_source {
        Some(input_file) => (
            Route::Splice(Arc::clone(&drain_tx)),
            Route::Splice(()),
            Route::Splice(input_file),
        ),
        None => (Route::Owned, Route::Owned, Route::Owned),
    };

    // --locations-on-ways: each stage's share, built together and moved into
    // the stage configs below, so nothing here keeps a channel end alive.
    let (scanner_locations, worker_locations, drain_locations) = match loc_setup {
        Some(setup) => {
            let (scanner, workers, drain) = wire_locations(setup, worker_count, &drain_tx);
            (Some(scanner), Some(workers), Some(drain))
        }
        None => (None, None, None),
    };

    let worker_counters = Arc::new(WorkerCounters::new());
    let drain_counters = Arc::new(DrainCounters::new());
    let failure = Arc::new(FailureSlot::new(wake.clone()));
    // Opened by the worker pool once every worker exists; the scanner's
    // buffered walk starts its header helpers then, never before.
    let helpers = Arc::new(crate::read::header_walker::Admission::default());

    let scanner_cfg = ScannerConfig {
        base: &base,
        direct_reads: direct_io,
        diff: &diff,
        locations: scanner_locations,
        channels: ScannerChannels {
            candidate_tx,
            route: scanner_route,
        },
        window: window_admit,
        helpers: Arc::clone(&helpers),
    };

    let streaming_cfg = StreamingConfig {
        base: base.clone(),
        direct_reads: direct_io,
        diff: Arc::clone(&diff),
        worker_count,
        locations: worker_locations,
        compression,
        route: worker_route,
        failure: Arc::clone(&failure),
        cancel: host.invocation.permit(),
        rewrite_mode,
        helpers,
    };
    let streaming_channels = StreamingChannels {
        candidate_rx,
        drain_tx,
    };

    let drain_cfg = DrainConfig {
        diff: &diff,
        // A single worker comes only from an explicit `-j 1` (the automatic
        // sizing starts at two), which runs sequentially: its create runs
        // are encoded on the drain thread too.
        create_executor: (worker_count > 1).then_some(&host.executor),
        compression,
        route: drain_route,
        failure: Arc::clone(&failure),
    };
    let drain_channels = DrainChannels {
        drain_rx,
        window: window_return,
    };

    host.invocation.marker("MERGE_LOOP_START");
    let pipeline_start = crate::counters::Stopwatch::start();

    // Drain runs in the caller's thread because it owns
    // `&mut writer`. Scanner and worker pool run in scoped threads.
    //
    // Producers publish failures before releasing their last drain sender.
    // A drain error drops its receiver and barrier sender before we join,
    // unblocking scanner dispatch, barrier waits and worker sends. Join both
    // threads on every path so an implicit scope join cannot discard a cause.
    // A cancellation ends the drain's blocked receive (`DrainWake`); held
    // until the drain has returned.
    let cancel_wake = host.invocation.on_cancel(move || wake.wake());
    let scanner_failure = Arc::clone(&failure);
    let scanner_sender_guard = Arc::clone(&streaming_channels.drain_tx);
    // A refused spawn returns at once. The drain has not run, and this
    // closure owns its channels and location state, so the return drops the
    // candidate and drain receivers, the sequence-credit sender and the
    // barrier sender: a born scanner leaves its send or credit wait, and the
    // scope joins it. Nothing else can have failed yet that outranks the
    // refusal (a scanner failure is published, not returned).
    let stats = crate::threads::scope(&host.invocation, |scope| -> Result<MergeStats> {
        let scanner_handle = scope
            .spawn(move || {
                let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                    scanner::run_scanner(scanner_cfg, host)
                }));
                match result {
                    Ok(Ok(_)) => {}
                    Ok(Err(e)) => scanner_failure.publish(e),
                    Err(payload) => scanner_failure.publish_panic("scanner", payload),
                }
                // Keep the channel connected until publication, even though
                // run_scanner has already dropped its own channels on return.
                drop(scanner_sender_guard);
            })
            .map_err(|e| crate::Error::from(e).context("spawn apply-changes scanner"))?;
        let workers_counters_inner = Arc::clone(&worker_counters);
        let workers_handle = scope
            .spawn(move || {
                streaming::run_workers(streaming_cfg, streaming_channels, &workers_counters_inner);
            })
            .map_err(|e| crate::Error::from(e).context("spawn apply-changes worker pool"))?;

        let drain_stats = drain::run_drain(
            drain_cfg,
            drain_channels,
            drain_locations,
            &mut writer,
            &drain_counters,
        );
        // Test-only: the drain has returned, so its config, channels and
        // locations state, the barrier sender included, are dropped by now.
        #[cfg(pbfhogg_test_hooks)]
        host.invocation.faults().on_apply_changes_drain_returned();

        drop(cancel_wake);
        let scanner_join = scanner_handle.join();
        let workers_join = workers_handle.join();
        if let Err(payload) = scanner_join {
            failure.publish_panic("scanner", payload);
        }
        if let Err(payload) = workers_join {
            failure.publish_panic("worker pool", payload);
        }
        // The drain checks producer failures before reporting a seq gap.
        // Keep its error: a later scanner send failure can be a consequence
        // of the drain dropping its receiver after an output write failed.
        let stats = drain_stats?;
        if let Some(e) = failure.take() {
            return Err(e);
        }
        Ok(stats)
    })?;

    let pipeline_ms = pipeline_start.elapsed_ms();
    host.invocation.marker("MERGE_LOOP_END");

    let load = |c: &std::sync::atomic::AtomicU64| c.load(std::sync::atomic::Ordering::Relaxed);
    let locations = locations_on_ways.then(|| {
        let (nodes_needed, nodes_from_diff, _) = loc_stats_pre;
        // Resolution is counted from the merged map's UNIQUE KEYS, never
        // from the worker tuple counter. `coord_pairs_extracted` increments
        // once per extracted tuple, including when `local_coords.insert`
        // replaces an id already seen - so a base PBF carrying two records
        // for one required node would inflate the count and let it cover a
        // genuinely absent id, silently reinstating the (0,0) fallback that
        // the drain's barrier refusal exists to refuse. Reaching here with a
        // nonzero `nodes_missing` means `ignore_missing_nodes` let it through.
        let resolved = load(&drain_counters.barrier_loc_map_size);
        LocationStats {
            nodes_needed,
            nodes_from_diff,
            nodes_from_base: resolved.saturating_sub(nodes_from_diff),
            nodes_missing: nodes_needed.saturating_sub(resolved),
            node_blobs_scanned: load(&worker_counters.loc_node_blobs_scanned),
            refresh_blobs_scanned: load(&worker_counters.loc_refresh_blobs_scanned),
            refresh_only_blobs: load(&worker_counters.loc_refresh_only_blobs),
            refreshed_ways: load(&worker_counters.loc_refreshed_ways),
            refreshed_refs: load(&worker_counters.loc_refreshed_refs),
            deleted_node_refs: load(&worker_counters.loc_deleted_node_refs),
        }
    });
    let final_stats = ApplyChangesStats::new(stats, diff_heap_bytes, locations);

    // No summary here: the caller renders the returned stats, as for every
    // other command. Writing it here too printed it twice on the CLI.

    // Surface phase counters that callers expect from the legacy shape.
    host.invocation.counter("merge_osc_parse_ms", osc_parse_ms);
    host.invocation
        .counter("merge_diffranges_ms", diffranges_ms);
    host.invocation
        .counter("merge_header_read_ms", header_read_ms);
    host.invocation
        .counter("merge_writer_setup_ms", writer_setup_ms);
    host.invocation.counter("merge_pipeline_ms", pipeline_ms);

    host.invocation
        .counter("merge_blobs_passthrough", final_stats.blobs_passthrough);
    host.invocation
        .counter("merge_blobs_rewritten", final_stats.blobs_rewritten);
    host.invocation
        .counter("merge_blobs_index_hit", final_stats.blobs_index_hit);
    host.invocation
        .counter("merge_total_elements", final_stats.total_elements());
    host.invocation
        .counter("merge_deleted", final_stats.deleted);
    host.invocation
        .counter("merge_diff_nodes", final_stats.diff_nodes);
    host.invocation
        .counter("merge_diff_ways", final_stats.diff_ways);
    host.invocation
        .counter("merge_diff_relations", final_stats.diff_relations);
    host.invocation
        .counter("merge_bytes_passthrough", final_stats.bytes_passthrough);
    host.invocation
        .counter("merge_bytes_rewritten", final_stats.bytes_rewritten);
    host.invocation
        .counter("merge_frames_created", final_stats.frames_created);
    host.invocation
        .counter("merge_bytes_created", final_stats.bytes_created);
    host.invocation
        .counter("merge_diff_heap_bytes", final_stats.diff_heap_bytes);
    if let Some(loc) = &final_stats.locations {
        for (name, value) in [
            ("merge_loc_needed", loc.nodes_needed),
            ("merge_loc_from_diff", loc.nodes_from_diff),
            ("merge_loc_from_base", loc.nodes_from_base),
            ("merge_loc_missing", loc.nodes_missing),
            ("merge_loc_node_blobs_scanned", loc.node_blobs_scanned),
            ("merge_loc_refresh_blobs_scanned", loc.refresh_blobs_scanned),
            ("merge_loc_refresh_only_blobs", loc.refresh_only_blobs),
            ("merge_loc_refreshed_ways", loc.refreshed_ways),
            ("merge_loc_refreshed_refs", loc.refreshed_refs),
            ("merge_loc_deleted_node_refs", loc.deleted_node_refs),
        ] {
            host.invocation.counter(name, value);
        }
    }

    Ok(final_stats)
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use std::path::PathBuf;

    use super::*;
    use crate::ElementKind::{Node, Relation, Way};
    use crate::block_builder::{DEFAULT_ELEMENT_CAP, HeaderBuilder};
    use crate::read::header_walker::HeaderWalker;
    use crate::writer::{Compression, PbfWriter};
    use crate::{BlobDecode, BlobReader, Element, ElementKind};
    use protohoggr::{encode_bytes_field, encode_bytes_field_always, encode_varint};

    const UNUSED: &str = "source-only unused slot";

    fn varint_field(out: &mut Vec<u8>, field: u32, value: u64) {
        protohoggr::encode_tag(out, field, protohoggr::WIRE_VARINT);
        encode_varint(out, value);
    }

    fn source_payload(
        kind: ElementKind,
        first: u64,
        count: usize,
        default_framing: bool,
    ) -> Vec<u8> {
        let mut table = Vec::new();
        for s in ["", "name", "name", "author", "author", "outer", "", UNUSED] {
            encode_bytes_field_always(&mut table, 1, s.as_bytes());
        }
        for i in 0..32 {
            let value = format!("value-{i}-{}", "x".repeat(512));
            encode_bytes_field_always(&mut table, 1, value.as_bytes());
        }
        let mut payload = Vec::new();
        encode_bytes_field(&mut payload, 1, &table);
        if !default_framing {
            varint_field(&mut payload, 17, 50); // coordinate granularity
            varint_field(&mut payload, 18, 100); // date granularity
        }
        let key_and_val = |i: usize| {
            let band = if i < DEFAULT_ELEMENT_CAP.get() { 0 } else { 16 };
            [
                1 + u8::from(i % 2 != 0),
                8 + band + u8::try_from(i % 16).unwrap(),
            ]
        };
        let mut group = Vec::new();
        if kind == Node {
            let mut ids = Vec::new();
            encode_varint(&mut ids, first * 2); // zigzag for positive first ID
            ids.extend(std::iter::repeat_n(4, count - 1)); // subsequent ID deltas are 2
            let mut tags = Vec::new();
            for i in 0..count {
                tags.extend_from_slice(&key_and_val(i));
                tags.push(0);
            }
            let mut dense = Vec::new();
            encode_bytes_field(&mut dense, 1, &ids);
            // The optional timestamp and user columns name the same
            // partial metadata on every dense node in this source group.
            let mut dense_info = Vec::new();
            let mut deltas = vec![0; count];
            deltas[0] = 30; // zigzag: 15 units of 100 ms
            encode_bytes_field(&mut dense_info, 2, &deltas);
            deltas[0] = 8; // zigzag: author at slot 4
            encode_bytes_field(&mut dense_info, 5, &deltas);
            encode_bytes_field(&mut dense, 5, &dense_info);
            encode_bytes_field(&mut dense, 8, &vec![4; count]);
            encode_bytes_field(&mut dense, 9, &vec![4; count]);
            encode_bytes_field(&mut dense, 10, &tags);
            encode_bytes_field(&mut group, 2, &dense);
            encode_bytes_field(&mut payload, 2, &group);
            group.clear();

            // Partial Info and an explicit empty tag key at slot zero.
            let mut node = Vec::new();
            varint_field(&mut node, 1, (first + 2 * count as u64) * 2);
            encode_bytes_field(&mut node, 2, &[0]);
            encode_bytes_field(&mut node, 3, &[6]);
            encode_bytes_field(&mut node, 4, &[0x10, 15, 0x28, 4]);
            varint_field(&mut node, 8, 8);
            varint_field(&mut node, 9, 10);
            encode_bytes_field(&mut group, 1, &node);
        } else {
            let mut message = Vec::new();
            for i in 0..count {
                message.clear();
                varint_field(&mut message, 1, first + i as u64);
                let [key, value] = key_and_val(i);
                encode_bytes_field(&mut message, 2, &[key]);
                encode_bytes_field(&mut message, 3, &[value]);
                encode_bytes_field(&mut message, 4, &[0x10, 25, 0x28, 4]);
                if kind == Way {
                    // The first way references moved node 2 twice. Others
                    // keep their references and coordinates throughout.
                    let refs = if i == 0 { [4, 0, 4] } else { [8, 0, 0] };
                    encode_bytes_field(&mut message, 8, &refs);
                    encode_bytes_field(&mut message, 9, &[4, 0, 0]);
                    encode_bytes_field(&mut message, 10, &[4, 0, 0]);
                    encode_bytes_field(&mut message, 20, &[1]);
                    encode_bytes_field(&mut group, 3, &message);
                } else {
                    encode_bytes_field(&mut message, 8, &[5, 6]);
                    encode_bytes_field(&mut message, 9, &[2, 0]);
                    encode_bytes_field(&mut message, 10, &[1, 1]);
                    encode_bytes_field(&mut group, 4, &message);
                }
            }
        }
        encode_bytes_field(&mut payload, 2, &group);
        payload
    }

    fn run_merge(
        base: &Path,
        osc: &Path,
        out: &Path,
        locations: bool,
        rewrite_mode: RewriteMode,
    ) -> Result<ApplyChangesStats> {
        let options = ApplyChangesOptions {
            compression: Compression::None,
            locations_on_ways: locations.then(LocationsOnWays::default),
            parallelism: crate::host::Parallelism::from_jobs(1),
            rewrite_mode,
            ..ApplyChangesOptions::default()
        };
        apply_changes(
            base,
            osc,
            crate::output::Output::new(
                out,
                crate::output::Overwrite::Replace,
                &crate::host::Diagnostics::discard(),
            )?,
            &options,
            &crate::host::Host::for_tests(),
        )
    }

    /// The file's content in the full digest's records, header first and then
    /// every element in file order.
    fn full_records(path: &Path) -> Vec<u8> {
        let host = crate::host::Host::for_tests();
        let reader = crate::ElementReader::open_in(path, false, &host.entered()).unwrap();
        let header = reader.header();
        assert!(!header.has_way_members_v1());
        let prepass = crate::content::Prepass {
            pins: header.has_shared_node_pins_v1(),
        };
        let mut records = Vec::new();
        crate::content::write_header_record(header, &mut records).unwrap();
        reader
            .for_each(|element| {
                let id = element.id();
                crate::content::write_full_record(&element, id, prepass, None, &mut records)
                    .unwrap();
            })
            .unwrap();
        records
    }

    /// Two outputs hold the same header and elements. The digest command
    /// judges it as well where it is compiled: it also checks order and every
    /// blob's claims.
    fn assert_same_content(a: &Path, b: &Path, what: &str) {
        assert!(full_records(a) == full_records(b), "{what}");
        #[cfg(feature = "inspect")]
        {
            use crate::commands::digest::{DigestOptions, digest};
            let full = |path: &Path| {
                digest(
                    path,
                    &DigestOptions::default(),
                    &crate::host::Host::for_tests(),
                )
                .unwrap()
            };
            assert_eq!(full(a), full(b), "{what}");
        }
    }

    fn assert_sidecars_and_count_unused(path: &Path, refreshed: bool) -> usize {
        let host = crate::host::Host::for_tests();
        let entered = host.entered();
        let mut reader = BlobReader::open_in(path, false, &entered).unwrap();
        let mut headers = HeaderWalker::open(path, &entered).unwrap();
        let mut unused = 0;
        let mut checked_refresh = false;
        for blob in &mut reader {
            let blob = blob.unwrap();
            let meta = headers.next_header().unwrap().unwrap();
            let BlobDecode::OsmData(block) = blob.decode().unwrap() else {
                continue;
            };
            let mut payload = Vec::new();
            blob.decompress_into(&mut payload).unwrap();
            let (index, tags) = crate::blob_meta::try_scan_block_ids_and_tags(&payload).unwrap();
            assert_eq!(meta.index, index.map(|(i, _)| i));
            let actual_tags = meta
                .tagdata
                .as_deref()
                .map(|data| crate::blob_meta::TagIndex::deserialize(data).expect("valid tagdata"));
            // The scanner describes a tagless block with an empty key set.
            // BlockBuilder omits tagdata for that block, as for the gap
            // create in this fixture. An explicit empty key is still a key.
            let expected_tags = tags.as_ref().filter(|tags| !tags.keys_empty());
            assert_eq!(
                actual_tags.as_ref().map(crate::blob_meta::TagIndex::keys),
                expected_tags.map(crate::blob_meta::TagIndex::keys),
                "tagdata in {} at blob {}",
                path.display(),
                meta.blob_index,
            );
            for slot in 0..block.string_table_len() {
                unused += usize::from(block.string_table_entry(slot) == Some(UNUSED));
            }
            if refreshed && let Some(Element::Way(way)) = block.elements().next() {
                assert!(block.element_count() <= DEFAULT_ELEMENT_CAP.get() as u64);
                assert_eq!(block.coord_framing(), (100, 0, 0));
                assert_eq!(block.date_granularity(), 1000);
                assert!(way.shared_node_pins().is_none());
                if way.id() == 10 {
                    let lats: Vec<_> = way
                        .node_locations()
                        .map(|loc| loc.decimicro_lat().unwrap())
                        .collect();
                    assert_eq!(lats, [10_000_000, 10_000_000, 1]);
                    checked_refresh = true;
                }
            }
        }
        assert_eq!(checked_refresh, refreshed);
        assert!(headers.next_header().unwrap().is_none());
        unused
    }

    #[test]
    fn compact_rewrites_match_whole_table_output_across_blobs() {
        let dir = crate::path_guard::tests::scratch();
        let base = dir.path().join("base.osm.pbf");
        let osc = dir.path().join("changes.osc");
        let mut writer = PbfWriter::new(std::fs::File::create(&base).unwrap(), Compression::None);
        writer
            .write_header(
                &HeaderBuilder::new()
                    .sorted()
                    .optional_feature(crate::HeaderBlock::LOCATIONS_ON_WAYS)
                    .optional_feature(crate::HeaderBlock::SHARED_NODE_PINS_V1)
                    .build()
                    .unwrap(),
            )
            .unwrap();
        let count = DEFAULT_ELEMENT_CAP.get() + 4;
        for (kind, first) in [(Node, 2), (Node, 20_002), (Way, 10), (Relation, 1)] {
            writer
                .write_primitive_block(&source_payload(kind, first, count, false))
                .unwrap();
        }
        writer.flush().unwrap();
        drop(writer);
        std::fs::write(&osc, r#"<osmChange version="0.6">
<modify>
  <node id="2" lat="1" lon="2" user="author"/>
  <node id="20002" lat="3" lon="4" version="2"/>
  <relation id="1" user="author"><member type="way" ref="10" role="outer"/><tag k="name" v="new"/></relation>
</modify>
<delete><node id="8"/><node id="20008"/><relation id="9"/></delete>
<create>
  <node id="5" lat="5" lon="6"/>
  <node id="19000" lat="5" lon="6"/>
  <node id="20005" lat="5" lon="6"/>
</create>
</osmChange>"#).unwrap();

        for locations in [false, true] {
            let run = |mode| {
                let out = dir
                    .path()
                    .join(format!("result-{locations}-{mode:?}.osm.pbf"));
                let stats = run_merge(&base, &osc, &out, locations, mode).unwrap();
                assert_eq!(stats.deleted, 3);
                assert_eq!(stats.frames_created, 1, "the create between base blobs");
                let refreshed = stats
                    .locations
                    .map(|l| (l.refresh_only_blobs, l.refreshed_refs));
                assert_eq!(refreshed, locations.then_some((1, 2)));
                out
            };
            let compact = run(RewriteMode::Builder);
            let oracle = run(RewriteMode::WholeTable);
            assert_same_content(&compact, &oracle, &format!("locations={locations}"));
            let compact_unused = assert_sidecars_and_count_unused(&compact, locations);
            let oracle_unused = assert_sidecars_and_count_unused(&oracle, locations);
            assert_eq!(
                compact_unused,
                usize::from(!locations),
                "only the spliced way blob may retain unused strings"
            );
            assert!(oracle_unused > compact_unused);
        }
    }

    fn write_fixture(path: &Path, payloads: &[Vec<u8>], locations: bool) {
        let mut writer = PbfWriter::new(std::fs::File::create(path).unwrap(), Compression::None);
        let mut header = HeaderBuilder::new().sorted();
        if locations {
            header = header.optional_feature(crate::HeaderBlock::LOCATIONS_ON_WAYS);
        }
        writer.write_header(&header.build().unwrap()).unwrap();
        for payload in payloads {
            writer.write_primitive_block(payload).unwrap();
        }
        writer.flush().unwrap();
    }

    fn payloads_of(path: &Path, kind: ElementKind) -> Vec<Vec<u8>> {
        let host = crate::host::Host::for_tests();
        let entered = host.entered();
        let mut payloads = Vec::new();
        for blob in BlobReader::open_in(path, false, &entered).unwrap() {
            let blob = blob.unwrap();
            if let BlobDecode::OsmData(block) = blob.decode().unwrap()
                && block.element_kinds().has(kind)
            {
                let mut payload = Vec::new();
                blob.decompress_into(&mut payload).unwrap();
                payloads.push(payload);
            }
        }
        payloads
    }

    fn assert_rewrite_parity(
        base: &Path,
        osc: &Path,
        dir: &Path,
        locations: bool,
    ) -> (PathBuf, PathBuf) {
        let wire = dir.join("wire.osm.pbf");
        let oracle = dir.join("builder.osm.pbf");
        let wire_stats = run_merge(base, osc, &wire, locations, RewriteMode::Wire).unwrap();
        let oracle_stats = run_merge(base, osc, &oracle, locations, RewriteMode::Builder).unwrap();
        assert_eq!(wire_stats.deleted, oracle_stats.deleted);
        assert_eq!(wire_stats.diff_nodes, oracle_stats.diff_nodes);
        assert_eq!(wire_stats.diff_ways, oracle_stats.diff_ways);
        assert_eq!(wire_stats.diff_relations, oracle_stats.diff_relations);
        let refreshed = |stats: &ApplyChangesStats| {
            stats
                .locations
                .map(|l| (l.refresh_only_blobs, l.refreshed_refs))
        };
        assert_eq!(refreshed(&wire_stats), refreshed(&oracle_stats));
        assert_same_content(&wire, &oracle, "wire against builder");
        assert_sidecars_and_count_unused(&wire, false);
        (wire, oracle)
    }

    #[test]
    fn wire_rewrite_ordinary_remaps_duplicate_slots_and_falls_back_for_framing() {
        let dir = crate::path_guard::tests::scratch();
        let base = dir.path().join("base.osm.pbf");
        let osc = dir.path().join("changes.osc");
        std::fs::write(
            &osc,
            r#"<osmChange version="0.6">
<modify>
  <way id="12" user="author"><nd ref="2"/><tag k="name" v="new"/></way>
  <relation id="3" user="author"><member type="way" ref="12" role="outer"/></relation>
</modify>
<delete><way id="14"/><relation id="5"/></delete>
</osmChange>"#,
        )
        .unwrap();
        for default_framing in [true, false] {
            write_fixture(
                &base,
                &[
                    source_payload(Way, 10, 8, default_framing),
                    source_payload(Relation, 1, 8, default_framing),
                ],
                false,
            );
            let (wire, oracle) = assert_rewrite_parity(&base, &osc, dir.path(), false);
            for kind in [Way, Relation] {
                let wire = payloads_of(&wire, kind);
                let oracle = payloads_of(&oracle, kind);
                if default_framing {
                    assert_ne!(
                        wire, oracle,
                        "wire rewrite should compact the small fixture"
                    );
                    let block = crate::PrimitiveBlock::from_vec(wire[0].clone()).unwrap();
                    let slots = (0..block.string_table_len())
                        .filter_map(|i| block.string_table_entry(i))
                        .collect::<Vec<_>>();
                    assert_eq!(slots.iter().filter(|&&s| s == "name").count(), 2);
                    assert!(!slots.contains(&UNUSED));
                    for element in block.elements() {
                        if let Element::Way(way) = element {
                            assert!(way.shared_node_pins().is_none());
                        }
                    }
                } else {
                    assert_eq!(wire, oracle, "non-default framing must use the builder");
                }
            }
        }
    }

    fn dense_wire_fixture() -> Vec<u8> {
        let mut payload = Vec::new();
        let mut table = Vec::new();
        for s in ["", UNUSED, "name", "name", "value", "owner", "owner"] {
            encode_bytes_field_always(&mut table, 1, s.as_bytes());
        }
        encode_bytes_field(&mut payload, 1, &table);
        for first in [2, 12] {
            let mut dense = Vec::new();
            encode_bytes_field(&mut dense, 1, &[first * 2, 4, 4, 4, 4]);
            if first == 2 {
                let mut info = Vec::new();
                // Partial columns, with different per-row deltas and duplicate users.
                encode_bytes_field(&mut info, 2, &[20, 4, 6, 8, 10]);
                encode_bytes_field(&mut info, 4, &[12, 1, 4, 2, 3]);
                encode_bytes_field(&mut info, 5, &[10, 2, 1, 2, 1]);
                encode_bytes_field(&mut info, 6, &[1, 0, 1, 0, 1]);
                encode_bytes_field(&mut dense, 5, &info);
            }
            encode_bytes_field(&mut dense, 8, &[first, 4, 6, 8, 10]);
            encode_bytes_field(&mut dense, 9, &[first, 3, 5, 7, 9]);
            encode_bytes_field(
                &mut dense,
                10,
                &[2, 4, 0, 3, 4, 0, 2, 4, 0, 3, 4, 0, 2, 4, 0],
            );
            let mut group = Vec::new();
            encode_bytes_field(&mut group, 2, &dense);
            encode_bytes_field(&mut payload, 2, &group);
        }
        payload
    }

    #[test]
    fn wire_rewrite_dense_runs_keep_partial_metadata_across_edits() {
        let dir = crate::path_guard::tests::scratch();
        let base = dir.path().join("base.osm.pbf");
        let osc = dir.path().join("changes.osc");
        write_fixture(&base, &[dense_wire_fixture()], false);
        for (modifies, deletes) in [(&[2, 12, 20][..], &[8][..]), (&[8][..], &[2, 12, 20][..])] {
            let modifies: String = modifies
                .iter()
                .map(|id| format!("<node id=\"{id}\" lat=\"1\" lon=\"2\" user=\"owner\"/>"))
                .collect();
            let deletes: String = deletes
                .iter()
                .map(|id| format!("<node id=\"{id}\"/>"))
                .collect();
            std::fs::write(&osc, format!(
                "<osmChange version=\"0.6\"><modify>{modifies}</modify><delete>{deletes}</delete><create><node id=\"9\" lat=\"5\" lon=\"6\"/></create></osmChange>"
            )).unwrap();
            let (wire, oracle) = assert_rewrite_parity(&base, &osc, dir.path(), false);
            assert_ne!(payloads_of(&wire, Node), payloads_of(&oracle, Node));
            assert_eq!(assert_sidecars_and_count_unused(&wire, false), 0);
        }

        let mut non_default = dense_wire_fixture();
        varint_field(&mut non_default, 17, 50);
        varint_field(&mut non_default, 18, 100);
        write_fixture(&base, &[non_default], false);
        let (wire, oracle) = assert_rewrite_parity(&base, &osc, dir.path(), false);
        assert_eq!(payloads_of(&wire, Node), payloads_of(&oracle, Node));
    }

    fn refresh_wire_fixture(refreshed: bool) -> Vec<u8> {
        let mut payload = Vec::new();
        let mut table = Vec::new();
        for s in ["", UNUSED, "name", "road", "author"] {
            encode_bytes_field_always(&mut table, 1, s.as_bytes());
        }
        encode_bytes_field(&mut payload, 1, &table);
        let locations = |column: &[i64], out: &mut Vec<u8>, field| {
            let mut bytes = Vec::new();
            let mut previous = 0;
            for &value in column {
                encode_varint(&mut bytes, protohoggr::zigzag_encode_64(value - previous));
                previous = value;
            }
            encode_bytes_field(out, field, &bytes);
        };
        for id in [10, 11] {
            let mut way = Vec::new();
            varint_field(&mut way, 1, id);
            encode_bytes_field(&mut way, 2, &[2]);
            encode_bytes_field(&mut way, 3, &[3]);
            encode_bytes_field(&mut way, 4, &[0x28, 4]);
            encode_bytes_field(&mut way, 8, if id == 10 { &[4, 0, 4] } else { &[8] });
            if id == 10 && refreshed {
                locations(&[10_000_000, 10_000_000, 2], &mut way, 9);
                locations(&[20_000_000, 20_000_000, 2], &mut way, 10);
            } else if id == 10 {
                locations(&[2, 2, 2], &mut way, 9);
                locations(&[2, 2, 2], &mut way, 10);
            } else {
                locations(&[2], &mut way, 9);
                locations(&[2], &mut way, 10);
            }
            let mut group = Vec::new();
            encode_bytes_field(&mut group, 3, &way);
            encode_bytes_field(&mut payload, 2, &group);
        }
        payload
    }

    #[test]
    fn wire_refresh_only_changes_coordinates_and_lengths() {
        let dir = crate::path_guard::tests::scratch();
        let base = dir.path().join("base.osm.pbf");
        let osc = dir.path().join("changes.osc");
        write_fixture(
            &base,
            &[dense_wire_fixture(), refresh_wire_fixture(false)],
            true,
        );
        std::fs::write(
            &osc,
            r#"<osmChange version="0.6"><modify>
<node id="2" lat="1" lon="2"/>
</modify></osmChange>"#,
        )
        .unwrap();
        let (wire, oracle) = assert_rewrite_parity(&base, &osc, dir.path(), true);
        let expected = vec![refresh_wire_fixture(true)];
        assert_eq!(payloads_of(&wire, Way), expected);
        assert_ne!(
            payloads_of(&oracle, Way),
            expected,
            "the builder combines the groups"
        );
    }

    #[test]
    fn merge_refuses_output_equal_to_base_before_reading_inputs() {
        let dir = crate::path_guard::tests::scratch();
        let base = dir.path().join("base.osm.pbf");
        let osc = dir.path().join("diff.osc.gz");
        let original: &[u8] = b"base file must survive";
        std::fs::write(&base, original).expect("write base sentinel");

        // Overwrite permission granted, so the alias refusal itself is
        // what stops the run (without it the existing base is refused as an
        // existing output first).
        let error = apply_changes(
            &base,
            &osc,
            crate::output::Output::new(
                &base,
                crate::output::Overwrite::Replace,
                &crate::host::Diagnostics::discard(),
            )
            .unwrap(),
            &ApplyChangesOptions::default(),
            &crate::host::Host::for_tests().entered(),
        )
        .expect_err("the base input must not also be the output");

        assert!(
            error.to_string().contains("aliases base input"),
            "unexpected error: {error}"
        );
        assert_eq!(
            std::fs::read(&base).expect("read base sentinel").as_slice(),
            original
        );
    }
}
