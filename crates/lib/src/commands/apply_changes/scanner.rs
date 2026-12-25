//! Descriptor-first scanner: `HeaderWalker`-driven blob metadata emission.
//!
//! The scanner opens the run's pinned base PBF via `HeaderWalker`, walks
//! blob headers in file order, and emits one [`BlobDescriptor`] per OsmData blob to
//! one of two channels based on the overlap check:
//!
//! - **No overlap + indexed**: fast-path. Routed as
//!   [`ScannedBlob::Passthrough`] either directly to the drain (when the
//!   output backend supports `copy_file_range`) or to the worker pool
//!   (under `--direct-io`, workers pread the full frame and emit
//!   `DrainItem::OwnedBytes`).
//! - **Overlap candidate / unindexed**: routed as
//!   [`ScannedBlob::Candidate`] to the worker pool for decompress +
//!   precise check + rewrite.
//!
//! ## Node→way barrier under `--locations-on-ways`
//!
//! Workers extract coords from node blobs opportunistically during the
//! node phase. At the first way or relation descriptor the scanner sends
//! the drain its node boundary and blocks until the drain has merged the
//! per-worker coord maps into `Arc<loc_map>`, published it and signalled
//! back over the barrier channel; it then dispatches that descriptor and
//! every later one as it walks, so way work starts at publication and
//! nothing is buffered. A drain that closes the channel instead (it refused
//! the run at the barrier, or failed) ends the walk there. Barrier
//! ownership is **scanner-side** (not drain-side) so that no way descriptor
//! reaches a worker before every node blob before it has been processed and
//! its coordinates merged into the published map. (A worker may still be
//! returning from sending its last node item, and a late node, below, can
//! run beside way workers; neither adds to the map.)
//!
//! A node descriptor walked after the boundary (a base whose header claims
//! sorted order but has a node blob after a way) is only ever walked after
//! publication, so it never contributes to the map: either the drain's
//! missing-node refusal has already failed the run at the barrier, or the
//! drain's output-order guard refuses the node when it reaches it, since
//! its seq follows the way or relation item that triggered the boundary.

use std::sync::mpsc;

use crate::ElementKind;
use crate::blob::BlobKind;
use crate::error::Result;
use crate::read::header_walker::HeaderWalker;
use crate::read::input::PinnedInput;

use super::descriptor::{BlobDescriptor, DrainItem, DrainMessage, Route, ScannedBlob};
use super::window::WindowAdmit;
use crate::osc::sorted::SortedDiff;

/// Scanner channel configuration. Which channels are populated depends
/// on the output backend: on the `Route::Splice` route (splice-capable
/// backends) the drain sender receives fast-path `DrainItem::CopyRange`
/// directly; on `Route::Owned` (`--direct-io`) every passthrough descriptor
/// routes through `candidate_tx` to a pread helper instead.
pub(super) struct ScannerChannels {
    /// Candidate descriptors (overlap candidates requiring worker
    /// decompress + precise check, plus passthrough descriptors under
    /// `--direct-io` where workers pread the full frame).
    pub candidate_tx: mpsc::SyncSender<ScannedBlob>,
    /// Where untouched blobs go. `Splice` carries the fast-path drain
    /// sender; `Owned` has none, and all passthroughs route through
    /// `candidate_tx`.
    pub route: Route<super::descriptor::DrainTx>,
}

/// The scanner's share of `--locations-on-ways`: the node→way barrier's two
/// channel ends and the refresh routing rule. Built with the workers' and the
/// drain's shares by `rewrite::wire_locations`, so either all of it is there
/// or the mode is off.
pub(super) struct ScannerLocations {
    /// The OSC creates or modifies a node, so any way may hold a stale
    /// inline coordinate: every indexed way blob goes to the workers to be
    /// searched (`refresh.rs`), not only those whose range meets the diff.
    pub refresh_ways: bool,
    /// The node IDs still needed from the base, in plain signed numeric
    /// order (`NodeLocationIndex::requested`). An indexed node blob goes to
    /// a worker for coordinates only when its claimed range holds one.
    pub requested: Vec<i64>,
    /// Drain → scanner signal. The drain sends one unit value after it has
    /// processed the last node blob and published the merged `Arc<loc_map>`,
    /// and keeps its sender until it returns, so a closed channel means the
    /// drain has failed.
    pub barrier_rx: mpsc::Receiver<()>,
    /// The scanner's own sender on the drain channel, for its one
    /// [`DrainMessage::NodeBoundary`], on both routes. Sent at the first
    /// non-node descriptor or at EOF, so the drain knows when to merge
    /// `CoordSlots` and publish `Arc<loc_map>` without needing a way item to
    /// trigger the transition. Owned by the scanner and dropped with it, so
    /// it never keeps the drain channel open past the scanner's exit.
    pub boundary_tx: super::descriptor::DrainTx,
}

/// Scanner configuration + I/O channels.
pub(super) struct ScannerConfig<'a> {
    /// The run's pinned base; the walker opens its own description of it.
    pub base: &'a PinnedInput,
    /// Walk the base `O_DIRECT` (the run's `direct_reads`; ignored in a
    /// build without `linux-direct-io`, as every direct read is).
    #[cfg_attr(
        not(feature = "linux-direct-io"),
        allow(dead_code, reason = "read only by the direct walk")
    )]
    pub direct_reads: bool,
    pub diff: &'a SortedDiff,
    /// `Some` under `--locations-on-ways`, which enables the node→way
    /// barrier: at the first way or relation descriptor the scanner sends its
    /// node boundary, waits for the drain's signal that `Arc<loc_map>` is
    /// published, then dispatches it and every later descriptor.
    pub locations: Option<ScannerLocations>,
    pub channels: ScannerChannels,
    /// One token per seq, taken before dispatch and returned by the drain
    /// once it has processed that seq (`window.rs`).
    pub window: WindowAdmit,
    /// Opened by the worker pool once every worker exists: a buffered walk
    /// starts its header helpers then. Never waited on.
    pub helpers: std::sync::Arc<crate::read::header_walker::Admission>,
}

/// Run the scanner to completion. Returns the number of OsmData
/// descriptors emitted (matching what the drain should ultimately see).
///
/// On error, closes its output channels by returning - workers and drain
/// will see `Disconnected` on their reads and exit.
///
/// The walk opens its own description of the base: buffered
/// (`HeaderWalker::open`, `FADV_RANDOM`), or `O_DIRECT` under direct reads
/// (`HeaderWalker::open_direct`). An open failure returns before any
/// descriptor is dispatched, closing the channels the same way.
#[cfg_attr(feature = "hotpath", hotpath::measure)]
pub(super) fn run_scanner(cfg: ScannerConfig<'_>, host: &crate::host::Entered<'_>) -> Result<u64> {
    // The span starts before the walker's open, as it always has.
    host.invocation.marker("MERGE_SCANNER_START");
    #[cfg(feature = "linux-direct-io")]
    if cfg.direct_reads {
        let mut walker = HeaderWalker::open_direct(cfg.base, host)?.skipping_tagdata();
        return scan(&mut walker, cfg, host);
    }
    // Nothing downstream reads the input's tagdata: a passthrough copies the
    // whole frame (header included) and a rewrite derives its own.
    let mut walker = HeaderWalker::open(cfg.base, host)?.skipping_tagdata();
    // Header helpers once the worker pool has opened their admission: this
    // thread starts before the pool, so a helper started at once could take
    // a worker's place.
    let helpers = std::sync::Arc::clone(&cfg.helpers);
    walker.with_header_helpers_when(&host.invocation, &helpers, |walker| scan(walker, cfg, host))
}

/// [`run_scanner`]'s walk over an opened walker, whatever its transport.
#[allow(clippy::too_many_lines)]
fn scan(
    walker: &mut impl crate::read::header_walker::WalkHeaders,
    cfg: ScannerConfig<'_>,
    host: &crate::host::Entered<'_>,
) -> Result<u64> {
    // Destructure so clippy sees us taking ownership of the channels,
    // which matters: the SyncSenders dropping at scanner exit is what
    // signals end-of-input to the worker pool and drain.
    let ScannerConfig {
        base: _,
        direct_reads: _,
        diff,
        locations,
        channels,
        mut window,
        helpers: _,
    } = cfg;
    let refresh_ways = locations.as_ref().is_some_and(|l| l.refresh_ways);
    // The fast-path sender, present exactly on the splice route. Borrowed by
    // each `ScannerEmit::Drain` so an item can only be built where there is a
    // drain channel to send it on.
    let splice_tx = match &channels.route {
        Route::Splice(drain_tx) => Some(drain_tx),
        Route::Owned => None,
    };

    // A partially indexed base is refused at the blob that shows it, as by
    // every command-input walk. Descriptors already dispatched are discarded
    // with the run, whose output is never published.
    let mut seq: u64 = 0;
    // Under --locations-on-ways the scanner waits for the drain's signal at
    // the first way or relation descriptor (or at EOF when there is none),
    // so nothing past the node phase is dispatched before the map is
    // published, and nothing is held either: the descriptor that triggered
    // the wait is dispatched as soon as it ends, and every later one as it
    // is walked. Before the boundary is sent the drain cannot signal (it
    // needs the boundary to know the node phase is complete), and after
    // the wait it has no second signal to send, so the per-descriptor poll
    // below only watches for a closed channel: the drain has returned an
    // error, and walking on would only delay it.
    let mut barrier_signalled = false;
    let mut max_item_bytes_fastpath: usize = 0;
    let mut max_item_bytes_slowpath: usize = 0;
    // Tracks the seq of the most recently emitted Node descriptor, from
    // which the node boundary sent to the drain at the node→way transition
    // (or at EOF if no way blobs exist) is derived.
    let mut last_node_seq: Option<u64> = None;

    // loop-ends: one blob header per pass, ending at EOF; its blocking
    // points are channel sends and the barrier receive
    loop {
        // Test-only: once the barrier has released the walk, hold here
        // before reading the next header until the drain has begun
        // processing an item past the node phase, so a test can prove way
        // work starts before the walk ends.
        #[cfg(pbfhogg_test_hooks)]
        if barrier_signalled {
            host.invocation
                .faults()
                .before_apply_changes_walk_after_release();
        }
        let Some(meta) = walker.next_header()? else {
            break;
        };
        // Skip OsmHeader - `apply_changes_to` reads it separately during setup.
        if meta.blob_type != BlobKind::OsmData {
            continue;
        }
        #[cfg(pbfhogg_test_hooks)]
        host.invocation.faults().on_apply_changes_header_walked();

        // Derive element kind and id_range from indexdata when present.
        // Under --force (no indexdata), route unconditionally to the
        // worker pool; workers will fill in kind + id_range after
        // decompress + scan.
        let (kind, id_range, has_indexdata) = match meta.index.as_ref() {
            Some(idx) => (idx.kind, Some((idx.min_id, idx.max_id)), true),
            None => (ElementKind::Node, None, false), // kind placeholder - workers correct it
        };

        let blob_offset = usize::try_from(meta.data_offset - meta.frame_start).map_err(|_| {
            walker.locate_meta(
                &meta,
                crate::Error::invalid_data(
                    "blob header too large to fit in usize - malformed PBF?",
                ),
            )
        })?;

        let descriptor = BlobDescriptor {
            seq,
            blob_index: meta.blob_index,
            frame_start: meta.frame_start,
            frame_len: meta.frame_size,
            blob_offset,
            data_size: meta.data_size,
            kind,
            id_range,
            index: meta.index,
        };

        // Routing decision: fast-path only available when we have
        // indexdata AND the range doesn't overlap the diff. Otherwise
        // slow-path. Under `--direct-io`, the splice fast-path is
        // unavailable and passthroughs are routed through workers.
        //
        // Under `--locations-on-ways`, a node blob whose claimed range may
        // hold a node an OSC way still needs from the base CANNOT take the
        // splice fast-path: a worker decompresses it to extract coordinates
        // for the barrier merge, even when the diff misses it. Every other
        // node blob routes as without the mode: spliced or passed through
        // unopened when the diff misses it, so its coordinates are not
        // judged. The `i32` conversion check covers every node of a blob
        // the run decodes, as in every command (CORRECTNESS.md, "Coordinate
        // domain checks"). The request test is exact numeric membership;
        // edit overlap stays the canonical `range_overlaps` below. Every
        // occurrence of a requested ID is inside its blob's claimed range,
        // so duplicate records of it all reach extraction and its conflict
        // checks. The one-way Denmark probe reduced node decodes from 6,562
        // to one (reference/performance/apply-changes.md). Relation blobs
        // are eligible for the splice fast-path under LOW, and way blobs
        // are when the OSC changes no node (see the last paragraph).
        //
        // The claimed range is believed here as it is for edits: a forged
        // range can hide a requested node's record, which the barrier then
        // reports missing unless another copy resolves it, or one of two
        // conflicting records of it (reference/indexdata-trust.md).
        //
        // "Node" here is an indexdata claim, not an observed payload kind.
        // A node blob mislabelled Way/Relation can bypass extraction (via
        // CopyRange or owned passthrough) and is placed after the coordinate
        // barrier. Pending location mode only guards rewritten ways; it
        // cannot validate these routes. Checking just candidate workers
        // would leave both passthrough routes unchecked. Rejecting dishonest
        // kinds requires payload verification before scanner routing and
        // barrier placement, including non-overlapping way/relation claims.
        // Keep that a deliberate indexdata trust-policy change: the measured
        // descriptor-first path avoids reading/decompressing those bodies,
        // and kind verification alone would still trust forged ID ranges.
        //
        // The range is believed the same way: an indexed blob whose claimed
        // range misses the diff is spliced unchanged, so an understated
        // range carries the blob past a modify or delete aimed at one of its
        // elements. Claims are believed, not verified, and a file whose
        // claims lie is outside the contract (reference/indexdata-trust.md);
        // `check --index` is the verifier.
        //
        // Under `--locations-on-ways` with node creates or modifies in the OSC, way blobs
        // cannot be spliced unseen either: a moved node makes stale every way
        // using it, and the OSC need not touch the way. Workers decompress
        // each one and pass it through unchanged unless a way in it is stale
        // (`refresh.rs`). Like the node rule, this rests on the kind claim; a
        // way blob labelled otherwise is not searched. A persistent reverse
        // node-to-way index that would narrow this search to the dependent
        // blobs was priced and declined: its break-even is about 470 ms per
        // Germany apply before persistence, and osmium, the reference,
        // decodes every base way (reference/performance/apply-changes.md,
        // "Requested node-blob routing in location mode").
        let node_requested = matches!(kind, ElementKind::Node)
            && locations.as_ref().is_some_and(|l| {
                id_range.is_none_or(|(min, max)| {
                    super::node_locations::requests_in(&l.requested, min, max)
                })
            });
        let low_must_decompress =
            node_requested || (refresh_ways && matches!(kind, ElementKind::Way));
        let item = if let Some(drain_tx) = splice_tx
            && has_indexdata
            && !low_must_decompress
            && !diff.range_overlaps(
                kind,
                id_range.map_or(0, |r| r.0),
                id_range.map_or(0, |r| r.1),
            ) {
            // Convert directly to a DrainItem for the splice channel.
            // `into_drain_copy_range` requires indexdata, which we just
            // verified.
            ScannerEmit::Drain(
                drain_tx,
                descriptor.into_drain_copy_range().ok_or_else(|| {
                    crate::Error::internal(
                        "scanner: fast-path descriptor missing indexdata - \
                         should be unreachable",
                    )
                })?,
            )
        } else if !low_must_decompress
            && has_indexdata
            && !diff.range_overlaps(
                kind,
                id_range.map_or(0, |r| r.0),
                id_range.map_or(0, |r| r.1),
            )
        {
            // No-overlap indexed blob under --direct-io: route through
            // the worker pool so a worker can pread the full frame and
            // emit `DrainItem::OwnedBytes`. Skipped for requested Node
            // blobs under LOW, and way blobs under a refresh - those route as
            // `Candidate` below so workers decompress them.
            ScannerEmit::Candidate(ScannedBlob::Passthrough(descriptor))
        } else {
            ScannerEmit::Candidate(ScannedBlob::Candidate(descriptor))
        };

        // Track the largest descriptor estimate, not channel occupancy.
        let approx_cost = scanner_emit_cost(&item);

        // Node→way barrier. Under --locations-on-ways, the first way or
        // relation descriptor sends the drain its node boundary (how many
        // node outputs to expect before it merges CoordSlots) and waits for
        // the signal that loc_map is published; it and every later
        // descriptor are then dispatched directly. Every node descriptor
        // before it is already dispatched, which is all the drain needs to
        // reach the barrier. On bygg at a01df138, the planet run spent
        // 226 ms here out of 185.5 s. Keep the published-map boundary
        // unless a design can preserve the refusal order and show wall gain.
        if let Some(loc) = locations.as_ref()
            && !barrier_signalled
            && matches!(kind, ElementKind::Way | ElementKind::Relation)
        {
            send_boundary(&loc.boundary_tx, last_node_seq, host)?;
            wait_for_barrier(&loc.barrier_rx, false, host)?;
            barrier_signalled = true;
            #[cfg(pbfhogg_test_hooks)]
            {
                let faults = host.invocation.faults();
                faults.apply_changes_headers_walked_at_release.store(
                    faults
                        .apply_changes_scanner_headers_walked
                        .load(std::sync::atomic::Ordering::SeqCst),
                    std::sync::atomic::Ordering::SeqCst,
                );
            }
        }

        // Track the seq of every dispatched Node descriptor (including
        // those routed through the worker pool and those emitted on the
        // splice fast-path) so we can report `last_node_seq` to the drain.
        // It is read only for the one boundary; a late node walked after
        // it updates it to no effect.
        if matches!(kind, ElementKind::Node) {
            last_node_seq = Some(seq);
        }
        #[cfg(pbfhogg_test_hooks)]
        if !matches!(kind, ElementKind::Node) {
            host.invocation
                .faults()
                .apply_changes_non_node_dispatched
                .store(true, std::sync::atomic::Ordering::SeqCst);
        }

        // Reserve the seq after any barrier wait (which holds no token) and
        // before it becomes visible on either route.
        window.admit()?;
        dispatch_item(
            &channels,
            item,
            &mut max_item_bytes_fastpath,
            &mut max_item_bytes_slowpath,
            approx_cost,
            #[cfg(pbfhogg_test_hooks)]
            host.invocation.faults(),
        )?;

        seq += 1;

        // Having just dispatched, peek at the barrier channel without
        // blocking: a drain that has already failed has closed it.
        if let Some(loc) = locations.as_ref() {
            // Test-only: hold this poll until the drain has returned, so it
            // provably finds the channel closed.
            #[cfg(pbfhogg_test_hooks)]
            host.invocation.faults().before_apply_changes_poll(seq - 1);
            poll_barrier(&loc.barrier_rx, barrier_signalled, host)?;
        }
    }

    #[cfg(pbfhogg_test_hooks)]
    host.invocation
        .faults()
        .apply_changes_scanner_reached_eof
        .store(true, std::sync::atomic::Ordering::SeqCst);

    // End of input. If --locations-on-ways and we never sent the node
    // boundary (i.e., the file had no Way/Relation blobs at all), send it
    // now and wait for the signal, so the drain publishes `loc_map` for the
    // trailing-creates path before the scanner exits.
    //
    // The boundary travels on the drain channel, so the drain sees it even
    // when it has already processed every node item, and publishes on that
    // receive; that is what unblocks this wait.
    //
    // An unsignalled barrier here means the boundary was never sent: the
    // in-loop wait sends it and either takes the signal or returns an error.
    if let Some(loc) = locations.as_ref()
        && !barrier_signalled
    {
        send_boundary(&loc.boundary_tx, last_node_seq, host)?;
        wait_for_barrier(&loc.barrier_rx, true, host)?;
    }

    host.invocation.marker("MERGE_SCANNER_END");
    host.invocation.counter("merge_scanner_blobs_emitted", seq);
    host.invocation
        .counter("merge_scanner_window_wait_ns", window.wait_ns());
    // Deliberately retain the historical counter names and emission semantics.
    // Renaming these estimates breaks brokkr comparisons with measured runs.
    host.invocation.counter(
        "merge_scanner_to_drain_bytes_high_water",
        max_item_bytes_fastpath,
    );
    host.invocation.counter(
        "merge_scanner_to_workers_bytes_high_water",
        max_item_bytes_slowpath,
    );

    Ok(seq)
}

/// What the scanner is about to emit. Splits the dispatch shape from
/// the routing shape so `dispatch_item` doesn't need to re-derive
/// `is_fastpath` from the variant.
enum ScannerEmit<'a> {
    /// Splice-capable fast-path: send `DrainItem::CopyRange` straight to
    /// the drain over the borrowed splice-route sender.
    Drain(&'a mpsc::SyncSender<DrainMessage>, DrainItem),
    /// Slow-path or `--direct-io` passthrough: route through the worker
    /// pool as a `ScannedBlob`.
    Candidate(ScannedBlob),
}

/// Dispatch a single `ScannerEmit` to the correct channel.
fn dispatch_item(
    channels: &ScannerChannels,
    item: ScannerEmit<'_>,
    max_item_bytes_fast: &mut usize,
    max_item_bytes_slow: &mut usize,
    approx_cost: usize,
    #[cfg(pbfhogg_test_hooks)] faults: &crate::test_hooks::FaultPlan,
) -> Result<()> {
    match item {
        ScannerEmit::Drain(tx, drain_item) => {
            *max_item_bytes_fast = (*max_item_bytes_fast).max(approx_cost);
            tx.send(DrainMessage::Item(drain_item)).map_err(send_err)?;
        }
        ScannerEmit::Candidate(scanned) => {
            *max_item_bytes_slow = (*max_item_bytes_slow).max(approx_cost);
            // Test-only: report a full candidate channel before blocking on
            // it, so a fault can be timed to land while dispatch is blocked.
            #[cfg(pbfhogg_test_hooks)]
            let scanned = match channels.candidate_tx.try_send(scanned) {
                Ok(()) => return Ok(()),
                Err(mpsc::TrySendError::Disconnected(scanned)) => scanned,
                Err(mpsc::TrySendError::Full(scanned)) => {
                    faults.on_apply_changes_dispatch_blocked();
                    scanned
                }
            };
            channels.candidate_tx.send(scanned).map_err(send_err)?;
        }
    }
    Ok(())
}

/// Rough byte cost of a `ScannerEmit` for high-water accounting.
fn scanner_emit_cost(item: &ScannerEmit<'_>) -> usize {
    use crate::tunables::DESCRIPTOR_OVERHEAD;
    match item {
        ScannerEmit::Drain(_, d) => d.byte_cost(),
        ScannerEmit::Candidate(ScannedBlob::Passthrough(_) | ScannedBlob::Candidate(_)) => {
            DESCRIPTOR_OVERHEAD
        }
    }
}

/// Poll the barrier channel without blocking, for a closed channel only: the
/// drain has returned an error, so the walk stops with an error of its own,
/// which `merge` ranks below the drain's. The one signal is taken by
/// [`wait_for_barrier`], and none can arrive before the boundary is sent
/// (the drain needs it to know the node phase is complete), so a signal
/// here is a protocol break.
fn poll_barrier(
    rx: &mpsc::Receiver<()>,
    signalled: bool,
    #[cfg_attr(not(pbfhogg_test_hooks), allow(unused_variables))] host: &crate::host::Entered<'_>,
) -> Result<()> {
    match rx.try_recv() {
        Ok(()) => Err(crate::Error::internal(
            "scanner: barrier signal outside the barrier wait",
        )),
        Err(mpsc::TryRecvError::Empty) => Ok(()),
        Err(mpsc::TryRecvError::Disconnected) => {
            #[cfg(pbfhogg_test_hooks)]
            host.invocation
                .faults()
                .apply_changes_scanner_stopped_before_eof
                .store(true, std::sync::atomic::Ordering::SeqCst);
            Err(crate::Error::internal(if signalled {
                "drain stopped after the node-to-way barrier"
            } else {
                "drain closed barrier channel before signalling loc_map ready"
            }))
        }
    }
}

/// Block until the drain signals that `loc_map` is published, after the
/// node boundary has been sent: at the first way or relation descriptor, or
/// at end of input (`at_eof`) when there is none. A closed channel means the
/// drain has returned an error (the missing-node refusal at the barrier, a
/// producer failure, a cancellation), so the walk stops with an error of
/// its own, which `merge` ranks below the drain's.
///
/// Daily Germany and planet applies with locations spent under 0.13% of
/// wall here, including coordinate publication. Earlier refresh-only
/// dispatch has little wait to recover at this boundary.
fn wait_for_barrier(
    rx: &mpsc::Receiver<()>,
    #[cfg_attr(not(pbfhogg_test_hooks), allow(unused_variables))] at_eof: bool,
    host: &crate::host::Entered<'_>,
) -> Result<()> {
    host.invocation.marker("MERGE_SCANNER_BARRIER_WAIT_START");
    #[cfg(pbfhogg_test_hooks)]
    host.invocation.faults().on_apply_changes_barrier_wait();
    if rx.recv().is_err() {
        #[cfg(pbfhogg_test_hooks)]
        if !at_eof {
            host.invocation
                .faults()
                .apply_changes_scanner_stopped_before_eof
                .store(true, std::sync::atomic::Ordering::SeqCst);
        }
        return Err(crate::Error::internal(
            "drain closed barrier channel before signalling loc_map ready",
        ));
    }
    host.invocation.marker("MERGE_SCANNER_BARRIER_WAIT_END");
    Ok(())
}

/// Send the boundary for the node descriptors dispatched so far: one past
/// the last one's seq, or zero when there were none (an exclusive end, so
/// no sentinel is needed).
fn send_boundary(
    tx: &mpsc::SyncSender<DrainMessage>,
    last_node_seq: Option<u64>,
    #[cfg_attr(not(pbfhogg_test_hooks), allow(unused_variables))] host: &crate::host::Entered<'_>,
) -> Result<()> {
    let node_end_seq = last_node_seq.map_or(0, |seq| seq + 1);
    #[cfg(pbfhogg_test_hooks)]
    host.invocation
        .faults()
        .before_apply_changes_boundary(node_end_seq);
    tx.send(DrainMessage::NodeBoundary { node_end_seq })
        .map_err(send_err)
}

fn send_err<T>(_: mpsc::SendError<T>) -> crate::error::Error {
    // Return a channel-closure error so merge can propagate it if the
    // drain has not already returned its own error.
    crate::Error::internal("scanner dispatch channel closed by downstream")
}
