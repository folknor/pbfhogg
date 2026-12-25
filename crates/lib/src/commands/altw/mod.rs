//! Embed node coordinates in ways. Equivalent to `osmium add-locations-to-ways`.

mod decode_all;
pub mod external;

use std::convert::Infallible;
use std::str::FromStr;

use crate::commands::header_overrides::HeaderOverrides;
use crate::commands::input_front::InputFront;
use crate::commands::way_locations::{
    JoinOptions, NodeCounts, OverBudget, SparseNodes, StoreChoice, StoreLimit, StoreRequest,
    Target, choose_store, count_nodes, estimate_exceeds, page_cache_budget_bytes, run_join,
    write_indexed,
};
use crate::error::{Error, Result};
use crate::read::input::{InputSource, PinnedInput};
use crate::tunables::{AUTO_ANON_HEADROOM_BYTES, AUTO_STORE_BUDGET_PCT};
use crate::write::WriteOptions;

pub use crate::commands::way_locations::Stats;

/// Strategy for storing node coordinates during add-locations-to-ways.
///
/// `Auto` is the default. It runs sparse, the default before it, unless it
/// has a known page-cache budget that the estimated sparse store exceeds:
/// when the budget is unknown (every non-Linux target among others), or the
/// available memory does not exceed the sparse run's fixed anon allowance,
/// it keeps sparse rather than imposing external's scratch-disk demand on a
/// caller who never asked for it. The routing threshold is a chosen point
/// between two measured inputs, not a fitted crossover; see
/// `reference/pipeline.md`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum IndexType {
    /// Rank-indexed flat sparse array, sized at `referenced.total_count() * 8`
    /// bytes. Workers store coordinates with relaxed `AtomicU64` mmap stores
    /// at byte offset `RankedIdSet::numeric_rank_if_set(node_id) << 3` (not pwrites, so no
    /// syscall per tuple). Works on any PBF. Runtime and page-cache behavior
    /// depend on the input and host; see `reference/performance/add-locations-to-ways.md` for
    /// measurements.
    Sparse,
    /// External join via double radix permutation. Uses bounded working
    /// memory and sequential I/O, and requires sorted input with indexdata.
    /// Its temporary-disk demand depends on the input; see
    /// `reference/performance/add-locations-to-ways.md` for measurements.
    External,
    /// Selects a backend at runtime (the default). Unsorted or unindexed
    /// input uses sparse. For sorted, indexed input, external is selected
    /// when the estimated sparse store exceeds a fixed share of the
    /// page-cache budget; when the budget is unknown, or the available
    /// memory does not exceed the sparse run's anon allowance, sparse is
    /// kept and the store estimate is skipped. An input whose indexdata
    /// the external join would refuse runs sparse; a sparse choice against
    /// a known budget is judged again on the exact store after the first
    /// pass, and may switch to external there. See `reference/pipeline.md`
    /// for the routing rule and `reference/performance/add-locations-to-ways.md` for measurements.
    #[default]
    Auto,
}

/// Configuration for [`add_locations_to_ways`].
#[derive(Clone, Copy, Debug)]
pub struct AltwOptions {
    pub keep_untagged_nodes: bool,
    /// Output compression, backend and the shared input flags. The sparse
    /// path's output pass prefers the parallel writer, so a `Buffered`
    /// backend builds `PbfWriter::to_path_parallel` there; the external
    /// join's final stage uses the backend as given.
    pub write: WriteOptions,
    pub index_type: IndexType,
    /// Emit the private WayMembers-v1 and SharedNodePins-v1 prepass metadata.
    pub inject_prepass: bool,
    /// Accept ways whose node references cannot be resolved, filling the
    /// unresolved vertices with `(0, 0)`.
    ///
    /// Off by default. A `(0, 0)` filler is Null Island, a real coordinate
    /// off the coast of Ghana, so an unresolved reference written that way is
    /// indistinguishable from a genuine one and silently relocates geometry.
    /// Absence is not zero: with this off, an input that cannot be fully
    /// resolved is refused rather than quietly degraded. Matches osmium's
    /// `--ignore-missing-nodes` in name and in default.
    pub ignore_missing_nodes: bool,
}

impl AltwOptions {
    /// Refuse option combinations in which `force` can never take effect,
    /// before any input is opened. [`add_locations_to_ways`] calls it first.
    ///
    /// - A requested external index needs indexdata (its ID bucket ranges come
    ///   from per-blob indexdata), so on an unindexed input it refuses and on
    ///   an indexed one `force` does nothing. `IndexType::Auto` routes an
    ///   unindexed input to sparse, so `force` stays meaningful there.
    /// - `inject_prepass` attaches per-blob WayMembers metadata, which the
    ///   decode-all fallback cannot do, so it needs indexdata too.
    ///
    /// # Errors
    ///
    /// `InvalidArgument` naming the refused combination.
    pub fn validate(&self) -> Result<()> {
        if !self.write.force {
            return Ok(());
        }
        if self.index_type == IndexType::External {
            return Err(Error::invalid_argument(
                "add-locations-to-ways: force has no effect with the external index, \
                 which requires indexed input because its ID bucket ranges come from \
                 per-blob indexdata",
            ));
        }
        if self.inject_prepass {
            return Err(Error::invalid_argument(
                "add-locations-to-ways: force has no effect with inject_prepass, which \
                 requires indexed input because the decode-all fallback cannot attach \
                 per-blob WayMembers metadata",
            ));
        }
        Ok(())
    }
}

/// Parse error for [`IndexType`].
#[derive(Debug, Clone)]
pub struct ParseIndexTypeError(String);

impl std::fmt::Display for ParseIndexTypeError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for ParseIndexTypeError {}

impl FromStr for IndexType {
    type Err = ParseIndexTypeError;

    fn from_str(s: &str) -> std::result::Result<Self, Self::Err> {
        match s {
            "sparse" => Ok(Self::Sparse),
            "external" => Ok(Self::External),
            "auto" => Ok(Self::Auto),
            // Keep this rejected spelling in the public parser. Removing it
            // changes the observable error for downstream callers that still
            // submit the old value. The diagnostic preserves the measured
            // pointer to sparse, and the CLI delegates here so its advice stays
            // aligned with the library parser.
            "dense" => Err(ParseIndexTypeError(
                "index type 'dense' was removed in favor of 'sparse'. Sparse \
                 (rank-indexed flat) is faster than dense at every measured \
                 scale and works in regimes dense doesn't. Use 'sparse' \
                 instead."
                    .to_string(),
            )),
            _ => Err(ParseIndexTypeError(format!(
                "unknown index type '{s}': expected 'sparse', 'external', or 'auto'"
            ))),
        }
    }
}

impl std::fmt::Display for IndexType {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Sparse => f.write_str("sparse"),
            Self::External => f.write_str("external"),
            Self::Auto => f.write_str("auto"),
        }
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

/// Embed node coordinates into ways.
///
/// Build a node coordinate index, then write the ways with their coordinates.
/// Sparse ALTW first collects way references when the all-node store does
/// not fit the page-cache budget, or when prepass metadata is requested.
///
/// If `keep_untagged_nodes` is false, nodes with zero tags are omitted from
/// the output (their coordinates are still used for ways).
///
/// The input is read in several passes, so it must be a regular file
/// (`InvalidArgument` otherwise), and is pinned for the run
/// (see [`InputSource::pin`]): a path is pinned here, a caller's
/// [`PinnedInput`] is used as it is. Where a later open cannot reach the
/// pinned file, an input replaced mid-run fails with `InputReplaced`.
pub fn add_locations_to_ways<'a>(
    input: impl Into<InputSource<'a>>,
    output: impl crate::output::BindOutput,
    options: &AltwOptions,
    overrides: &HeaderOverrides,
    host: &crate::host::Host,
    scratch: crate::scratch::RunScratch,
) -> Result<Stats> {
    let host = &host.enter()?;
    let output = crate::output::bind_unissued(output, &host.invocation)?;
    host.invocation.check()?;
    let result = add_locations_to_ways_to(input, &output, options, overrides, host, &scratch)?;
    drop(scratch);
    output.publish()?;
    Ok(result)
}

/// [`add_locations_to_ways`] writing to a borrowed output it does not publish.
#[cfg_attr(feature = "hotpath", hotpath::measure)]
pub(crate) fn add_locations_to_ways_to<'a>(
    input: impl Into<InputSource<'a>>,
    output: &crate::output::BoundOutput,
    options: &AltwOptions,
    overrides: &HeaderOverrides,
    host: &crate::host::Entered<'_>,
    scratch: &crate::scratch::RunScratch,
) -> Result<Stats> {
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
    // `way_locations::passthrough::build_schedule`). The reference-selected
    // sparse store and the external join check scratch space once their first
    // pass has the counts needed to size it.
    let mut front = InputFront::open(input, options.write.direct_reads, host)?;
    // Auto-select: sparse unless the input qualifies for external AND a
    // known page-cache budget is exceeded by the estimated store (see
    // IndexType::Auto).
    let allow_eager = !options.inject_prepass;
    let (backend, route) = match options.index_type {
        IndexType::Sparse => (
            ResolvedBackend::Sparse,
            SparseRoute::for_eager(front.indexed()? && allow_eager, host),
        ),
        IndexType::External => (ResolvedBackend::External, SparseRoute::unlimited()),
        IndexType::Auto => auto_select_backend(input, &mut front, allow_eager, host)?,
    };

    // External join has its own pipeline - dispatch early.
    if backend == ResolvedBackend::External {
        return run_external(input, front, output, options, overrides, host, scratch);
    }

    let indexdata_present = front.require_indexdata(
        options.write.force,
        "input PBF has no blob-level indexdata. Without indexdata, every blob must be \
         decompressed and re-encoded (significantly slower).",
        host,
    )?;

    // Suggest external index for sorted indexed PBFs on *explicit* sparse
    // selection only. When auto resolved to sparse it has already explained
    // why on stderr (the store fits, or no budget could justify external);
    // hinting external there would contradict that note.
    let hint_external =
        options.index_type == IndexType::Sparse && indexdata_present && front.is_sorted()?;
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
        direct_reads: options.write.direct_reads,
        indexed: indexdata_present,
        inject_prepass: options.inject_prepass,
        budget: route.budget,
        counts: route.counts,
        limit: route.limit,
    };
    let (nodes, shared) = match choose_store(input, &request, host)? {
        StoreChoice::Ready(nodes, shared) => (nodes, shared),
        StoreChoice::OverBudget(over) => {
            note_rerouted(&over, host);
            let front = InputFront::open(input, options.write.direct_reads, host)?;
            return run_external(input, front, output, options, overrides, host, scratch);
        }
    };

    let join = JoinOptions {
        keep_untagged_nodes: options.keep_untagged_nodes,
        inject_prepass: options.inject_prepass,
        ignore_missing_nodes: options.ignore_missing_nodes,
        write: options.write,
    };
    run_join(
        input,
        &join,
        shared.as_ref(),
        |sets| {
            if indexdata_present {
                let target = Target::<Infallible>::Pbf(output);
                return write_indexed(input, target, nodes, sets, &join, overrides, host, scratch);
            }
            // `AltwOptions::validate` refuses `force` with `inject_prepass`,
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
                options.keep_untagged_nodes,
                sets.relation_member_nodes,
                &options.write,
                overrides,
                host,
                scratch,
            )
        },
        host,
    )
}

/// The external join, chosen up front or by the post-pass-0 recheck. It
/// applies the missing-location gate itself, as soon as stage 2 has counted.
fn run_external(
    input: &PinnedInput,
    front: InputFront<'_>,
    output: &crate::output::BoundOutput,
    options: &AltwOptions,
    overrides: &HeaderOverrides,
    host: &crate::host::Entered<'_>,
    scratch: &crate::scratch::RunScratch,
) -> Result<Stats> {
    external::external_join_in(input, front, output, options, overrides, host, scratch)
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
        over.referenced.unwrap_or_default(),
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
                limit: StoreLimit::None,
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
            limit: StoreLimit::Exact,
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
    /// [`StoreLimit::Exact`] where auto could have chosen external: the exact
    /// store is judged against the same budget once pass 0 has counted it.
    limit: StoreLimit,
}

impl SparseRoute {
    fn unlimited() -> Self {
        Self {
            budget: None,
            counts: None,
            limit: StoreLimit::None,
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
    use super::{AltwOptions, IndexType, add_locations_to_ways};
    use crate::block_builder::{BlockBuilder, HeaderBuilder, MemberData};
    use crate::commands::way_locations::store_estimate_bytes;
    use crate::commands::way_locations::test_host::sparse_test_host;
    use crate::host::Host;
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
    ) -> crate::Result<super::Stats> {
        embed_with(
            host,
            input,
            output,
            IndexType::Sparse,
            keep_untagged_nodes,
            inject_prepass,
            ignore_missing_nodes,
        )
    }

    fn embed_with(
        host: &Host,
        input: &Path,
        output: &Path,
        index_type: IndexType,
        keep_untagged_nodes: bool,
        inject_prepass: bool,
        ignore_missing_nodes: bool,
    ) -> crate::Result<super::Stats> {
        let scratch = crate::scratch::RunScratch::create(input.parent().unwrap(), host).unwrap();
        let output =
            crate::output::Output::new(output, crate::output::Overwrite::Refuse, &host.diagnostics)
                .unwrap();
        add_locations_to_ways(
            input,
            output,
            &AltwOptions {
                keep_untagged_nodes,
                write: crate::write::WriteOptions::from_flags(
                    Compression::None,
                    false,
                    false,
                    false,
                ),
                index_type,
                inject_prepass,
                ignore_missing_nodes,
            },
            &super::HeaderOverrides::default(),
            host,
            scratch,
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
        embed_with(&host, &sorted, &output, IndexType::Auto, true, true, false).unwrap();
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
            "a store big enough to overflow the pct math must saturate \
             toward external, never wrap into a sparse verdict"
        );
        assert_eq!(
            route_sorted_indexed(Some(0), 1),
            ResolvedBackend::Sparse,
            "zero store is never greater-than"
        );
    }
}
