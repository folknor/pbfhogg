//! Embed node coordinates in ways. Equivalent to `osmium add-locations-to-ways`.

mod decode_all;
mod external;
mod join;
mod passthrough;
mod reframe;

use crate::commands::header_overrides::HeaderOverrides;
use crate::commands::input_front::InputFront;
use crate::commands::way_locations::{
    NodeCounts, OverBudget, SparseNodes, StoreChoice, StoreRequest, choose_store, count_nodes,
    page_cache_budget_bytes,
};
use crate::error::{Error, Result};
use crate::read::input::{InputSource, PinnedInput};
use crate::tunables::{AUTO_ANON_HEADROOM_BYTES, AUTO_STORE_BUDGET_PCT};
use crate::write::OutputBackend;
use crate::writer::Compression;

use self::join::{AllWayRefs, JoinOptions, JoinStats, run_join, scans_relations, write_indexed};
use self::passthrough::Target;

/// How [`add_locations_to_ways`] finds the location of each node of a way.
///
/// Both ways give the same elements and locations, if the indexdata and the
/// lists of tag keys in the input are right.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum LocationIndex {
    /// Look nodes up in one table.
    ///
    /// The table is a temporary file, mapped into memory, of 8 bytes for each
    /// node that ways refer to, whether the input has it or not, and of 8 bytes
    /// if there is none. For input with
    /// indexdata it can be a table in memory of all nodes instead, if the
    /// [`Host`](crate::host::Host) knows of enough memory and
    /// [`inject_prepass`](AddLocationsToWaysOptions::inject_prepass) is off.
    /// This is the faster way as long as the table fits in memory, and slow
    /// where it does not.
    ///
    /// The input need not be sorted.
    Sparse,
    /// Join the references of the ways with the nodes part by part, through
    /// temporary files.
    ///
    /// No table of all locations has to fit in memory. The temporary files take
    /// far more space than that of [`Sparse`](Self::Sparse). The input has to be
    /// sorted and to have indexdata, and can have no more than 2^32 blobs of
    /// ways, as many of nodes, and about 2^40 references from ways to nodes.
    External,
    /// Choose between them.
    ///
    /// `Sparse` is chosen unless the input is sorted and has indexdata, and the
    /// [`Host`](crate::host::Host) knows how much memory is available. It is also
    /// chosen if that is little memory in all, or if the ranges of IDs in the
    /// indexdata are not in order or reach very large IDs.
    ///
    /// Otherwise the choice is `External` if the table of `Sparse` is estimated to
    /// be too large for the memory. The estimate counts every node, so for a file
    /// with mostly nodes that are in no way it can be far too high. If the
    /// estimate is small enough, but the table turns out to be too large when the
    /// references of the ways have been read, the run goes on with `External`
    /// after all.
    ///
    /// A run that fails with the one is not repeated with the other. Diagnostics
    /// tell the choice and the reason.
    #[default]
    Auto,
}

/// Options of [`add_locations_to_ways`].
#[derive(Clone, Debug, Default)]
pub struct AddLocationsToWaysOptions {
    /// Write every node. Without it, a node that has no tags and is not itself a
    /// member of a relation is dropped, whether a way refers to it or not.
    ///
    /// Input with history needs it: see
    /// [`add_locations_to_ways`](add_locations_to_ways#files-with-history).
    pub keep_untagged_nodes: bool,
    /// How the locations are found.
    pub index: LocationIndex,
    /// Store two more things with the ways, which only pbfhogg knows, for a
    /// program that would otherwise have to read the file one more time to find
    /// them out:
    ///
    /// - which nodes of a way are used more than once, by several ways or by one:
    ///   [`Way::shared_node_pins`](crate::Way::shared_node_pins), which is
    ///   `None` for a way without such a node. If a way with at least four
    ///   references ends in the node it starts with, these two count once. A
    ///   node that the input does not have is never marked;
    /// - which ways are members of a relation with `type=multipolygon` or
    ///   `type=boundary`: [`Blob::way_members`](crate::Blob::way_members), which
    ///   needs
    ///   [`BlobReader::set_parse_waymembers`](crate::BlobReader::set_parse_waymembers).
    ///
    /// The header of the output declares both. This needs input with indexdata.
    /// Without this option neither is in the output, even if the input has them.
    pub inject_prepass: bool,
    /// Accept ways with nodes that the input does not have, and give these the
    /// location (0, 0).
    ///
    /// Nothing tells such a location from a real one at that place, in the Gulf
    /// of Guinea. Without this option the call fails if any node is missing.
    pub ignore_missing_nodes: bool,
    /// Compression of the blobs that are encoded, all blobs of ways among them.
    /// Blobs that are copied keep the compression they have.
    pub compression: Compression,
    /// How the output is written. `None`, the default, is the
    /// [`Parallel`](OutputBackend::Parallel) backend with
    /// [`LocationIndex::Sparse`], and the [`Buffered`](OutputBackend::Buffered)
    /// one with [`LocationIndex::External`].
    pub backend: Option<OutputBackend>,
    /// Read the input with `O_DIRECT` where that is possible. Needs the
    /// `linux-direct-io` feature.
    ///
    /// This covers the read of the header and the probe for indexdata that a run
    /// starts with, and again if [`LocationIndex::Auto`] changes its choice. For input without indexdata it also covers the last of the passes
    /// over the elements. Every other read of elements goes through the page
    /// cache, so all of them for input with indexdata, and so do those of the
    /// temporary files.
    pub direct_reads: bool,
    /// Accept input without indexdata, at the cost of decoding every blob, and
    /// more than once. Input with indexdata on only some of its blobs is
    /// refused all the same.
    ///
    /// It cannot be combined with [`LocationIndex::External`] or
    /// [`inject_prepass`](Self::inject_prepass): see
    /// [`validate`](Self::validate).
    pub allow_unindexed: bool,
    /// Header fields to write instead of the ones [`add_locations_to_ways`]
    /// carries over.
    pub header: HeaderOverrides,
}

impl AddLocationsToWaysOptions {
    /// Check that the options can be combined. [`add_locations_to_ways`] does
    /// this too, before it opens the input.
    ///
    /// # Errors
    ///
    /// [`InvalidArgument`](crate::ErrorKind::InvalidArgument) if
    /// [`allow_unindexed`](Self::allow_unindexed) is on together with
    /// [`LocationIndex::External`] or [`inject_prepass`](Self::inject_prepass),
    /// neither of which can do without indexdata.
    pub fn validate(&self) -> Result<()> {
        if !self.allow_unindexed {
            return Ok(());
        }
        if self.index == LocationIndex::External {
            return Err(Error::invalid_argument(
                "allow_unindexed cannot be combined with the external index, \
                 which requires indexed input because its ID bucket ranges come from \
                 per-blob indexdata",
            ));
        }
        if self.inject_prepass {
            return Err(Error::invalid_argument(
                "allow_unindexed cannot be combined with inject_prepass, which \
                 requires indexed input because the decode-all fallback cannot attach \
                 per-blob WayMembers metadata",
            ));
        }
        Ok(())
    }
}

/// What [`add_locations_to_ways`] wrote.
///
/// Where a run copies or leaves out blobs without making sure that it checks how
/// many elements each has, the numbers in their indexdata are in the fields that
/// end in `claimed`. It may have checked some of them. Where the indexdata is
/// wrong, these numbers can be too.
#[non_exhaustive]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct AddLocationsToWaysStats {
    /// Nodes written, but for those in
    /// [`nodes_copied_claimed`](Self::nodes_copied_claimed).
    pub nodes_written: u64,
    /// Nodes in copied blobs, as their indexdata has it, if the run did not make
    /// sure that it is right.
    pub nodes_copied_claimed: u64,
    /// Nodes dropped, but for those in
    /// [`nodes_dropped_claimed`](Self::nodes_dropped_claimed).
    pub nodes_dropped: u64,
    /// Nodes in the blobs of [`blobs_omitted`](Self::blobs_omitted), as their
    /// indexdata has it.
    pub nodes_dropped_claimed: u64,
    /// Ways written.
    pub ways_written: u64,
    /// Relations written, but for those in
    /// [`relations_copied_claimed`](Self::relations_copied_claimed).
    pub relations_written: u64,
    /// Relations in copied blobs, as their indexdata has it, if the run did not
    /// make sure that it is right.
    pub relations_copied_claimed: u64,
    /// References of ways to nodes that the input does not have. A node counts
    /// each time a way refers to it. Only with
    /// [`ignore_missing_nodes`](AddLocationsToWaysOptions::ignore_missing_nodes)
    /// can this be other than 0.
    pub missing_locations: u64,
    /// Input blobs copied as they were.
    pub blobs_copied: u64,
    /// Input blobs that were taken apart to write them anew, those that left
    /// nothing to write included.
    pub blobs_rewritten: u64,
    /// Input blobs of nodes that were left out as a whole: by their list of tag
    /// keys and their range of IDs, they hold no node to write.
    pub blobs_omitted: u64,
}

impl AddLocationsToWaysStats {
    /// The result of a sparse run. A node blob it copies has had its claim held
    /// exact when its coordinates were stored. A relation blob it copies has had
    /// that only from the scan for relation members. Unindexed input is decoded
    /// throughout, so nothing in it is a claim.
    fn of_sparse(join: &JoinStats, options: &AddLocationsToWaysOptions, indexed: bool) -> Self {
        let mut stats = Self::counted(join);
        if indexed {
            stats.move_unscanned_relations(options);
        }
        stats
    }

    /// The result of an external run. It decodes the node blobs that its join
    /// reaches, and does not record which: those it copies are all taken as
    /// claims, as are those it left out.
    fn of_external(
        external: &external::ExternalStats,
        options: &AddLocationsToWaysOptions,
    ) -> Self {
        let mut stats = Self::counted(&external.join);
        if options.keep_untagged_nodes {
            stats.nodes_copied_claimed = std::mem::take(&mut stats.nodes_written);
        }
        // Part of the sum they were added to, blob by blob.
        stats.nodes_dropped -= external.skipped_nodes;
        stats.nodes_dropped_claimed = external.skipped_nodes;
        stats.blobs_omitted = external.skipped_node_blobs;
        stats.move_unscanned_relations(options);
        stats
    }

    fn counted(join: &JoinStats) -> Self {
        Self {
            nodes_written: join.nodes_written,
            nodes_dropped: join.nodes_dropped,
            ways_written: join.ways_written,
            relations_written: join.relations_written,
            missing_locations: join.missing_locations,
            blobs_copied: join.blobs_passthrough,
            blobs_rewritten: join.blobs_decoded,
            ..Self::default()
        }
    }

    fn move_unscanned_relations(&mut self, options: &AddLocationsToWaysOptions) {
        if !scans_relations(options.keep_untagged_nodes, options.inject_prepass) {
            self.relations_copied_claimed = std::mem::take(&mut self.relations_written);
        }
    }

    /// All input blobs that can hold elements.
    #[must_use]
    pub fn total_blobs(&self) -> u64 {
        self.blobs_copied + self.blobs_rewritten + self.blobs_omitted
    }

    /// The command line's summary. Its first line has counts and claims in one
    /// sum, which the run has already refused if it does not fit.
    #[doc(hidden)]
    pub fn write_summary(&self, w: &mut impl std::io::Write) -> std::io::Result<()> {
        let written = self.nodes_written + self.nodes_copied_claimed;
        let dropped = self.nodes_dropped + self.nodes_dropped_claimed;
        writeln!(
            w,
            "add-locations-to-ways: {} nodes read, {written} written, {dropped} dropped, \
             {} ways, {} relations, {} missing locations",
            written + dropped,
            self.ways_written,
            self.relations_written + self.relations_copied_claimed,
            self.missing_locations,
        )?;
        let claims: Vec<String> = [
            (self.nodes_copied_claimed, "nodes written"),
            (self.nodes_dropped_claimed, "nodes dropped"),
            (self.relations_copied_claimed, "relations"),
        ]
        .into_iter()
        .filter(|(count, _)| *count > 0)
        .map(|(count, what)| format!("{count} {what}"))
        .collect();
        if !claims.is_empty() {
            writeln!(
                w,
                "  Included above, per blob indexdata (unverified): {}",
                claims.join(", ")
            )?;
        }
        if self.blobs_copied > 0 {
            writeln!(
                w,
                "  Blobs: {} passthrough, {} decoded",
                self.blobs_copied, self.blobs_rewritten,
            )?;
        }

        Ok(())
    }
}

// ---------------------------------------------------------------------------
// Resolved backend
// ---------------------------------------------------------------------------

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ResolvedBackend {
    Sparse,
    External,
}

impl std::fmt::Display for ResolvedBackend {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Sparse => f.write_str("sparse"),
            Self::External => f.write_str("external"),
        }
    }
}

/// Give each way the locations of its nodes, so that a reader needs no node to
/// draw it.
///
/// The locations are read back with
/// [`Way::node_locations`](crate::Way::node_locations).
///
/// - A node that has no tags and is not a member of a relation is dropped,
///   unless
///   [`keep_untagged_nodes`](AddLocationsToWaysOptions::keep_untagged_nodes) is
///   on.
/// - Locations that the ways have already are replaced: they are taken from the
///   nodes of the input again. **An output that has lost nodes of its ways is
///   therefore no input for another run**, which would fail for want of them,
///   or with
///   [`ignore_missing_nodes`](AddLocationsToWaysOptions::ignore_missing_nodes)
///   replace good locations by (0, 0).
///
/// # Input
///
/// The input is read more than once, and pinned for the run: see
/// [`InputSource::pin`](crate::InputSource::pin).
///
/// Whether it is sorted is not checked with [`LocationIndex::Sparse`], and
/// which kind of element a blob holds, which IDs and how many, only for the
/// blobs that are decoded. [`LocationIndex::External`] leaves out blobs of
/// nodes by their lists of tag keys and ranges of IDs. If these are
/// wrong, nodes that belong in the output can be missing from it without an
/// error; see [`reindex`](crate::transform::reindex).
///
/// # Files with history
///
/// Input whose header declares `HistoricalInformation` is taken only with
/// [`keep_untagged_nodes`](AddLocationsToWaysOptions::keep_untagged_nodes).
/// Without it, versions of a node would be dropped one by one: a node that lost
/// its tags and was then deleted would be left with the version that has them,
/// and come back in a snapshot of the output.
///
/// All versions of a way get the same location for a node. If a node of a way has
/// several versions, deleted ones included, their locations must be the same, or
/// the call fails. That a node existed at the time of the way is not checked.
///
/// # Output
///
/// The elements stay in the order of the input. The output has a header of its
/// own, which declares `LocationsOnWays`. It carries over whether the input is
/// sorted and has history, the source, the replication state and the bounding
/// box. [`header`](AddLocationsToWaysOptions::header) comes last.
///
/// If the input has indexdata, blobs of relations are copied, and with
/// [`keep_untagged_nodes`](AddLocationsToWaysOptions::keep_untagged_nodes) those
/// of nodes. Blobs of ways are rewritten with the new locations, and keep the
/// tags, references and metadata as they are. Other nodes are encoded anew.
///
/// If it has none, all elements are encoded anew. This is also the only way
/// that blobs which [indexdata cannot describe](crate::transform#indexdata) are
/// accepted.
///
/// Elements that are encoded anew have their coordinates cut to 7 decimals of
/// a degree and times rounded down to the second, and lose fields that pbfhogg
/// does not know. The locations of the ways are cut to 7 decimals too.
///
/// # Temporary files
///
/// `scratch` takes the temporary files, and is removed at the end: see
/// [`RunScratch::create`](crate::scratch::RunScratch::create). How much space
/// they need depends on the [`index`](AddLocationsToWaysOptions::index).
///
/// # Errors
///
/// Besides the [errors every operation shares](crate::transform#errors), by
/// [`ErrorKind`](crate::ErrorKind):
///
/// - [`MissingNodeLocations`](crate::ErrorKind::MissingNodeLocations): a way
///   has a node that the input does not have, and
///   [`ignore_missing_nodes`](AddLocationsToWaysOptions::ignore_missing_nodes) is
///   off.
/// - [`InvalidArgument`](crate::ErrorKind::InvalidArgument): the input is not a
///   regular file, this build lacks the feature that the output backend needs,
///   the [options cannot be combined](AddLocationsToWaysOptions::validate), the
///   input has history and
///   [`keep_untagged_nodes`](AddLocationsToWaysOptions::keep_untagged_nodes) is
///   off, or
///   the host grants too few file descriptors for [`LocationIndex::External`].
/// - [`MissingIndexdata`](crate::ErrorKind::MissingIndexdata): the input has no
///   indexdata, and
///   [`allow_unindexed`](AddLocationsToWaysOptions::allow_unindexed) is off, or
///   only some of the blobs have it.
/// - [`Unsorted`](crate::ErrorKind::Unsorted): with
///   [`LocationIndex::External`], the header does not say that the input is
///   sorted, or its blobs or the elements in one were seen not to be. Not every
///   such case is noticed.
/// - [`IndexdataMismatch`](crate::ErrorKind::IndexdataMismatch): a decoded blob
///   was seen not to be what its indexdata claims. Not every such blob is
///   noticed.
/// - [`InvalidData`](crate::ErrorKind::InvalidData), besides for a PBF that
///   cannot be decoded: a node of a way is in the input more than once, at
///   different locations, or its location is not on the globe. This is so with
///   [`ignore_missing_nodes`](AddLocationsToWaysOptions::ignore_missing_nodes)
///   too. Also if the input exceeds the limits of [`LocationIndex::External`],
///   or its indexdata claims more elements than can be counted.
///
/// # Example
///
/// [`Host`](crate::host::Host#example) shows how to build `host`.
///
/// ```rust,no_run
/// use std::path::Path;
///
/// use pbfhogg::scratch::RunScratch;
/// use pbfhogg::transform::{AddLocationsToWaysOptions, add_locations_to_ways};
/// use pbfhogg::{Output, Overwrite};
///
/// # fn run(host: &pbfhogg::host::Host) -> pbfhogg::Result<()> {
/// let stats = add_locations_to_ways(
///     Path::new("denmark.osm.pbf"),
///     Output::new(Path::new("located.osm.pbf"), Overwrite::Refuse, &host.diagnostics)?,
///     RunScratch::create(Path::new("."), host)?,
///     &AddLocationsToWaysOptions::default(),
///     host,
/// )?;
/// println!("{} ways have locations", stats.ways_written);
/// # Ok(())
/// # }
/// ```
pub fn add_locations_to_ways<'a>(
    input: impl Into<InputSource<'a>>,
    output: impl crate::output::BindOutput,
    scratch: crate::scratch::RunScratch,
    options: &AddLocationsToWaysOptions,
    host: &crate::host::Host,
) -> Result<AddLocationsToWaysStats> {
    let host = &host.enter()?;
    let output = crate::output::bind_unissued(output, &host.invocation)?;
    host.invocation.check()?;
    let result = add_locations_to_ways_to(input, &output, &scratch, options, host)?;
    drop(scratch);
    output.publish()?;
    Ok(result)
}

/// [`add_locations_to_ways`] writing to a borrowed output it does not publish.
#[cfg_attr(feature = "hotpath", hotpath::measure)]
fn add_locations_to_ways_to<'a>(
    input: impl Into<InputSource<'a>>,
    output: &crate::output::BoundOutput,
    scratch: &crate::scratch::RunScratch,
    options: &AddLocationsToWaysOptions,
    host: &crate::host::Entered<'_>,
) -> Result<AddLocationsToWaysStats> {
    options.validate()?;
    // Every pass below opens the input again, each through its own open
    // file description (the front read, the header walks, the worker
    // pools, external's stage readers), and each is derived from this one
    // pin, so a file renamed over the input mid-run cannot be read partly
    // from each: where `/proc/self/fd` reopens the pin every open reaches
    // the pinned file, otherwise on Unix a replaced input fails the run
    // (`PinnedInput` says what it does off Unix). Taken before any other
    // open of it.
    let pin = input.into().pin(host)?;
    let input = &pin;
    // Every precondition that depends on the input (sorted, indexed, the
    // header) is answered by this one front read, whichever backend runs.
    // The header walks that follow are separate and deliberate (see
    // `passthrough::build_schedule`). The reference-selected
    // sparse store and the external join check scratch space once their first
    // pass has the counts needed to size it.
    let mut front = InputFront::open(input, options.direct_reads, host)?;
    let header = front.header()?;
    refuse_partial_history(header, options)?;
    let locations_on_ways = header.has_locations_on_ways();
    // Auto-select: sparse unless the input qualifies for external AND a
    // known page-cache budget is exceeded by the estimated store (see
    // LocationIndex::Auto).
    let allow_eager = !options.inject_prepass;
    let (backend, route) = match options.index {
        LocationIndex::Sparse => (
            ResolvedBackend::Sparse,
            SparseRoute::for_eager(front.indexed()? && allow_eager, host),
        ),
        LocationIndex::External => (ResolvedBackend::External, SparseRoute::unlimited()),
        LocationIndex::Auto => auto_select_backend(input, &mut front, allow_eager, host)?,
    };

    // External join has its own pipeline - dispatch early.
    if backend == ResolvedBackend::External {
        return run_external(input, front, output, options, host, scratch);
    }

    let indexdata_present = front.require_indexdata(
        options.allow_unindexed,
        "input PBF has no blob-level indexdata. Without indexdata, every blob must be \
         decompressed and re-encoded (significantly slower).",
        host,
    )?;

    // Suggest external index for sorted indexed PBFs on *explicit* sparse
    // selection only. When auto resolved to sparse it has already explained
    // why on stderr (the store fits, or no budget could justify external);
    // hinting external there would contradict that note.
    let hint_external =
        options.index == LocationIndex::Sparse && indexdata_present && front.is_sorted()?;
    drop(front);
    if hint_external {
        crate::host::diag!(
            host.diagnostics,
            Note,
            "altw.external_hint",
            "this sorted indexed PBF is eligible for the external index, \
             which uses bounded working memory and sequential I/O. Sparse is faster \
             while its node store fits in the page cache; external avoids the \
             page-cache thrashing sparse hits when it does not. The automatic \
             choice picks between them from the estimated store size."
        );
    }

    let request = StoreRequest {
        indexed: indexdata_present,
        inject_prepass: options.inject_prepass,
        budget: route.budget,
        counts: route.counts,
        limited: route.limited,
    };
    let (nodes, shared) = match choose_store(input, &request, &AllWayRefs, host)? {
        StoreChoice::Ready(nodes, shared) => (nodes, shared),
        StoreChoice::OverBudget(over) => {
            note_rerouted(&over, host);
            let front = InputFront::open(input, options.direct_reads, host)?;
            return run_external(input, front, output, options, host, scratch);
        }
    };

    let join = JoinOptions {
        keep_untagged_nodes: options.keep_untagged_nodes,
        inject_prepass: options.inject_prepass,
        ignore_missing_nodes: options.ignore_missing_nodes,
        direct_reads: options.direct_reads,
        locations_on_ways,
    };
    let stats = run_join(
        input,
        &join,
        shared.as_ref(),
        |sets| {
            if indexdata_present {
                let target = Target {
                    output,
                    compression: options.compression,
                    backend: options.backend,
                    header: &options.header,
                };
                return write_indexed(input, &target, nodes, sets, &join, host, scratch);
            }
            // `validate` refuses `allow_unindexed` with `inject_prepass`,
            // so an unindexed input to inject into was refused above, and the
            // all-node store needs indexdata: neither reaches the decode-all
            // writer, which can attach no per-blob metadata.
            let SparseNodes::Referenced(referenced) = nodes else {
                return Err(Error::internal("all-node store requires indexed input"));
            };
            if options.inject_prepass {
                return Err(Error::internal("prepass injection requires indexed input"));
            }
            decode_all::write_output(
                input,
                output,
                referenced,
                sets.relation_member_nodes,
                options,
                host,
                scratch,
            )
        },
        host,
    )?;
    Ok(AddLocationsToWaysStats::of_sparse(
        &stats,
        options,
        indexdata_present,
    ))
}

/// Refuse to drop the untagged versions of a node alone, which would undo the
/// edits they stand for. To keep a node whole if any version of it is kept would
/// take a pass over all of them first.
fn refuse_partial_history(
    header: &crate::HeaderBlock,
    options: &AddLocationsToWaysOptions,
) -> Result<()> {
    if header.has_historical_information() && !options.keep_untagged_nodes {
        return Err(Error::invalid_argument(
            "the input PBF declares HistoricalInformation, so every node has to be kept: to drop \
             the versions of a node that have no tags could bring a deleted node back",
        ));
    }
    Ok(())
}

/// The external join, chosen up front or by the post-pass-0 recheck. It
/// applies the missing-location gate itself, as soon as stage 2 has counted.
fn run_external(
    input: &PinnedInput,
    front: InputFront<'_>,
    output: &crate::output::BoundOutput,
    options: &AddLocationsToWaysOptions,
    host: &crate::host::Entered<'_>,
    scratch: &crate::scratch::RunScratch,
) -> Result<AddLocationsToWaysStats> {
    let external = external::external_join_in(input, front, output, options, host, scratch)?;
    Ok(AddLocationsToWaysStats::of_external(&external, options))
}

/// Say why auto left sparse after pass 0 counted the exact store.
fn note_rerouted(over: &OverBudget, host: &crate::host::Entered<'_>) {
    crate::host::diag!(
        host.diagnostics,
        Note,
        "altw.auto_recheck",
        "auto re-routed to index type external: the exact sparse store of \
         {:.1} GB ({} referenced node IDs) plus {:.1} GB of \
         negative-ID sets exceeds {AUTO_STORE_BUDGET_PCT} % of the {:.1} GB \
         page-cache budget",
        over.store_bytes as f64 / 1e9,
        over.store_bytes / 8,
        over.extra_anon_bytes as f64 / 1e9,
        over.budget_bytes as f64 / 1e9,
    );
}

// Auto-select: sparse unless the input qualifies for external (sorted +
// indexed) AND the estimated sparse store exceeds a known page-cache budget.
// The threshold is relative to runtime RAM, never a hardcoded byte
// constant: the knee is defined by store-vs-cache, and a constant fitted
// to one host misroutes every other machine.
//
// Eligibility comes from the header and the first OsmData blob's indexdata,
// the same hint the sparse path's indexdata check reads from this front, so
// the two can never disagree (a header-only file is indexed to both; an
// extension frame before the data is skipped by both). Selection judges
// header claims, not blob payloads: a malformed data blob is the business
// of whichever pass reads it.
//
// Returns the backend and, when it is sparse chosen against a known budget
// on an input external could take, that budget for the check after pass 0.
fn auto_select_backend(
    input: &PinnedInput,
    front: &mut InputFront<'_>,
    allow_eager: bool,
    host: &crate::host::Entered<'_>,
) -> Result<(ResolvedBackend, SparseRoute)> {
    let sorted = front.is_sorted()?;
    let has_index = front.indexed()?;

    if !(sorted && has_index) {
        // External cannot run (it requires sorted + indexdata); no
        // estimate needed.
        crate::host::diag!(
            host.diagnostics,
            Note,
            "altw.auto_select",
            "auto-selected index type sparse (sorted={sorted}, indexed={has_index})"
        );
        return Ok((
            ResolvedBackend::Sparse,
            SparseRoute::for_eager(has_index && allow_eager, host),
        ));
    }

    // Both backends can run. The budget is probed first: when it cannot
    // justify leaving sparse, the estimate walk would decide nothing and is
    // skipped.
    let available = host.resources.memory_available();
    host.invocation.counter(
        "altw_auto_memory_available_bytes",
        available.map_or(-1, |b| i64::try_from(b).unwrap_or(i64::MAX)),
    );
    let Some(budget) = page_cache_budget_bytes(available) else {
        let why = match available {
            None => "available memory unknown".to_string(),
            Some(bytes) => format!(
                "{:.1} GB available does not exceed the {:.1} GB anon allowance",
                bytes as f64 / 1e9,
                AUTO_ANON_HEADROOM_BYTES as f64 / 1e9,
            ),
        };
        crate::host::diag!(
            host.diagnostics,
            Note,
            "altw.auto_select",
            "auto-selected index type sparse (sorted=true, indexed=true; {why}, so no \
             page-cache budget can justify the external index)"
        );
        return Ok((ResolvedBackend::Sparse, SparseRoute::unlimited()));
    };

    // Route on scale. The walk reads headers the selected backend will also
    // need, so it can warm those pages for the following pass rather than
    // adding another cold header walk.
    host.invocation.marker("ALTW_AUTO_ESTIMATE_WALK_START");
    let (counts, admitted) = walk_and_admit(input, host)?;
    host.invocation.marker("ALTW_AUTO_ESTIMATE_WALK_END");
    let store = counts.store_estimate;

    // An input the external join would refuse on its indexdata, or would
    // need its wide record for, runs sparse, which joins it, and is not
    // rechecked: there is nothing auto re-routes it to.
    if let Err(refusal) = &admitted {
        crate::host::diag!(
            host.diagnostics,
            Note,
            "altw.auto_select",
            "auto-selected index type sparse (sorted=true, indexed=true; auto does not \
             route this input to the external index: {refusal})"
        );
        return Ok((
            ResolvedBackend::Sparse,
            SparseRoute {
                budget: Some(budget),
                counts: Some(counts),
                limited: false,
            },
        ));
    }
    let chosen = route_sorted_indexed(store, budget);

    host.invocation.counter(
        "altw_auto_store_estimate_bytes",
        store.map_or(-1, |b| i64::try_from(b).unwrap_or(i64::MAX)),
    );
    host.invocation.counter(
        "altw_auto_cache_budget_bytes",
        i64::try_from(budget).unwrap_or(i64::MAX),
    );

    if let Some(store) = store {
        let rel = if chosen == ResolvedBackend::External {
            ">"
        } else {
            "<="
        };
        crate::host::diag!(
            host.diagnostics,
            Note,
            "altw.auto_select",
            "auto-selected index type {chosen} (store estimate {:.1} GB {rel} \
             {AUTO_STORE_BUDGET_PCT} % of {:.1} GB page-cache budget)",
            store as f64 / 1e9,
            budget as f64 / 1e9,
        );
    } else {
        crate::host::diag!(
            host.diagnostics,
            Note,
            "altw.auto_select",
            "auto-selected index type {chosen} (sorted=true, indexed=true; \
             store estimate unavailable)"
        );
    }
    Ok((
        chosen,
        SparseRoute {
            budget: Some(budget),
            counts: Some(counts),
            limited: true,
        },
    ))
}

/// Auto's one header walk: the store estimate, and whether the external join
/// would admit the input's indexdata, so auto never routes, up front or on the
/// recheck, to an engine that then refuses those claims. The inner refusal is
/// an answer, not a failure of the walk, which goes on past it and may still
/// find a blob without indexdata (a refusal of its own, ahead of any other)
/// or a broken frame.
fn walk_and_admit(
    input: &PinnedInput,
    host: &crate::host::Entered<'_>,
) -> Result<(NodeCounts, Result<()>)> {
    let mut admission = external::HeaderAdmission::new();
    let counts = count_nodes(input, |index| admission.observe(index), host)?;
    let admitted = if counts.store_estimate.is_none() {
        Err(crate::error::new_missing_indexdata(
            "an OsmData blob carries no indexdata",
        ))
    } else {
        admission.finish()
    };
    Ok((counts, admitted))
}

/// How a sparse run may choose its store.
struct SparseRoute {
    /// The page-cache budget the choice was made on, if it is known and
    /// anything still depends on it.
    budget: Option<u64>,
    counts: Option<NodeCounts>,
    /// Where auto could have chosen external: the exact store is judged
    /// against the same budget once pass 0 has counted it.
    limited: bool,
}

impl SparseRoute {
    fn unlimited() -> Self {
        Self {
            budget: None,
            counts: None,
            limited: false,
        }
    }

    fn for_eager(candidate: bool, host: &crate::host::Entered<'_>) -> Self {
        let budget = if candidate {
            page_cache_budget_bytes(host.resources.memory_available())
        } else {
            None
        };
        Self {
            budget,
            ..Self::unlimited()
        }
    }
}

/// Whether the estimated store exceeds [`AUTO_STORE_BUDGET_PCT`] of a known
/// page-cache budget. An estimate that is not available never does.
///
/// Widened, so that neither an extreme estimate, which sums claims, nor an
/// extreme budget can turn the verdict.
fn estimate_exceeds(store_bytes: Option<u64>, budget_bytes: u64) -> bool {
    store_bytes.is_some_and(|store| {
        u128::from(store) * 100 > u128::from(budget_bytes) * u128::from(AUTO_STORE_BUDGET_PCT)
    })
}

/// Pure routing decision for an input both backends can handle (sorted +
/// indexed), given a known page-cache budget. External iff the estimated
/// store exceeds [`AUTO_STORE_BUDGET_PCT`] of the budget. An unavailable
/// store estimate keeps sparse, the default before auto: external is
/// chosen only on positive evidence, since it imposes scratch-disk demand
/// the caller did not ask for.
fn route_sorted_indexed(store_bytes: Option<u64>, budget_bytes: u64) -> ResolvedBackend {
    if estimate_exceeds(store_bytes, budget_bytes) {
        ResolvedBackend::External
    } else {
        ResolvedBackend::Sparse
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::unwrap_in_result)]
mod tests {
    use super::{
        AUTO_ANON_HEADROOM_BYTES, AUTO_STORE_BUDGET_PCT, ResolvedBackend, page_cache_budget_bytes,
        route_sorted_indexed,
    };
    use super::{
        AddLocationsToWaysOptions, AddLocationsToWaysStats, LocationIndex, add_locations_to_ways,
    };
    use crate::block_builder::{BlockBuilder, MemberData};
    use crate::commands::way_locations::store_estimate_bytes;
    use crate::commands::way_locations::test_host::sparse_test_host;
    use crate::host::Host;
    use crate::write::HeaderBuilder;
    use crate::writer::{Compression, PbfWriter};
    use std::path::Path;
    use std::sync::atomic::Ordering::Relaxed;

    const GB: u64 = 1_000_000_000;

    fn write_eager_fixture(path: &Path, refs: &[i64]) {
        let mut writer = PbfWriter::to_path_sync(path, Compression::None).unwrap();
        writer
            .write_header(&HeaderBuilder::new().build().unwrap())
            .unwrap();
        let mut builder = BlockBuilder::new();
        // An identical duplicate, a genuine (0, 0), and an unreferenced
        // duplicate whose first coordinate is outside the domain.
        for (id, lat, lon) in [
            (-7, 201, -102),
            (-7, 201, -102),
            (0, 0, 0),
            (5, 910_000_000, 100),
            (5, 500, 200),
            (20, 900, 100),
        ] {
            builder.add_node(id, lat, lon, [], None);
        }
        writer
            .write_primitive_block_owned(builder.take_owned().unwrap().unwrap())
            .unwrap();
        builder.add_way(100, [("highway", "residential")], refs, None);
        writer
            .write_primitive_block_owned(builder.take_owned().unwrap().unwrap())
            .unwrap();

        // Indexed but interleaved: a way can refer to a later node blob.
        // The negative ID repeats across blobs, and ID 20 conflicts across
        // the overlapping ranges. The pair well above u32::MAX forces the
        // ID dictionary to keep full-width keys.
        for (id, lat, lon) in [(1 << 40, 505, 601), (-7, 201, -102), (20, 700, 100)] {
            builder.add_node(id, lat, lon, [("name", "retained")], None);
        }
        writer
            .write_primitive_block_owned(builder.take_owned().unwrap().unwrap())
            .unwrap();
        builder.add_relation(
            101,
            [],
            &[MemberData {
                id: crate::MemberId::Node(0),
                role: "member",
            }],
            None,
        );
        writer
            .write_primitive_block_owned(builder.take_owned().unwrap().unwrap())
            .unwrap();
        writer.flush().unwrap();
    }

    fn embed_fixture(
        host: &Host,
        input: &Path,
        output: &Path,
        keep_untagged_nodes: bool,
        inject_prepass: bool,
        ignore_missing_nodes: bool,
    ) -> crate::Result<AddLocationsToWaysStats> {
        embed_with(
            host,
            input,
            output,
            LocationIndex::Sparse,
            keep_untagged_nodes,
            inject_prepass,
            ignore_missing_nodes,
        )
    }

    fn embed_with(
        host: &Host,
        input: &Path,
        output: &Path,
        index: LocationIndex,
        keep_untagged_nodes: bool,
        inject_prepass: bool,
        ignore_missing_nodes: bool,
    ) -> crate::Result<AddLocationsToWaysStats> {
        let scratch = crate::scratch::RunScratch::create(input.parent().unwrap(), host).unwrap();
        let output =
            crate::output::Output::new(output, crate::output::Overwrite::Refuse, &host.diagnostics)
                .unwrap();
        add_locations_to_ways(
            input,
            output,
            scratch,
            &AddLocationsToWaysOptions {
                keep_untagged_nodes,
                index,
                inject_prepass,
                ignore_missing_nodes,
                compression: Compression::None,
                ..AddLocationsToWaysOptions::default()
            },
            host,
        )
    }

    #[test]
    fn all_node_sparse_output_matches_reference_selected_bytes() {
        let dir = crate::path_guard::tests::scratch();
        let input = dir.path().join("fixture.pbf");
        write_eager_fixture(&input, &[-7, 0, 1 << 40, -6, -6, -7]);
        for keep in [false, true] {
            let (eager_host, eager_mode) = sparse_test_host(Some(8 << 30));
            let (ranked_host, ranked_mode) = sparse_test_host(None);
            let eager = dir.path().join(format!("eager-{keep}.pbf"));
            let ranked = dir.path().join(format!("ranked-{keep}.pbf"));
            let eager_stats =
                embed_fixture(&eager_host, &input, &eager, keep, false, true).unwrap();
            let ranked_stats =
                embed_fixture(&ranked_host, &input, &ranked, keep, false, true).unwrap();
            assert_eq!(eager_mode.all_nodes.load(Relaxed), 1);
            assert!(!eager_mode.collected_refs.load(Relaxed));
            assert_eq!(ranked_mode.all_nodes.load(Relaxed), 0);
            assert!(ranked_mode.collected_refs.load(Relaxed));
            assert_eq!(eager_stats.missing_locations, 2);
            assert_eq!(
                eager_stats.missing_locations,
                ranked_stats.missing_locations
            );
            assert_eq!(eager_stats.nodes_written, if keep { 9 } else { 4 });
            assert_eq!(
                std::fs::read(eager).unwrap(),
                std::fs::read(ranked).unwrap()
            );
        }
    }

    /// The walk that rebuilds a node blob also stores its coordinates, the
    /// dropped nodes' included, scaled by the block's own framing.
    #[test]
    fn dropped_nodes_locate_ways_under_a_non_default_framing() {
        use crate::read::wire_fixtures::{Group, block, dense, field_varint};

        let dir = crate::path_guard::tests::scratch();
        let input = dir.path().join("framed.pbf");
        let mut writer = PbfWriter::to_path_sync(&input, Compression::None).unwrap();
        writer
            .write_header(&HeaderBuilder::new().sorted().build().unwrap())
            .unwrap();
        let mut nodes = block(
            &["", "k", "v"],
            &[Group {
                dense: Some(dense(
                    &[(1, 10, -20), (2, 30, 40), (3, -50, 60)],
                    &[0, 1, 2, 0, 0],
                )),
                ..Group::default()
            }],
        );
        // Granularity 1000, latitude offset 500 and longitude offset -300
        // nanodegrees.
        field_varint(&mut nodes, 17, 1000);
        field_varint(&mut nodes, 19, 500);
        field_varint(&mut nodes, 20, (-300_i64).cast_unsigned());
        writer.write_primitive_block(&nodes).unwrap();
        let mut builder = BlockBuilder::new();
        builder.add_way(100, [("highway", "residential")], &[1, 2, 3], None);
        writer
            .write_primitive_block_owned(builder.take_owned().unwrap().unwrap())
            .unwrap();
        writer.flush().unwrap();
        drop(writer);

        // The all-node store, then the referenced one.
        for memory in [Some(8 << 30), None] {
            let (host, _) = sparse_test_host(memory);
            let output = dir.path().join(format!("out-{}.pbf", memory.is_some()));
            let stats = embed_fixture(&host, &input, &output, false, false, false).unwrap();
            assert_eq!((stats.nodes_written, stats.nodes_dropped), (1, 2));
            let mut located = Vec::new();
            crate::ElementReader::open_in(output.as_path(), false, &host.entered())
                .unwrap()
                .for_each(|element| {
                    if let crate::Element::Way(way) = element {
                        located.extend(
                            way.node_locations().map(|at| {
                                (at.decimicro_lat().unwrap(), at.decimicro_lon().unwrap())
                            }),
                        );
                    }
                })
                .unwrap();
            assert_eq!(located, [(105, -203), (305, 397), (-495, 597)]);
        }
    }

    /// Pass 0's workers read way blobs as the header walk publishes them,
    /// long before the walk reaches an unindexed blob past them; the walk's
    /// partial-index refusal still decides the run, located at that blob.
    #[test]
    fn pass0_refuses_a_late_partial_index_after_workers_start() {
        let dir = crate::path_guard::tests::scratch();
        let input = dir.path().join("late-unindexed.pbf");
        let mut writer = PbfWriter::to_path_sync(&input, Compression::None).unwrap();
        writer
            .write_header(&HeaderBuilder::new().sorted().build().unwrap())
            .unwrap();
        let mut builder = BlockBuilder::new();
        builder.add_node(1, 100, 200, [], None);
        writer
            .write_primitive_block_owned(builder.take_owned().unwrap().unwrap())
            .unwrap();
        builder.add_way(10, [("highway", "residential")], &[1], None);
        let way = builder.take().unwrap().unwrap();
        // The tail lies beyond the scanner queue and the pool's channels.
        for _ in 0..2_048 {
            writer.write_primitive_block(way).unwrap();
        }
        writer.write_primitive_block_no_indexdata(way).unwrap();
        writer.flush().unwrap();
        drop(writer);

        let (host, mode) = sparse_test_host(None);
        let Err(err) = embed_fixture(
            &host,
            &input,
            &dir.path().join("out.pbf"),
            false,
            false,
            true,
        ) else {
            panic!("a late partial index refuses the run");
        };
        assert!(mode.collected_refs.load(Relaxed), "pass 0 ran");
        assert!(
            matches!(
                err.kind(),
                crate::error::ErrorKind::MissingIndexdata { partial: true, .. }
            ),
            "{err:?}"
        );
        assert_eq!(err.blob_index(), Some(2_050));
    }

    /// Prepass injection needs the IDs pass 0 finds, so memory for every node
    /// never skips it. Explicit sparse asks for no budget then; auto has one,
    /// from choosing sparse, and must not spend it on the all-node store.
    #[test]
    fn sparse_prepass_collects_refs_even_with_memory_for_all_nodes() {
        let dir = crate::path_guard::tests::scratch();
        let input = dir.path().join("fixture.pbf");
        write_eager_fixture(&input, &[-7, 0, -7]);
        let (host, mode) = sparse_test_host(Some(8 << 30));
        embed_fixture(
            &host,
            &input,
            &dir.path().join("prepass.pbf"),
            true,
            true,
            false,
        )
        .unwrap();
        assert!(mode.collected_refs.load(Relaxed));
        assert_eq!(mode.all_nodes.load(Relaxed), 0);

        let sorted = dir.path().join("sorted.pbf");
        let mut writer = PbfWriter::to_path_sync(&sorted, Compression::None).unwrap();
        writer
            .write_header(&HeaderBuilder::new().sorted().build().unwrap())
            .unwrap();
        let mut builder = BlockBuilder::new();
        for id in 1..=3 {
            builder.add_node(id, 100, 200, [], None);
        }
        writer
            .write_primitive_block_owned(builder.take_owned().unwrap().unwrap())
            .unwrap();
        for (id, refs) in [(10, [1, 2]), (11, [2, 3])] {
            builder.add_way(id, [("highway", "residential")], &refs, None);
        }
        writer
            .write_primitive_block_owned(builder.take_owned().unwrap().unwrap())
            .unwrap();
        writer.flush().unwrap();
        drop(writer);

        let (host, mode) = sparse_test_host(Some(32 * GB));
        let output = dir.path().join("auto-prepass.pbf");
        embed_with(
            &host,
            &sorted,
            &output,
            LocationIndex::Auto,
            true,
            true,
            false,
        )
        .unwrap();
        assert!(mode.collected_refs.load(Relaxed));
        assert_eq!(mode.all_nodes.load(Relaxed), 0);
        let mut pinned = Vec::new();
        crate::ElementReader::open_in(output.as_path(), false, &host.entered())
            .unwrap()
            .for_each(|element| {
                if let crate::Element::Way(way) = element {
                    pinned.push(way.shared_node_pins().is_some());
                }
            })
            .unwrap();
        assert_eq!(pinned, [true, true], "node 2 is shared by both ways");
    }

    /// A file without ways has an empty store, so even a node count far
    /// over any budget keeps sparse; with ways every node is charged.
    #[test]
    fn wayless_input_estimates_an_empty_store() {
        let budget = 8 * GB;
        let nodes = 10 * GB;
        assert_eq!(store_estimate_bytes(nodes, false), 0);
        assert_eq!(
            route_sorted_indexed(Some(store_estimate_bytes(nodes, false)), budget),
            ResolvedBackend::Sparse
        );
        assert_eq!(
            route_sorted_indexed(Some(store_estimate_bytes(nodes, true)), budget),
            ResolvedBackend::External
        );
    }

    /// The store sizes and budget below are the measured pair the threshold
    /// was chosen between: the smaller store ran linear on sparse, the larger
    /// thrashed. The measurements live in `reference/performance/add-locations-to-ways.md`; these
    /// values are fixed test inputs, not a claim about today's datasets.
    #[test]
    fn route_reproduces_the_measured_grid() {
        let budget = 25 * GB;
        assert_eq!(
            route_sorted_indexed(Some(18_750_000_000), budget),
            ResolvedBackend::Sparse,
            "north-america-shaped store must route sparse"
        );
        assert_eq!(
            route_sorted_indexed(Some(28_940_000_000), budget),
            ResolvedBackend::External,
            "europe-shaped store must route external"
        );
    }

    /// Known memory above the allowance routes on the store; unknown memory,
    /// or memory at or below the allowance, yields no budget, which
    /// `auto_select_backend` turns into sparse without an estimate walk.
    #[test]
    fn budget_follows_available_memory() {
        let store = Some(18_750_000_000);
        for (memory, expected) in [
            (32 * GB, ResolvedBackend::Sparse),
            (8 * GB, ResolvedBackend::External),
            (AUTO_ANON_HEADROOM_BYTES + 1, ResolvedBackend::External),
        ] {
            let budget = page_cache_budget_bytes(Some(memory)).expect("above the allowance");
            assert_eq!(route_sorted_indexed(store, budget), expected, "{memory}");
        }
        for memory in [None, Some(0), Some(AUTO_ANON_HEADROOM_BYTES)] {
            assert_eq!(
                page_cache_budget_bytes(memory),
                None,
                "{memory:?} cannot justify leaving sparse"
            );
        }
        assert_eq!(
            page_cache_budget_bytes(Some(AUTO_ANON_HEADROOM_BYTES + 1)),
            Some(1)
        );
    }

    #[test]
    fn route_threshold_is_strictly_greater_than() {
        let budget = 10 * GB;
        let threshold = budget * AUTO_STORE_BUDGET_PCT / 100;
        assert_eq!(
            route_sorted_indexed(Some(threshold), budget),
            ResolvedBackend::Sparse,
            "exactly at the threshold stays sparse"
        );
        assert_eq!(
            route_sorted_indexed(Some(threshold + 1), budget),
            ResolvedBackend::External,
            "one byte over the threshold routes external"
        );
    }

    /// An unknown store keeps sparse: external is chosen only on positive
    /// evidence.
    #[test]
    fn route_unknown_store_keeps_sparse() {
        assert_eq!(route_sorted_indexed(None, 25 * GB), ResolvedBackend::Sparse);
        assert_eq!(route_sorted_indexed(None, 1), ResolvedBackend::Sparse);
    }

    #[test]
    fn route_survives_extreme_inputs_without_overflow() {
        assert_eq!(
            route_sorted_indexed(Some(u64::MAX), 25 * GB),
            ResolvedBackend::External,
            "a store big enough to overflow the pct math must not wrap \
             into a sparse verdict"
        );
        assert_eq!(
            route_sorted_indexed(Some(u64::MAX), u64::MAX),
            ResolvedBackend::External,
            "nor may a budget as extreme"
        );
        assert_eq!(
            route_sorted_indexed(Some(0), 1),
            ResolvedBackend::Sparse,
            "zero store is never greater-than"
        );
    }
}
