//! Sparse node location index for `--locations-on-ways`.
//!
//! Now a setup-only helper: produces the OSC-pre-seeded `locations`
//! map (handed to the drain as `DrainLocations::seeded`) and the
//! still-needed `needed_set` (handed to the worker pool as
//! `WorkerLocations::needed`, a coord-extraction filter). The base-PBF prefill phase no longer exists - it has been
//! fused into the streaming worker pool's node phase, where workers
//! opportunistically extract coords for `needed_set` IDs as they
//! decompress node blobs. Only node blobs whose claimed range may hold a
//! still-needed ID (or that an edit reaches) are decompressed; the rest are
//! copied unopened.

use rustc_hash::{FxHashMap, FxHashSet};

use crate::ElementKind;
use crate::osc::sorted::{Seek, SortedDiff};

/// Sparse node coordinate index for maintaining LocationsOnWays through
/// merges. Built once from the OSC overlay; the drain takes ownership of
/// `locations` (consumed at the node→way barrier as the seed for the
/// merged `loc_map`) and the worker pool takes a shared `Arc` reference
/// to `needed_set` (it keeps only the coordinates `extract_node_coords`
/// reports for IDs in the set).
///
/// An ordinal join (each request given an ordinal, coordinates written to
/// atomic slots, replacing this set, the worker slots and the drain's
/// merged map) was prototyped together with the requested-blob routing and
/// showed no clear planet gain; nothing has shown it adds anything over the
/// routing, so the hash join stays (reference/performance/apply-changes.md,
/// "Requested node-blob routing in location mode").
pub(super) struct NodeLocationIndex {
    /// Coordinates pre-seeded from OSC node creates/modifications.
    pub(super) locations: FxHashMap<i64, (i32, i32)>,
    /// Node IDs still required from the base PBF (not present in OSC,
    /// not deleted by it).
    pub(super) needed_set: FxHashSet<i64>,
    /// The IDs of `needed_set`, sorted in plain signed numeric order, which
    /// is the order indexdata ranges are stated in (ADR-0028). The scanner
    /// sends a node blob to a worker for coordinates only when its claimed
    /// range holds one of them ([`requests_in`]).
    pub(super) requested: Vec<i64>,
    /// Unique node IDs referenced by OSC ways. At least
    /// `locations.len() + needed_set.len()`: a referenced node the diff
    /// deletes is in neither map but still counts here, so it is reported
    /// as unresolved rather than silently satisfied.
    pub(super) total_referenced: u64,
}

impl NodeLocationIndex {
    /// Build the index from an already-parsed OSC diff.
    ///
    /// 1. Collects all node IDs referenced by OSC ways
    /// 2. Seeds coordinates from OSC nodes (creates/modifications)
    /// 3. Remaining needed IDs stored for base PBF extraction in the
    ///    worker pool's node phase.
    #[cfg_attr(feature = "hotpath", hotpath::measure)]
    pub(super) fn build_from_diff(diff: &SortedDiff) -> Self {
        // Every node ID referenced by a surviving OSC way, sorted and
        // unique, so it can be joined against the diff's sorted node lists.
        let way_count = diff.upserts(ElementKind::Way).len();
        let mut all_needed: Vec<i64> = Vec::new();
        for i in 0..way_count {
            all_needed.extend(diff.way(i).refs());
        }
        all_needed.sort_unstable_by(|a, b| crate::osm_id::osm_id_cmp(*a, *b));
        all_needed.dedup();

        let mut locations: FxHashMap<i64, (i32, i32)> =
            FxHashMap::with_capacity_and_hasher(all_needed.len(), Default::default());
        let mut requested: Vec<i64> = Vec::new();

        // Load-bearing: the node upserts are both created AND modified OSC
        // nodes. Way refs pointing to modified base nodes need the fresh
        // coords; a narrower list (creates only) would silently propagate
        // stale base-PBF coords to the rewritten ways.
        //
        // A node the diff deletes is not taken from the base either: it is
        // absent from the merged output, so an OSC way referencing it has
        // an unresolved reference. Fetching its pre-deletion base coords
        // would satisfy the missing-node guard with a node that no longer
        // exists.
        let upserts = diff.upserts(ElementKind::Node);
        let deleted = diff.deleted(ElementKind::Node);
        let mut in_upserts = Seek::default();
        let mut in_deleted = Seek::default();
        for &node_id in &all_needed {
            if let Some(i) = in_upserts.find(upserts, node_id) {
                let node = diff.node(i);
                locations.insert(node_id, (node.decimicro_lat(), node.decimicro_lon()));
            } else if in_deleted.find(deleted, node_id).is_none() {
                requested.push(node_id);
            }
        }
        let needed_set: FxHashSet<i64> = requested.iter().copied().collect();
        requested.sort_unstable();

        Self {
            locations,
            needed_set,
            requested,
            total_referenced: all_needed.len() as u64,
        }
    }
}

/// Whether `requested` (sorted in plain signed numeric order) holds an ID in
/// the inclusive numeric range `min..=max`, an indexdata claim's extrema.
///
/// Numeric order, not the canonical `osm_id` order, is what makes this one
/// binary search exact: a claimed range spanning zero is one numeric
/// interval but two canonical runs. It answers only "may this blob hold a
/// requested coordinate"; whether an edit lands in the blob stays with the
/// conservative canonical `SortedDiff::range_overlaps`, which also catches
/// a create that falls between the blob's records in canonical order.
pub(super) fn requests_in(requested: &[i64], min: i64, max: i64) -> bool {
    let first = requested.partition_point(|&id| id < min);
    requested.get(first).is_some_and(|&id| id <= max)
}

#[cfg(test)]
mod tests {
    use super::requests_in;

    #[test]
    fn requests_intersect_numeric_ranges_of_every_sign() {
        let requested = [i64::MIN, -7, -3, 0, 2, 9, i64::MAX];
        let cases: &[((i64, i64), bool)] = &[
            ((i64::MIN, i64::MIN), true),
            ((i64::MIN + 1, -8), false),
            ((-6, -4), false),
            ((-4, -3), true),
            ((-2, -1), false),
            ((-2, 1), true),
            ((-1, 0), true),
            ((0, 0), true),
            ((1, 1), false),
            ((1, 2), true),
            ((3, 8), false),
            ((-6, 8), true),
            ((10, i64::MAX - 1), false),
            ((i64::MAX, i64::MAX), true),
        ];
        for &((min, max), want) in cases {
            assert_eq!(
                requests_in(&requested, min, max),
                want,
                "range {min}..={max}"
            );
        }
        assert!(!requests_in(&[], i64::MIN, i64::MAX));
        assert!(!requests_in(&[-5, 5], -4, 4));
    }
}
