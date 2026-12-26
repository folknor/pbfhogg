//! What a run counts ([`MergeStats`]) and what it returns
//! ([`ApplyChangesStats`]).

use std::path::Path;
use std::sync::Arc;

use super::descriptor::CopiedElements;
use crate::ElementKind;

/// What an [`apply_changes`](super::apply_changes) run did.
///
/// Most of a base is usually copied without decoding it. Nobody counted the
/// elements in those blobs: what their indexdata has is in the fields that end in
/// `claimed`, and is in no other. Where the indexdata is wrong, so are these. The
/// output has the elements of the base, those that are claimed, and those written
/// from the changes.
#[derive(Clone, Debug)]
#[non_exhaustive]
pub struct ApplyChangesStats {
    /// Nodes of the base that are in the output, but for those in
    /// [`nodes_copied_claimed`](Self::nodes_copied_claimed).
    pub base_nodes: u64,
    /// Ways of the base that are in the output, but for those in
    /// [`ways_copied_claimed`](Self::ways_copied_claimed).
    pub base_ways: u64,
    /// Relations of the base that are in the output, but for those in
    /// [`relations_copied_claimed`](Self::relations_copied_claimed).
    pub base_relations: u64,
    /// Nodes in the blobs that were copied without decoding them, as their
    /// indexdata has it.
    pub nodes_copied_claimed: u64,
    /// Ways in such blobs, as their indexdata has it.
    pub ways_copied_claimed: u64,
    /// Relations in such blobs, as their indexdata has it.
    pub relations_copied_claimed: u64,
    /// Created and modified nodes written from the changes.
    pub diff_nodes: u64,
    /// Created and modified ways written from the changes.
    pub diff_ways: u64,
    /// Created and modified relations written from the changes.
    pub diff_relations: u64,
    /// Base elements the changes deleted. Deleting an element the base does
    /// not hold counts nothing.
    pub deleted: u64,
    /// Base blobs whose content was copied as it is.
    pub blobs_passthrough: u64,
    /// Base blobs that were rewritten. The unit is the input blob: one can
    /// yield no output frame (every element deleted) or several (an
    /// overflowing block cut again); `bytes_rewritten` sums those frames.
    pub blobs_rewritten: u64,
    /// Passthrough blobs written as the base's own indexed frame, whether
    /// they were passed on their indexdata or decoded and found to hold
    /// nothing to change. Of `blobs_passthrough`, only an unindexed blob
    /// admitted by [`ApplyChangesOptions::allow_unindexed`](super::ApplyChangesOptions::allow_unindexed)
    /// and given new indexdata is not one.
    pub blobs_index_hit: u64,
    /// Bytes of the passthrough frames as written, framing included.
    pub bytes_passthrough: u64,
    /// Bytes of every output frame a rewritten base blob yielded (framed,
    /// compressed). A create inside a rewritten blob's range is written
    /// there and counts here.
    pub bytes_rewritten: u64,
    /// Output frames holding only creates: those that fall between base
    /// blobs, past a kind's last blob or after the end of the base.
    pub frames_created: u64,
    /// Bytes of those create frames (framed, compressed).
    /// `bytes_passthrough + bytes_rewritten + bytes_created` is the size of
    /// the output without its header frame.
    pub bytes_created: u64,
    /// Bytes the parsed changes held in memory for the whole rewrite, by
    /// allocation capacity. Neither resident memory nor allocator overhead.
    pub diff_heap_bytes: u64,
    /// What keeping way locations current took. `None` when the run was not
    /// asked to
    /// ([`ApplyChangesOptions::locations_on_ways`](super::ApplyChangesOptions::locations_on_ways)).
    pub locations: Option<LocationStats>,
    /// p50, p95 and p99 size in bytes of the output's data frames, for the
    /// summary; `None` when the output holds none.
    frame_sizes: Option<(u32, u32, u32)>,
}

/// What keeping way locations current took: part of [`ApplyChangesStats`].
///
/// The `nodes_*` figures are about the coordinates that created and modified
/// ways need, the `refresh*` ones about base ways the changes do not touch.
#[derive(Clone, Copy, Debug)]
#[non_exhaustive]
pub struct LocationStats {
    /// Distinct nodes that created and modified ways reference.
    pub nodes_needed: u64,
    /// Of those, nodes whose location the changes supplied.
    pub nodes_from_diff: u64,
    /// Of those, nodes whose location the base supplied.
    pub nodes_from_base: u64,
    /// Of those, nodes neither supplied, a node the changes delete
    /// included. Not zero only under
    /// [`LocationsOnWays::ignore_missing_nodes`](super::LocationsOnWays::ignore_missing_nodes).
    pub nodes_missing: u64,
    /// Base node blobs decompressed to look for locations, whether then
    /// passed through or rewritten. The rest were copied undecompressed.
    pub node_blobs_scanned: u64,
    /// Way blobs with no change of their own that were searched for ways
    /// using a node the changes move.
    pub refresh_blobs_scanned: u64,
    /// Way blobs rewritten only because they held such a way.
    pub refresh_only_blobs: u64,
    /// Untouched base ways written with at least one new location.
    pub refreshed_ways: u64,
    /// Locations replaced in those ways, one per way-node position.
    pub refreshed_refs: u64,
    /// References from untouched base ways to nodes the changes delete; they
    /// keep their location. Not zero means the base and the changes
    /// disagree. Zero does not mean they agree: only rewritten and searched
    /// way blobs are counted, and changes that create or modify no node
    /// search none.
    pub deleted_node_refs: u64,
}

impl ApplyChangesStats {
    /// The public result of a finished run. Takes the run's frame sizes, so
    /// their per-frame storage ends here.
    pub(super) fn new(
        run: MergeStats,
        diff_heap_bytes: u64,
        locations: Option<LocationStats>,
    ) -> Self {
        let MergeStats {
            counts:
                ElementCounts {
                    base_nodes,
                    base_ways,
                    base_relations,
                    diff_nodes,
                    diff_ways,
                    diff_relations,
                    deleted,
                },
            nodes_copied_claimed,
            ways_copied_claimed,
            relations_copied_claimed,
            blobs_passthrough,
            blobs_rewritten,
            blobs_index_hit,
            bytes_passthrough,
            bytes_rewritten,
            frames_created,
            bytes_created,
            mut blob_sizes,
        } = run;
        Self {
            base_nodes,
            base_ways,
            base_relations,
            nodes_copied_claimed,
            ways_copied_claimed,
            relations_copied_claimed,
            diff_nodes,
            diff_ways,
            diff_relations,
            deleted,
            blobs_passthrough,
            blobs_rewritten,
            blobs_index_hit,
            bytes_passthrough,
            bytes_rewritten,
            frames_created,
            bytes_created,
            diff_heap_bytes,
            locations,
            frame_sizes: percentiles_u32(&mut blob_sizes),
        }
    }

    /// The elements that were counted into the output.
    fn counted(&self) -> u64 {
        self.base_nodes
            + self.base_ways
            + self.base_relations
            + self.diff_nodes
            + self.diff_ways
            + self.diff_relations
    }

    /// Counted and claimed elements together, for the sidecar counter alone,
    /// which keeps the meaning it has in earlier records. Results and summaries
    /// never add the two.
    pub(super) fn estimated_total(&self) -> u64 {
        self.counted()
            .saturating_add(self.nodes_copied_claimed)
            .saturating_add(self.ways_copied_claimed)
            .saturating_add(self.relations_copied_claimed)
    }

    /// The command line's summary text.
    #[doc(hidden)]
    pub fn write_summary(&self, w: &mut impl std::io::Write) -> std::io::Result<()> {
        let total_blobs = self.blobs_passthrough + self.blobs_rewritten;
        writeln!(
            w,
            "Merge complete: {} counted elements written",
            self.counted()
        )?;
        let claimed = [
            self.nodes_copied_claimed,
            self.ways_copied_claimed,
            self.relations_copied_claimed,
        ];
        if claimed != [0; 3] {
            let [nodes, ways, relations] = claimed;
            writeln!(
                w,
                "  plus {nodes} nodes, {ways} ways and {relations} relations in blobs copied \
                 without decoding, per their indexdata (unverified)"
            )?;
        }
        writeln!(
            w,
            "  Base: {} nodes, {} ways, {} relations",
            self.base_nodes, self.base_ways, self.base_relations,
        )?;
        writeln!(
            w,
            "  Diff: {} nodes, {} ways, {} relations",
            self.diff_nodes, self.diff_ways, self.diff_relations,
        )?;
        writeln!(w, "  Deleted: {}", self.deleted)?;
        writeln!(
            w,
            "  Source blobs: {} passthrough ({} index-hit), {} rewritten (of {total_blobs} total)",
            self.blobs_passthrough, self.blobs_index_hit, self.blobs_rewritten,
        )?;
        writeln!(w, "  Create frames: {}", self.frames_created)?;
        let new_bytes = self.bytes_rewritten + self.bytes_created;
        let total_bytes = self.bytes_passthrough + new_bytes;
        if total_bytes > 0 {
            #[allow(clippy::cast_precision_loss)]
            let new_pct = (new_bytes as f64 / total_bytes as f64) * 100.0;
            writeln!(
                w,
                "  Output data bytes: {} passthrough, {} rewritten, {} created ({new_pct:.1}% rewritten or created)",
                self.bytes_passthrough, self.bytes_rewritten, self.bytes_created,
            )?;
        }
        if let Some((p50, p95, p99)) = self.frame_sizes {
            writeln!(
                w,
                "  Output data frame sizes: p50={p50}, p95={p95}, p99={p99} bytes"
            )?;
        }
        if self.diff_heap_bytes > 0 {
            #[allow(clippy::cast_precision_loss)]
            let mb = self.diff_heap_bytes as f64 / (1024.0 * 1024.0);
            writeln!(w, "  OSC diff heap: {mb:.1} MB")?;
        }
        if let Some(loc) = &self.locations {
            if loc.nodes_needed > 0 {
                writeln!(
                    w,
                    "  Locations-on-ways: {} nodes needed, {} from diff, {} from base, {} missing, {} node blobs scanned",
                    loc.nodes_needed,
                    loc.nodes_from_diff,
                    loc.nodes_from_base,
                    loc.nodes_missing,
                    loc.node_blobs_scanned,
                )?;
            }
            writeln!(
                w,
                "  Inline locations refreshed: {} refs in {} ways, {} way blobs scanned, {} rewritten only for this, {} refs to deleted nodes kept (in rewritten or searched blobs only)",
                loc.refreshed_refs,
                loc.refreshed_ways,
                loc.refresh_blobs_scanned,
                loc.refresh_only_blobs,
                loc.deleted_node_refs,
            )?;
        }

        Ok(())
    }
}

/// The elements that were counted: a worker's for one blob, the drain's for the
/// run. [`ApplyChangesStats`] says what each field means.
#[derive(Default)]
pub(super) struct ElementCounts {
    pub(super) base_nodes: u64,
    pub(super) base_ways: u64,
    pub(super) base_relations: u64,
    pub(super) diff_nodes: u64,
    pub(super) diff_ways: u64,
    pub(super) diff_relations: u64,
    pub(super) deleted: u64,
}

/// What the drain accumulates for the run. [`ApplyChangesStats`] says what each
/// field means.
#[derive(Default)]
pub(super) struct MergeStats {
    counts: ElementCounts,
    nodes_copied_claimed: u64,
    ways_copied_claimed: u64,
    relations_copied_claimed: u64,
    pub(super) blobs_passthrough: u64,
    pub(super) blobs_rewritten: u64,
    pub(super) blobs_index_hit: u64,
    pub(super) bytes_passthrough: u64,
    pub(super) bytes_rewritten: u64,
    pub(super) frames_created: u64,
    pub(super) bytes_created: u64,
    /// Sizes in bytes of every OSMData frame the output holds, for exact
    /// percentile computation: each passthrough frame (sampled per item at
    /// dispatch, not per coalesced flush), each frame of a rewritten blob
    /// and each create frame. The OSMHeader frame is not sampled. The unit
    /// is the output frame, not the source blob: a rewritten blob can
    /// yield several frames. Filled only through `record_data_frame`.
    /// Retains 4 bytes per frame (plus Vec spare capacity) until the run
    /// ends. A fixed-width histogram gives approximate percentiles and
    /// changes the reported values. Keep exact samples: compare this
    /// 4-byte-per-frame peak with overlay and decoded-block RSS before
    /// trading observability for a bound. An exact size-frequency map can
    /// cost more on varied frame sizes.
    blob_sizes: Vec<u32>,
}

impl MergeStats {
    #[cfg(pbfhogg_test_hooks)]
    pub(super) fn seed_claimed_nodes(&mut self, faults: &crate::test_hooks::FaultPlan) {
        self.nodes_copied_claimed = faults
            .apply_changes_claimed_nodes_seed
            .load(std::sync::atomic::Ordering::SeqCst);
    }

    /// Sample one output OSMData frame of `len` bytes. A frame is at most
    /// a 4-byte prefix, a header below 64 KiB and a body below 32 MiB
    /// (validated on input, enforced when framing), so it fits u32; the
    /// saturation cannot fire.
    pub(super) fn record_data_frame(&mut self, len: usize) {
        self.blob_sizes.push(u32::try_from(len).unwrap_or(u32::MAX));
    }

    /// Fold one rewritten blob's element counts into the run's.
    pub(super) fn add_counts(&mut self, blob: &ElementCounts) {
        let counts = &mut self.counts;
        counts.base_nodes += blob.base_nodes;
        counts.base_ways += blob.base_ways;
        counts.base_relations += blob.base_relations;
        counts.diff_nodes += blob.diff_nodes;
        counts.diff_ways += blob.diff_ways;
        counts.diff_relations += blob.diff_relations;
        counts.deleted += blob.deleted;
    }

    /// Credit the elements of a base blob copied whole: to the counted figures
    /// if a worker decoded it, else to the claimed ones. Counting the rest would
    /// take the decode that the copy exists to skip. Claims of a kind that do not
    /// fit together are refused; the error names `source`, the base. The refusal
    /// ends the drain like any other failure of it, so a scanner that waits at
    /// the barrier is let go.
    pub(super) fn record_copied(
        &mut self,
        kind: ElementKind,
        elements: CopiedElements,
        source: &Arc<Path>,
    ) -> crate::Result<()> {
        match elements {
            CopiedElements::Counted { count, .. } => match kind {
                ElementKind::Node => self.counts.base_nodes += count,
                ElementKind::Way => self.counts.base_ways += count,
                ElementKind::Relation => self.counts.base_relations += count,
            },
            CopiedElements::Claimed { count } => {
                let (total, what) = match kind {
                    ElementKind::Node => (&mut self.nodes_copied_claimed, "copied node blobs"),
                    ElementKind::Way => (&mut self.ways_copied_claimed, "copied way blobs"),
                    ElementKind::Relation => {
                        (&mut self.relations_copied_claimed, "copied relation blobs")
                    }
                };
                *total = crate::blob_meta::add_claimed(*total, count, what)
                    .map_err(|e| e.locate(crate::error::Location::in_file(source)))?;
            }
        }
        Ok(())
    }

    /// Credit `count` elements written from the changes alone.
    pub(super) fn record_created(&mut self, kind: ElementKind, count: u64) {
        match kind {
            ElementKind::Node => self.counts.diff_nodes += count,
            ElementKind::Way => self.counts.diff_ways += count,
            ElementKind::Relation => self.counts.diff_relations += count,
        }
    }

    /// Account one standalone create frame of `len` bytes.
    pub(super) fn record_create_frame(&mut self, len: usize) {
        self.frames_created += 1;
        self.bytes_created += len as u64;
        self.record_data_frame(len);
    }
}

/// The p50, p95 and p99 of a slice, which it sorts. `None` if it is empty.
fn percentiles_u32(data: &mut [u32]) -> Option<(u32, u32, u32)> {
    if data.is_empty() {
        return None;
    }
    data.sort_unstable();
    let len = data.len();
    Some((data[len / 2], data[len * 95 / 100], data[len * 99 / 100]))
}
