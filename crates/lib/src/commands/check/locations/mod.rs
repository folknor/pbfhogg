//! `check --locations`: verify a LocationsOnWays file's inline way-node
//! coordinates against the node records in the same file.
//!
//! # What it establishes
//!
//! A file whose header declares `LocationsOnWays` claims that every way
//! carries, for each node it references, that node's location. This check
//! compares every such inline coordinate with the node record of the same ID
//! in the same file, and reports each disagreement. It also reports the
//! structural ways the claim can fail without a node to compare against: a
//! way with references but no coordinate arrays, and an inline coordinate
//! outside the geographic domain (which includes libosmium's undefined
//! location, `2147483647` on both axes, written for a node it could not
//! resolve).
//!
//! # References to nodes the file does not contain
//!
//! `add-locations-to-ways` drops untagged nodes that no relation references
//! unless told to keep them, so on its default output most references have no
//! node record. Such a reference cannot be verified, only counted, and it is
//! **not a violation**: the file's claim is about the coordinates it carries,
//! and nothing in `LocationsOnWays` requires the referenced node to be present.
//! The report counts these references (and, among them, those at exactly
//! `(0, 0)`, the placeholder `--ignore-missing-nodes` writes), so a pass on a
//! file that verified little says so.
//!
//! With `require_agreement` set the check additionally requires every inline copy of
//! such a node's coordinate to be the same, and reports each absent node whose
//! references disagree. That establishes consistency, not freshness: if every
//! way referencing an omitted node carries the same stale coordinate, nothing
//! in the file can show it. It is opt-in because it needs a slot for every
//! referenced node rather than every present one, which on a default
//! `add-locations-to-ways` output is the difference between a few hundred
//! million slots and every referenced node of the planet.
//!
//! # Comparison
//!
//! Coordinates are compared as decimicrodegrees (e7), the unit every
//! coordinate store in this crate and the OSM data model use, after applying
//! each block's `granularity`, `lat_offset` and `lon_offset` exactly (see
//! `scan`); two values that agree to the decimicrodegree are equal.
//!
//! # Passes
//!
//! 1. Every blob not claiming ways (node, relation and unindexed blobs) is
//!    decoded once, as the header walk discovers it: validated as the reader
//!    validates a block, its node
//!    records counted and their IDs collected into the key set (the node IDs
//!    that get a slot), and the element kinds and node-ID range it actually
//!    holds recorded. Later passes route these blobs on what this pass saw,
//!    not on their indexdata. Where memory allows, the pass also keeps each
//!    node blob's records as a projection (`projection`), so the store build
//!    need not decode the blob again.
//! 2. With `agreement`, every way blob's references join the key set too,
//!    and this pass validates the blobs claiming ways as it scans them.
//! 3. Join node records into bounded windows of ranks, from a blob's
//!    projection where it has one and by reading the blob again otherwise.
//!    Join duplicates before packing each window into chunks. Accumulate
//!    chunks until the
//!    next one would exceed the partition's store budget, then check every
//!    way reference the partition owns. The first partition also makes the
//!    checks independent of the partition and, without `agreement`,
//!    validates every blob claiming ways as it scans it. A blob claiming
//!    ways whose groups hold another kind stops the check once the reader
//!    has accepted it, since its nodes were not collected.
//!
//! # Memory
//!
//! The store budget bounds one partition's coordinate store (with a
//! one-slot minimum). The builder also holds one bounded window of node
//! words and the compressed chunks produced from it. Node projections share
//! a ceiling with the key set during the key passes, the key set taking
//! precedence, and after them are cut to what the key set, the store budget
//! and one window leave; each is dropped after the last window its node
//! range meets (see `projection::Credit`). On top of those:
//! the key set (a bit set over the node-ID space, about 1.7 GB
//! for a planet's node IDs) and its rank index, which follow the number of
//! distinct IDs; each worker's decompressed blob (validated where it lies,
//! never copied) and a fixed ID batch (`CHECK_LOCATIONS_KEY_BATCH`); and the retained violation
//! details. With a `max_violations`, each completed per-blob list and
//! the report hold at most that many entries, while an accumulator
//! still collecting holds up to twice that, or 64, before it trims
//! back; without a limit every violation is kept. Way scanning streams one reference
//! at a time, so a long way costs no worker memory. No scratch disk is used.

mod compressed;
mod projection;
mod scan;
mod store;

use std::sync::{Mutex, atomic::AtomicU64};

use rayon::prelude::*;

use crate::ElementKind;
use crate::error::{Error, Result};
use crate::idset::{IdSet, RankedIdSet};
use crate::read::input::{InputFile, InputSource, PinnedInput};
use crate::scan::classify::{ScheduledBlob, parallel_scan_blobs_raw, stream_scan_blobs_raw};
use crate::tunables::{
    CHECK_LOCATIONS_BUILD_WINDOW_SLOTS, CHECK_LOCATIONS_FALLBACK_BUDGET_BYTES,
    CHECK_LOCATIONS_HEADROOM_BYTES, CHECK_LOCATIONS_KEY_BATCH, CHECK_LOCATIONS_KEY_SHARDS,
    CHECK_LOCATIONS_MIN_BUDGET_BYTES, CHECK_LOCATIONS_PARTITION_WARN,
    CHECK_LOCATIONS_PROJECTION_PCT, CHECK_LOCATIONS_STORE_BUDGET_PCT,
};

use self::compressed::{Chunk, Store};
use self::projection::{Credit, Projection, Projector};
use self::scan::{
    Coord, Groups, Kinds, ValidateScratch, WayEvent, scan_nodes, scan_ways, validate_block,
    validate_scan_ways,
};
use self::store::{
    NodeWord, SlotState, in_partition, join_word, lowest_id_with_rank_at_least, range_meets,
};

/// Options of [`check_way_locations`].
#[derive(Debug, Clone, Copy)]
pub struct CheckWayLocationsOptions {
    /// Require that all ways agree on the location of a node that the file does
    /// not contain.
    ///
    /// There is nothing else to compare such a location with, and without this
    /// it is only counted. Even with this, one that is wrong in the same way
    /// everywhere is not found. It takes one more read of the ways, and more
    /// memory, or more reads: in the usual file most nodes that ways use are
    /// not there.
    pub require_agreement: bool,
    /// How many violations to describe in
    /// [`violations`](WayLocationReport::violations). `None` is all, `Some(0)`
    /// none, and the default 100. All are counted.
    pub max_violations: Option<usize>,
    /// Accepted and has no effect: the parallel readers pread unaligned blob
    /// ranges. Kept as the place O_DIRECT reaches once those reads take it.
    #[doc(hidden)]
    pub direct_reads: bool,
    /// Bytes one partition's coordinate store may take. `None` derives it
    /// from the host's available memory. Store size depends on how closely
    /// nearby ranks' coordinates pack. A smaller budget can require more
    /// passes over the way blobs. See the module docs for the rest of the
    /// run's memory. For tests of the partitioning.
    #[doc(hidden)]
    pub store_budget_bytes: Option<u64>,
    /// Bytes the up-front pass may keep as node projections, so the store
    /// build joins those blobs' records without decoding them again. `None`
    /// derives it from the host's available memory and the store budget;
    /// `Some(0)` replays every node blob from the file. Changes the cost
    /// figures, never the answer. For tests of the partitioning.
    #[doc(hidden)]
    pub projection_budget_bytes: Option<u64>,
}

impl Default for CheckWayLocationsOptions {
    fn default() -> Self {
        Self {
            require_agreement: false,
            max_violations: Some(crate::tunables::CHECK_MAX_VIOLATIONS),
            direct_reads: false,
            store_budget_bytes: None,
            projection_budget_bytes: None,
        }
    }
}

/// An e7 coordinate as `(latitude, longitude)`.
type E7 = (i32, i32);

/// What is wrong with the location of a node, in a way or in the node itself.
///
/// Locations that can be compared are the latitude and the longitude, in units
/// of 10^-7 degrees, cut to that. Those outside of the world are exact, in units
/// of 10^-9 degrees.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub enum WayLocationViolationKind {
    /// A way has another location for a node than the node itself.
    Mismatch {
        /// The way.
        way_id: i64,
        /// The node.
        node_id: i64,
        /// Which node of the way it is, counted from 0.
        position: u64,
        /// The location in the way.
        inline: (i32, i32),
        /// The location of the node.
        node: (i32, i32),
    },
    /// A way has a location for a node that is outside of the world. Some
    /// programs write one for a node whose location they do not know.
    // libosmium's undefined location, `2147483647` on both axes.
    InvalidInline {
        /// The way.
        way_id: i64,
        /// The node.
        node_id: i64,
        /// Which node of the way it is, counted from 0.
        position: u64,
        /// The latitude.
        lat_nano: i128,
        /// The longitude.
        lon_nano: i128,
    },
    /// A way has nodes and no locations.
    WayWithoutLocations {
        /// The way.
        way_id: i64,
    },
    /// A node is in the file more than once, with different locations, all of
    /// them in the world. The locations in ways are then not compared with it.
    ConflictingNode {
        /// The node.
        node_id: i64,
    },
    /// The location of a node is outside of the world. The locations in ways
    /// are then not compared with it.
    InvalidNodeRecord {
        /// The node.
        node_id: i64,
        /// The latitude.
        lat_nano: i128,
        /// The longitude.
        lon_nano: i128,
    },
    /// The file does not contain this node, and the ways have different
    /// locations for it. Only with
    /// [`require_agreement`](CheckWayLocationsOptions::require_agreement).
    DisagreeingRefs {
        /// The node.
        node_id: i64,
    },
}

/// A fault that [`check_way_locations`] found.
///
/// As text it is one line that names the elements and the fault.
#[non_exhaustive]
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WayLocationViolation {
    /// Which blob of the file the way or the node is in. The header is blob 0.
    /// `None` for a fault of more than one element:
    /// [`ConflictingNode`](WayLocationViolationKind::ConflictingNode) and
    /// [`DisagreeingRefs`](WayLocationViolationKind::DisagreeingRefs).
    pub blob: Option<u64>,
    /// What is wrong.
    pub kind: WayLocationViolationKind,
    /// Total order the retained details are chosen and listed by: category,
    /// then position in the file or node ID. Independent of worker timing and
    /// of how many partitions the run used.
    key: (u8, u64, u64, u64),
}

fn fmt_e7(f: &mut std::fmt::Formatter<'_>, v: i32) -> std::fmt::Result {
    let sign = if v < 0 { "-" } else { "" };
    let a = v.unsigned_abs();
    write!(f, "{sign}{}.{:07}", a / 10_000_000, a % 10_000_000)
}

fn fmt_pair(f: &mut std::fmt::Formatter<'_>, (lat, lon): E7) -> std::fmt::Result {
    fmt_e7(f, lat)?;
    f.write_str(",")?;
    fmt_e7(f, lon)
}

impl std::fmt::Display for WayLocationViolation {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match &self.kind {
            WayLocationViolationKind::Mismatch {
                way_id,
                node_id,
                position,
                inline,
                node,
            } => {
                write!(f, "w{way_id} ref {position} (n{node_id}): inline ")?;
                fmt_pair(f, *inline)?;
                f.write_str(", node record ")?;
                fmt_pair(f, *node)
            }
            WayLocationViolationKind::InvalidInline {
                way_id,
                node_id,
                position,
                lat_nano,
                lon_nano,
            } => write!(
                f,
                "w{way_id} ref {position} (n{node_id}): inline coordinate outside \
                 the geographic domain (lat {lat_nano}, lon {lon_nano} nanodegrees)"
            ),
            WayLocationViolationKind::WayWithoutLocations { way_id } => {
                write!(f, "w{way_id}: node references without inline coordinates")
            }
            WayLocationViolationKind::ConflictingNode { node_id } => {
                write!(f, "n{node_id}: node records disagree about its coordinate")
            }
            WayLocationViolationKind::InvalidNodeRecord {
                node_id,
                lat_nano,
                lon_nano,
            } => write!(
                f,
                "n{node_id}: node record outside the geographic domain \
                 (lat {lat_nano}, lon {lon_nano} nanodegrees)"
            ),
            WayLocationViolationKind::DisagreeingRefs { node_id } => write!(
                f,
                "n{node_id}: not in the file, and the ways referencing it carry \
                 different coordinates for it"
            ),
        }
    }
}

/// What [`check_way_locations`] found out about nodes that ways use and the file
/// does not contain, with
/// [`require_agreement`](CheckWayLocationsOptions::require_agreement).
#[non_exhaustive]
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct LocationAgreement {
    /// How many such nodes there are, each counted once.
    pub nodes_absent: u64,
    /// How many of them have different locations in several ways, or in one that
    /// uses the node more than once.
    pub nodes_disagreeing: u64,
}

/// What [`check_way_locations`] found.
///
/// A reference is one use of a node by a way. Each is counted in `refs` and in
/// exactly one of [`refs_verified`](Self::refs_verified),
/// [`refs_mismatched`](Self::refs_mismatched),
/// [`refs_not_compared`](Self::refs_not_compared),
/// [`refs_to_conflicting_nodes`](Self::refs_to_conflicting_nodes),
/// [`refs_to_invalid_nodes`](Self::refs_to_invalid_nodes) and
/// [`refs_without_node`](Self::refs_without_node).
#[must_use = "a file that fails a check is not an error"]
#[non_exhaustive]
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct WayLocationReport {
    /// How often the ways were read to compare them with nodes. The locations
    /// of all nodes may not fit in the memory that
    /// [`Host::resources`](crate::host::Host::resources) reports as available,
    /// and are then compared in parts.
    pub comparison_passes: u64,
    /// How many blobs were decoded, each time counted.
    pub blobs_decoded: u64,
    /// How many nodes there are. One that is in the file twice counts twice.
    pub nodes: u64,
    /// How many ways there are.
    pub ways: u64,
    /// How many references to nodes the ways have.
    pub refs: u64,
    /// References whose location is that of the node.
    pub refs_verified: u64,
    /// References whose location is not that of the node. Each is a violation.
    pub refs_mismatched: u64,
    /// How many nodes have such a reference.
    pub nodes_mismatched: u64,
    /// References to a node with a valid location that have none themselves, or
    /// one outside of the world.
    pub refs_not_compared: u64,
    /// References to a node that the file does not contain. That is no
    /// violation, but there is no node to compare their locations with. If this
    /// is close to [`refs`](Self::refs), a file that passed was hardly checked.
    pub refs_without_node: u64,
    /// Those of them with the location (0, 0), which
    /// `pbfhogg::transform::add_locations_to_ways` writes for a missing node if
    /// told to ignore them.
    pub refs_without_node_at_null_island: u64,
    /// The nodes that the file does not contain, or `None` without
    /// [`require_agreement`](CheckWayLocationsOptions::require_agreement).
    pub agreement: Option<LocationAgreement>,
    /// Nodes that are in the file with different locations, all of them in the
    /// world. Each is a violation.
    pub nodes_conflicting: u64,
    /// References to such a node, whether or not they have a location.
    pub refs_to_conflicting_nodes: u64,
    /// References to a node whose location is outside of the world, whether or
    /// not they have a location.
    pub refs_to_invalid_nodes: u64,
    /// Nodes whose location is outside of the world. One that is in the file
    /// twice counts twice. Each is a violation.
    pub invalid_node_records: u64,
    /// Ways that have nodes and no locations. Each is a violation.
    pub ways_without_locations: u64,
    /// References whose location is outside of the world. Each is a violation.
    pub refs_invalid_inline: u64,
    /// The first violations, up to
    /// [`max_violations`](CheckWayLocationsOptions::max_violations): by what is
    /// wrong, in the order of [`WayLocationViolationKind`], then by place in the
    /// file, or by ID.
    pub violations: Vec<WayLocationViolation>,
}

impl crate::commands::check::CheckOutcome<WayLocationReport> {
    /// Whether the check was made to its end and [found no
    /// fault](WayLocationReport::passed).
    #[must_use]
    pub fn passed(&self) -> bool {
        self.report().is_some_and(WayLocationReport::passed)
    }
}

impl WayLocationReport {
    /// How many violations there are, described or not.
    #[must_use]
    pub fn total_violations(&self) -> u64 {
        self.refs_mismatched
            + self.refs_invalid_inline
            + self.ways_without_locations
            + self.nodes_conflicting
            + self.invalid_node_records
            + self.nodes_disagreeing()
    }

    /// Whether there is no violation.
    #[must_use]
    pub fn passed(&self) -> bool {
        self.total_violations() == 0
    }

    fn nodes_disagreeing(&self) -> u64 {
        self.agreement.map_or(0, |found| found.nodes_disagreeing)
    }

    /// The command line's JSON report.
    #[doc(hidden)]
    pub fn to_json_value(&self, file_name: &str) -> serde_json::Value {
        let violations: Vec<serde_json::Value> = self
            .violations
            .iter()
            .map(|v| {
                serde_json::json!({
                    "blob": v.blob,
                    "detail": v.to_string(),
                })
            })
            .collect();
        serde_json::json!({
            "file": file_name,
            "agreement": self.agreement.is_some(),
            "partitions": self.comparison_passes,
            "blob_decodes": self.blobs_decoded,
            "nodes": self.nodes,
            "ways": self.ways,
            "refs": self.refs,
            "refs_verified": self.refs_verified,
            "refs_mismatched": self.refs_mismatched,
            "nodes_mismatched": self.nodes_mismatched,
            "refs_not_compared": self.refs_not_compared,
            "refs_without_node": self.refs_without_node,
            "refs_without_node_at_null_island": self.refs_without_node_at_null_island,
            "nodes_absent": self.agreement.map(|found| found.nodes_absent),
            "nodes_disagreeing": self.nodes_disagreeing(),
            "nodes_conflicting": self.nodes_conflicting,
            "refs_to_conflicting_nodes": self.refs_to_conflicting_nodes,
            "refs_to_invalid_nodes": self.refs_to_invalid_nodes,
            "invalid_node_records": self.invalid_node_records,
            "ways_without_locations": self.ways_without_locations,
            "refs_invalid_inline": self.refs_invalid_inline,
            "passed": self.passed(),
            "total_violations": self.total_violations(),
            "violations": violations,
        })
    }

    /// Write the command line's report to `out`: the counts and the verdict
    /// first, then the retained violations. Counts lead so that any head of
    /// the report (a pager, or a harness quoting its first lines) says what
    /// failed and how much of it before the individual ways, of which there
    /// can be up to the limit.
    ///
    /// # Errors
    ///
    /// Returns the first error `out` reports.
    #[doc(hidden)]
    pub fn write_human<W: std::io::Write>(
        &self,
        out: &mut W,
        file_name: &str,
    ) -> std::io::Result<()> {
        self.write_counts(out)?;
        if self.passed() {
            writeln!(out, "Inline locations for {file_name}: OK")?;
        } else {
            writeln!(
                out,
                "Inline locations for {file_name}: FAILED ({} violations)",
                self.total_violations()
            )?;
        }
        for v in &self.violations {
            writeln!(out, "{v}")?;
        }
        let shown = self.violations.len() as u64;
        if self.total_violations() > shown {
            writeln!(
                out,
                "... {} further violation(s) not shown (the report cap was reached)",
                self.total_violations() - shown
            )?;
        }
        Ok(())
    }

    /// The count lines of [`Self::write_human`].
    fn write_counts<W: std::io::Write>(&self, out: &mut W) -> std::io::Result<()> {
        writeln!(
            out,
            "Elements: {} nodes, {} ways, {} way node refs",
            self.nodes, self.ways, self.refs
        )?;
        write!(
            out,
            "Refs with a node record: {} verified, {} mismatched ({} nodes)",
            self.refs_verified, self.refs_mismatched, self.nodes_mismatched
        )?;
        if self.refs_not_compared > 0 {
            write!(
                out,
                ", {} without a valid inline coordinate",
                self.refs_not_compared
            )?;
        }
        writeln!(out)?;
        write!(
            out,
            "Refs without a node record (not verifiable): {}",
            self.refs_without_node
        )?;
        if self.refs_without_node_at_null_island > 0 {
            write!(
                out,
                ", {} of them at 0,0",
                self.refs_without_node_at_null_island
            )?;
        }
        writeln!(out)?;
        if let Some(found) = self.agreement {
            writeln!(
                out,
                "Nodes not in the file: {}, {} with disagreeing inline coordinates",
                found.nodes_absent, found.nodes_disagreeing
            )?;
        }
        if self.nodes_conflicting > 0 || self.invalid_node_records > 0 {
            writeln!(
                out,
                "Node records: {} nodes with conflicting records, {} records outside \
                 the domain ({} and {} refs not compared)",
                self.nodes_conflicting,
                self.invalid_node_records,
                self.refs_to_conflicting_nodes,
                self.refs_to_invalid_nodes
            )?;
        }
        if self.ways_without_locations > 0 || self.refs_invalid_inline > 0 {
            writeln!(
                out,
                "Inline coordinates: {} ways without any, {} refs outside the domain",
                self.ways_without_locations, self.refs_invalid_inline
            )?;
        }
        Ok(())
    }
}

// ---------------------------------------------------------------------------
// Retained details
// ---------------------------------------------------------------------------

/// The `cap` smallest violations by key; without one all of them. The
/// set of violations found does not depend on worker timing, so neither does
/// this selection.
struct Details {
    cap: Option<usize>,
    items: Vec<WayLocationViolation>,
}

impl Details {
    fn new(cap: Option<usize>) -> Self {
        Self {
            cap,
            items: Vec::new(),
        }
    }

    fn push(
        &mut self,
        blob: Option<u64>,
        key: (u8, u64, u64, u64),
        kind: WayLocationViolationKind,
    ) {
        self.absorb_one(WayLocationViolation { blob, kind, key });
    }

    fn absorb_one(&mut self, v: WayLocationViolation) {
        if self.cap == Some(0) {
            return;
        }
        self.items.push(v);
        if self
            .cap
            .is_some_and(|cap| self.items.len() >= cap.saturating_mul(2).max(64))
        {
            self.trim();
        }
    }

    fn absorb(&mut self, other: Vec<WayLocationViolation>) {
        for v in other {
            self.absorb_one(v);
        }
    }

    fn trim(&mut self) {
        self.items.sort_unstable_by_key(|v| v.key);
        if let Some(cap) = self.cap {
            self.items.truncate(cap);
        }
    }

    fn finish(mut self) -> Vec<WayLocationViolation> {
        self.trim();
        self.items
    }
}

/// Key categories, in report order.
const KEY_MISMATCH: u8 = 0;
const KEY_INVALID_INLINE: u8 = 1;
const KEY_WAY_WITHOUT: u8 = 2;
const KEY_CONFLICTING: u8 = 3;
const KEY_INVALID_NODE: u8 = 4;
const KEY_DISAGREEING: u8 = 5;

/// An ID as a key component, in signed numeric order (the sign bit flipped),
/// the order the partitions and `finish_partition` walk the keys in.
#[allow(clippy::cast_sign_loss)]
fn id_key(id: i64) -> u64 {
    (id as u64) ^ (1 << 63)
}

// ---------------------------------------------------------------------------
// The key set
// ---------------------------------------------------------------------------

/// The key set under construction, sharded by `IdSet` chunk so workers
/// insert straight into it: no ID vector per blob is queued for a merge
/// thread, and the shards hold disjoint chunks, so joining them moves
/// chunks rather than copying them.
///
/// Each chunk is charged to the projection credit before its first
/// insertion, so a growing key set evicts projections before it allocates.
struct KeyShards<'a> {
    shards: Vec<Mutex<IdSet>>,
    credit: &'a Credit,
}

impl<'a> KeyShards<'a> {
    fn new(credit: &'a Credit) -> Self {
        Self {
            shards: (0..CHECK_LOCATIONS_KEY_SHARDS)
                .map(|_| Mutex::new(IdSet::new()))
                .collect(),
            credit,
        }
    }

    /// Insert and clear a worker's batch.
    fn flush(&self, batch: &mut Vec<i64>) {
        batch.sort_unstable();
        let mut rest = batch.as_slice();
        while let Some(&first) = rest.first() {
            let chunk = IdSet::chunk_of(first);
            let run = rest
                .iter()
                .position(|&id| IdSet::chunk_of(id) != chunk)
                .unwrap_or(rest.len());
            // A chunk key names one sign family (`IdSet::chunk_of`), so the
            // shards stay disjoint over both.
            let shard = usize::try_from(chunk % self.shards.len() as u64).unwrap_or(0);
            let mut set = self.shards[shard]
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            // Each chunk lives in one shard, so this is its only allocation.
            if !set.has_chunk_for(first) {
                self.credit.charge_key_chunk();
            }
            for &id in &rest[..run] {
                set.insert(id);
            }
            drop(set);
            rest = &rest[run..];
        }
        batch.clear();
    }

    /// Add one ID to a worker's batch, inserting when the batch is full.
    fn add(&self, batch: &mut Vec<i64>, id: i64) {
        batch.push(id);
        if batch.len() >= CHECK_LOCATIONS_KEY_BATCH {
            self.flush(batch);
        }
    }

    fn into_set(self) -> IdSet {
        let mut out = IdSet::new();
        for shard in self.shards {
            out.merge(
                shard
                    .into_inner()
                    .unwrap_or_else(std::sync::PoisonError::into_inner),
            );
        }
        out
    }
}

// ---------------------------------------------------------------------------
// The walk and the schedules
// ---------------------------------------------------------------------------

/// What routing knows about one blob.
#[derive(Clone, Copy, Debug)]
struct BlobFacts {
    blob: u64,
    /// The indexdata kind, if the blob carries readable indexdata.
    claim: Option<ElementKind>,
    /// Kinds the up-front pass saw in the blob; empty for a blob it did not
    /// read (one claiming ways).
    kinds: Kinds,
    /// Node-ID range the up-front pass saw; inverted when it saw no node.
    min_node: i64,
    max_node: i64,
}

/// One schedule and its blobs' facts, by schedule position.
#[derive(Default)]
struct Schedule {
    blobs: Vec<ScheduledBlob>,
    facts: Vec<BlobFacts>,
}

impl Schedule {
    fn push(&mut self, blob: ScheduledBlob, facts: BlobFacts) {
        self.blobs.push(blob);
        self.facts.push(facts);
    }

    fn len(&self) -> u64 {
        self.blobs.len() as u64
    }
}

struct Walk {
    file: InputFile,
    /// Every blob not claiming ways: the up-front pass.
    prepass: Schedule,
    /// Blobs claiming ways, which only the way passes read.
    claimed_ways: Schedule,
}

/// The facts the walk knows about a blob before any pass reads it.
fn walked_facts(entry: &ScheduledBlob, claim: Option<ElementKind>) -> Result<BlobFacts> {
    let blob = entry
        .blob_index()
        .ok_or_else(|| Error::internal("a walked schedule entry has no blob ordinal"))?;
    Ok(BlobFacts {
        blob,
        claim,
        kinds: Kinds::default(),
        min_node: i64::MAX,
        max_node: i64::MIN,
    })
}

/// Whether the node schedule takes a blob the up-front pass read.
fn holds_nodes(facts: &BlobFacts) -> bool {
    facts.kinds.has(ElementKind::Node) && facts.min_node <= facts.max_node
}

/// The node and way schedules, from what the up-front pass saw.
fn route(walk: &Walk) -> (Schedule, Schedule) {
    let mut nodes = Schedule::default();
    let mut ways = Schedule::default();
    for (blob, facts) in walk.prepass.blobs.iter().zip(&walk.prepass.facts) {
        if holds_nodes(facts) {
            nodes.push(*blob, *facts);
        }
        if facts.kinds.has(ElementKind::Way) {
            ways.push(*blob, *facts);
        }
    }
    for (blob, facts) in walk.claimed_ways.blobs.iter().zip(&walk.claimed_ways.facts) {
        ways.push(*blob, *facts);
    }
    (nodes, ways)
}

/// The retained projections, from up-front pass positions to the node
/// schedule's. Taken once the key passes are over, since until then a
/// growing key set may still evict by up-front pass position.
fn node_projections(walk: &Walk, by_pos: Vec<Option<Projection>>) -> Vec<Option<Projection>> {
    walk.prepass
        .facts
        .iter()
        .zip(by_pos)
        .filter(|(facts, _)| holds_nodes(facts))
        .map(|(_, projection)| projection)
        .collect()
}

// ---------------------------------------------------------------------------
// Entry point
// ---------------------------------------------------------------------------

/// Check that the locations that ways carry are those of their nodes.
///
/// A PBF can store the locations of its nodes in each way, so that a way can be
/// drawn without looking for them.
/// `pbfhogg::transform::add_locations_to_ways` writes such files. This compares
/// each of those locations with the node, if the file contains it.
/// [`WayLocationViolationKind`] is what it can find.
///
/// Such a file often lacks most nodes, because the ways do not need them any
/// more. Their locations cannot be compared, and that is no violation:
/// [`WayLocationReport::refs_without_node`] is how many there were. With
/// [`require_agreement`](CheckWayLocationsOptions::require_agreement), the ways
/// have to agree on them.
///
/// Locations are compared after cutting them to 7 decimals.
///
/// # Input
///
/// The input must be a regular file whose header declares `LocationsOnWays`, in
/// any order. It is read more than once, and is pinned for the run: see
/// [`InputSource::pin`].
///
/// It needs no indexdata. Of what the indexdata claims, only that a blob holds
/// ways matters. The check stops if such a blob holds anything else, and at a
/// file of which only some blobs have indexdata. The outcome is then
/// [`Stopped`](crate::inspect::CheckOutcome::Stopped).
///
/// # Memory
///
/// The check derives from the memory that
/// [`Host::resources`](crate::host::Host::resources) reports as available how
/// many locations to hold at once. With little memory it reads the ways more
/// often. That is no limit on what it uses: it remembers which IDs the nodes
/// have as well, with one bit for each number in the ranges that are used.
///
/// # Errors
///
/// Besides the [errors every operation shares](crate::inspect#errors), by
/// [`ErrorKind`](crate::ErrorKind):
///
/// - [`MissingFeature`](crate::ErrorKind::MissingFeature): the header does not
///   declare `LocationsOnWays`, so there is nothing to check.
/// - [`HistoryNotAccepted`](crate::ErrorKind::HistoryNotAccepted): the header
///   declares a file with history, in which the versions of a node have
///   different locations for good reason.
/// - [`InvalidArgument`](crate::ErrorKind::InvalidArgument): the input is not a
///   regular file.
///
/// # Example
///
/// Tell how much of a file could be checked, and whether that is right.
/// [`Host`](crate::host::Host#example) shows how to build `host`.
///
/// ```rust,no_run
/// use std::path::Path;
///
/// use pbfhogg::inspect::{CheckOutcome, CheckWayLocationsOptions, check_way_locations};
///
/// # fn run(host: &pbfhogg::host::Host) -> pbfhogg::Result<()> {
/// let options = CheckWayLocationsOptions::default();
/// match check_way_locations(Path::new("denmark-locations.osm.pbf"), &options, host)? {
///     CheckOutcome::Complete(report) => {
///         let compared = report.refs_verified + report.refs_mismatched;
///         println!("{compared} of {} compared", report.refs);
///         println!("{} violations", report.total_violations());
///     }
///     CheckOutcome::Stopped(stopped) => println!("cannot tell: {stopped}"),
/// }
/// # Ok(())
/// # }
/// ```
// Every blob is validated once as the reader validates it, so a blob the
// reader refuses to build a block from is an error here too.
#[cfg_attr(feature = "hotpath", hotpath::measure)]
pub fn check_way_locations<'a>(
    input: impl Into<InputSource<'a>>,
    options: &CheckWayLocationsOptions,
    host: &crate::host::Host,
) -> Result<super::CheckOutcome<WayLocationReport>> {
    let host = &host.enter()?;
    let input = input.into();
    host.invocation.decided(|| {
        super::CheckOutcome::stop_on_finding(check_locations_inner(input, options, host))
    })
}

/// What one blob contributes to the up-front pass.
struct PrepassBlob {
    nodes: u64,
    invalid: u64,
    kinds: Kinds,
    min_node: i64,
    max_node: i64,
    details: Vec<WayLocationViolation>,
    projection: Option<Projection>,
}

/// Per-worker state of the up-front and key passes.
#[derive(Default)]
struct KeyWorker {
    groups: Groups,
    batch: Vec<i64>,
    validate: ValidateScratch,
    projector: Projector,
}

/// Totals one way blob contributes to one partition's way phase.
#[derive(Default)]
struct WayBlob {
    ways: u64,
    refs: u64,
    verified: u64,
    mismatched: u64,
    not_compared: u64,
    without_node: u64,
    null_island: u64,
    to_conflicting: u64,
    to_invalid: u64,
    ways_without_locations: u64,
    invalid_inline: u64,
    details: Vec<WayLocationViolation>,
}

fn check_locations_inner(
    input: InputSource<'_>,
    opts: &CheckWayLocationsOptions,
    host: &crate::host::Entered<'_>,
) -> Result<WayLocationReport> {
    let pin = input.pin(host)?;
    {
        let mut front = crate::commands::input_front::InputFront::open(&pin, false, host)?;
        let header = front.header()?;
        crate::commands::input_front::require_locations_on_ways(
            header,
            pin.path(),
            "cannot check way locations",
        )?;
        if header.has_historical_information() {
            return Err(crate::error::new_history_not_accepted(
                "the location check does not check history files: several \
                 versions of one node legitimately carry different coordinates",
            )
            .locate(crate::error::Location::in_file(pin.path())));
        }
    }
    // Read before any blob: once the passes have streamed the file, a host
    // that charges page cache to the process (a cgroup v2 limit) reports far
    // less available than the run can use.
    let available = host.resources.memory_available();
    let cap = opts.max_violations;
    let mut details = Details::new(cap);
    let mut report = WayLocationReport {
        agreement: opts.require_agreement.then(LocationAgreement::default),
        ..WayLocationReport::default()
    };

    let credit = projection_credit(opts, available);
    let shards = KeyShards::new(&credit);
    host.invocation.marker("CHECKLOC_NODES_START");
    let walk = prepass(&pin, &shards, &credit, cap, &mut report, &mut details, host)?;
    host.invocation.marker("CHECKLOC_NODES_END");
    let (nodes, ways) = route(&walk);

    if opts.require_agreement {
        host.invocation.marker("CHECKLOC_REFS_START");
        key_refs(&walk.file, &ways, &shards, host)?;
        report.blobs_decoded += ways.len();
        host.invocation.marker("CHECKLOC_REFS_END");
    }

    let keys = shards.into_set();
    let key_bytes = key_set_bytes(&keys);
    let budget = store_budget(opts, available, key_bytes);
    let window_bytes = build_window_slots(
        budget,
        Chunk::slots_for_budget(budget, opts.require_agreement),
    ) * size_of::<AtomicU64>() as u64;
    let allowance = projection_allowance(opts, available, key_bytes, budget, window_bytes);
    host.invocation
        .counter("checkloc_projection_credit", credit.cap());
    host.invocation
        .counter("checkloc_projection_admitted", credit.admitted());
    host.invocation
        .counter("checkloc_projection_key_charge", credit.key_charge());
    host.invocation
        .counter("checkloc_projection_allowance", allowance);
    let mut projections =
        node_projections(&walk, credit.into_projections(walk.prepass.blobs.len()));
    // Before the rank index is built, which `key_bytes` already counts.
    let kept = evict_projections(&mut projections, allowance);
    host.invocation.counter("checkloc_projection_bytes", kept);
    let keys = keys.into_ranked();
    host.invocation.counter("checkloc_keys", keys.total_count());
    let ctx = RunCtx {
        file: &walk.file,
        nodes: &nodes,
        ways: &ways,
        keys: &keys,
        agreement: opts.require_agreement,
        cap,
    };
    ctx.run(budget, projections, &mut report, &mut details, host)?;
    record_partition_costs(&report, keys.total_count(), budget, host);

    report.violations = details.finish();
    host.invocation
        .counter("checkloc_blob_decodes", report.blobs_decoded);
    host.invocation
        .counter("checkloc_refs_mismatched", report.refs_mismatched);
    host.invocation
        .counter("checkloc_refs_without_node", report.refs_without_node);
    Ok(report)
}

fn record_partition_costs(
    report: &WayLocationReport,
    keys: u64,
    budget: u64,
    host: &crate::host::Entered<'_>,
) {
    host.invocation
        .counter("checkloc_partitions", report.comparison_passes);
    if report.comparison_passes > CHECK_LOCATIONS_PARTITION_WARN as u64 {
        crate::host::diag!(
            host.diagnostics,
            Warning,
            "check.locations_partitions",
            "the location check read every way blob {} times: {} node IDs \
             need a slot and the coordinate store budget is {} MiB",
            report.comparison_passes,
            keys,
            budget >> 20
        );
    }
}

/// The header walk, and the up-front pass over every blob not claiming ways
/// as the walk finds it: validate the blob, count its node records, key
/// their IDs and record what it holds. Blobs claiming ways are kept for the
/// way passes.
///
/// The pass runs on the walk's stream rather than after a completed walk:
/// on a cold Germany file (bygg, `95688da8`) the walk alone took 1.29 s of a
/// 5.06 s run, ahead of a 0.85 s pass. The walk's framing and partial-index
/// refusals still outrank the pass's errors, a defect in pbfhogg
/// excepted, and nothing here leaves the
/// pass before both have succeeded.
fn prepass(
    input: &PinnedInput,
    shards: &KeyShards<'_>,
    credit: &Credit,
    cap: Option<usize>,
    report: &mut WayLocationReport,
    details: &mut Details,
    host: &crate::host::Entered<'_>,
) -> Result<Walk> {
    // Each blob with its indexdata claim, in file order: the published ones
    // in the positions the pool numbers them by.
    let mut published = Vec::new();
    let mut claimed_ways = Vec::new();
    let mut seen: Vec<(Kinds, i64, i64)> = Vec::new();
    let file = stream_scan_blobs_raw(
        InputSource::Pinned(input),
        // Unchecked: this check routes on what its raw scanners decode and
        // makes its own claim test (`scan::scan_ways`).
        crate::scan::classify::KindClaims::Unchecked,
        // Indexdata the reader cannot use (a reversed range among others)
        // reads as `None` here, as on every walk: in a file whose other data
        // blobs are indexed the walk ends at it as partially indexed (the
        // check stops: `CheckOutcome::stop_on_finding`), and in a wholly
        // unindexed file it is an ordinary unindexed blob.
        |entry, index| {
            let claim = index.map(|i| i.kind);
            if claim == Some(ElementKind::Way) {
                claimed_ways.push((*entry, claim));
                false
            } else {
                published.push((*entry, claim));
                true
            }
        },
        |_| Ok(()),
        KeyWorker::default,
        |_pos, entry, block, worker, gate| {
            let out = prepass_blob(entry, block, worker, shards, credit, cap)?;
            // Unchecked entries: the gate admits; the kinds are judged as
            // findings from `out.kinds`.
            Ok((gate.admit(out.kinds)?, out))
        },
        |pos, blob| {
            report.nodes += blob.nodes;
            report.invalid_node_records += blob.invalid;
            // Results arrive in completion order; every position is filled
            // once the pass succeeds.
            if seen.len() <= pos {
                seen.resize(pos + 1, (Kinds::default(), i64::MAX, i64::MIN));
            }
            seen[pos] = (blob.kinds, blob.min_node, blob.max_node);
            credit.retain(pos, blob.projection);
            details.absorb(blob.details);
        },
        host,
    )?;
    if seen.len() != published.len() {
        return Err(Error::internal(
            "the location check's up-front pass merged a different number of blobs than the \
             walk published",
        ));
    }
    let mut walk = Walk {
        file,
        prepass: Schedule::default(),
        claimed_ways: Schedule::default(),
    };
    for ((entry, claim), (kinds, min_node, max_node)) in published.into_iter().zip(seen) {
        let facts = BlobFacts {
            kinds,
            min_node,
            max_node,
            ..walked_facts(&entry, claim)?
        };
        walk.prepass.push(entry, facts);
    }
    for (entry, claim) in claimed_ways {
        walk.claimed_ways.push(entry, walked_facts(&entry, claim)?);
    }
    report.blobs_decoded += walk.prepass.len();
    Ok(walk)
}

/// One blob of the up-front pass: validate it, count and key its node
/// records, retain its invalid-record details and project its records.
fn prepass_blob(
    entry: &ScheduledBlob,
    block: &[u8],
    worker: &mut KeyWorker,
    shards: &KeyShards<'_>,
    credit: &Credit,
    cap: Option<usize>,
) -> Result<PrepassBlob> {
    validate_block(block, &mut worker.validate)?;
    let blob = walked_facts(entry, None)?.blob;
    let mut local = Details::new(cap);
    let mut out = PrepassBlob {
        nodes: 0,
        invalid: 0,
        kinds: Kinds::default(),
        min_node: i64::MAX,
        max_node: i64::MIN,
        details: Vec::new(),
        projection: None,
    };
    let KeyWorker {
        groups,
        batch,
        projector,
        ..
    } = worker;
    projector.start(credit.enabled());
    out.kinds = scan_nodes(block, groups, |ordinal, id, coord| {
        out.nodes += 1;
        out.min_node = out.min_node.min(id);
        out.max_node = out.max_node.max(id);
        shards.add(batch, id);
        projector.push(id, NodeWord::of(coord));
        if let Coord::Invalid { lat_nano, lon_nano } = coord {
            out.invalid += 1;
            local.push(
                Some(blob),
                (KEY_INVALID_NODE, blob, ordinal, 0),
                WayLocationViolationKind::InvalidNodeRecord {
                    node_id: id,
                    lat_nano,
                    lon_nano,
                },
            );
        }
        Ok(())
    })?;
    shards.flush(batch);
    out.details = local.finish();
    // Charged last, once the blob has passed every check here; a blob
    // without nodes leaves nothing to project.
    out.projection = projector.finish(credit);
    Ok(out)
}

/// Agreement mode: key every way reference too. This is the first pass that
/// reads a blob claiming ways, so it validates the blob as it scans it
/// ([`validate_scan_ways`]), and the reader's verdict, then the kind claim,
/// decide such a blob's fate here as they do in the first partition without
/// agreement. The other way blobs were validated by the up-front pass.
fn key_refs(
    file: &InputFile,
    ways: &Schedule,
    shards: &KeyShards<'_>,
    host: &crate::host::Entered<'_>,
) -> Result<()> {
    let facts = &ways.facts;
    parallel_scan_blobs_raw(
        file,
        &ways.blobs,
        None,
        KeyWorker::default,
        |pos, block, worker, gate| {
            let KeyWorker {
                groups,
                batch,
                validate,
                ..
            } = worker;
            let claim = facts[pos].claim;
            let sink = |event: &WayEvent| {
                if let WayEvent::Ref { node_id, .. } = *event {
                    shards.add(batch, node_id);
                }
                Ok(())
            };
            let kinds = if claim == Some(ElementKind::Way) {
                validate_scan_ways(block, validate, claim, sink)?
            } else {
                scan_ways(block, claim, None, groups, sink)?
            };
            shards.flush(batch);
            Ok((gate.admit(kinds)?, ()))
        },
        |_pos, ()| {},
        host,
    )
}

/// An upper bound on the key set's memory and its rank index.
fn key_set_bytes(keys: &IdSet) -> u64 {
    keys.ranked_bytes_upper_bound()
}

/// The store budget in bytes: the caller's, or a share of the memory the
/// host had available before the run read any blob, less the headroom and
/// the key set.
fn store_budget(opts: &CheckWayLocationsOptions, available: Option<u64>, key_bytes: u64) -> u64 {
    if let Some(bytes) = opts.store_budget_bytes {
        return bytes;
    }
    available.map_or(CHECK_LOCATIONS_FALLBACK_BUDGET_BYTES, |available| {
        (available
            .saturating_sub(CHECK_LOCATIONS_HEADROOM_BYTES)
            .saturating_sub(key_bytes)
            / 100
            * CHECK_LOCATIONS_STORE_BUDGET_PCT)
            .max(CHECK_LOCATIONS_MIN_BUDGET_BYTES)
    })
}

/// The key passes' projection credit (see [`Credit`]): the caller's cap on
/// projections alone, or a share of the memory available before the run,
/// less the headroom, shared with the key set's chunks. Provisional, since
/// the key set and the store budget are not known yet; an unknown host
/// projects nothing.
fn projection_credit(opts: &CheckWayLocationsOptions, available: Option<u64>) -> Credit {
    if let Some(bytes) = opts.projection_budget_bytes {
        return Credit::capped(bytes);
    }
    Credit::shared(available.map_or(0, |available| {
        available.saturating_sub(CHECK_LOCATIONS_HEADROOM_BYTES) / 100
            * CHECK_LOCATIONS_PROJECTION_PCT
    }))
}

/// Projection bytes the build may keep: the caller's, or what the memory
/// available before the run leaves after the headroom, the key set, the
/// store budget and one build window's raw words. Projections drain as the
/// store fills on sorted input, but on unsorted input they can all live
/// until the last window, so they are charged whole beside a full store.
fn projection_allowance(
    opts: &CheckWayLocationsOptions,
    available: Option<u64>,
    key_bytes: u64,
    budget: u64,
    window_bytes: u64,
) -> u64 {
    if let Some(bytes) = opts.projection_budget_bytes {
        return bytes;
    }
    available.map_or(0, |available| {
        available
            .saturating_sub(CHECK_LOCATIONS_HEADROOM_BYTES)
            .saturating_sub(key_bytes)
            .saturating_sub(budget)
            .saturating_sub(window_bytes)
    })
}

/// Drop projections, last in the node schedule first (on sorted input the
/// ones the build would hold longest), until they fit `allowance`; their
/// blobs are replayed. Returns the bytes kept.
fn evict_projections(projections: &mut [Option<Projection>], allowance: u64) -> u64 {
    let mut kept: u64 = projections.iter().flatten().map(Projection::bytes).sum();
    for slot in projections.iter_mut().rev() {
        if kept <= allowance {
            break;
        }
        if let Some(p) = slot.take() {
            kept -= p.bytes();
        }
    }
    kept
}

/// Slot of `rank` within a partition starting at `first_rank`. Both come
/// from the same rank interval, whose length the store checked against usize.
#[allow(clippy::cast_possible_truncation)]
fn slot_index(rank: u64, first_rank: u64) -> usize {
    (rank - first_rank) as usize
}

/// Staging is independent of the final compressed partition size. Align
/// the windows to chunks so only the file's tail can produce a short one.
fn build_window_slots(budget: u64, chunk_slots: usize) -> u64 {
    let chunk_slots = chunk_slots as u64;
    let raw_slots =
        (budget / size_of::<AtomicU64>() as u64).min(CHECK_LOCATIONS_BUILD_WINDOW_SLOTS as u64);
    (raw_slots / chunk_slots).max(1) * chunk_slots
}

// ---------------------------------------------------------------------------
// Partitions
// ---------------------------------------------------------------------------

/// What every partition shares.
struct RunCtx<'a> {
    file: &'a InputFile,
    nodes: &'a Schedule,
    ways: &'a Schedule,
    keys: &'a RankedIdSet,
    agreement: bool,
    cap: Option<usize>,
}

impl RunCtx<'_> {
    /// The partition boundaries are known as chunks arrive. The first ID at
    /// a rank boundary may be absent, so find the lowest ID with that rank:
    /// every absent ID then has exactly one owner as well.
    fn run(
        &self,
        budget: u64,
        mut projections: Vec<Option<Projection>>,
        report: &mut WayLocationReport,
        details: &mut Details,
        host: &crate::host::Entered<'_>,
    ) -> Result<()> {
        let total = self.keys.total_count();
        let chunk_slots = Chunk::slots_for_budget(budget, self.agreement);
        let window = build_window_slots(budget, chunk_slots);
        let mut first_rank = 0;
        let mut lo = i64::MIN;
        let mut store = Store::new(chunk_slots);
        let mut replay_rank = 0;
        let mut replay_lo = i64::MIN;
        while replay_rank < total {
            host.invocation.check()?;
            let end = replay_rank + (total - replay_rank).min(window);
            let hi = (end < total).then(|| lowest_id_with_rank_at_least(self.keys, end));
            let chunks = self.build_chunks(
                (replay_lo, hi),
                replay_rank,
                end - replay_rank,
                chunk_slots,
                &mut projections,
                report,
                host,
            )?;
            for chunk in chunks {
                if !store.fits(&chunk, budget) {
                    let next = first_rank + store.len() as u64;
                    let bound = lowest_id_with_rank_at_least(self.keys, next);
                    self.run_partition(
                        (lo, Some(bound)),
                        first_rank,
                        &store,
                        report,
                        details,
                        host,
                    )?;
                    (first_rank, lo) = (next, bound);
                    store = Store::new(chunk_slots);
                }
                store.push(chunk)?;
            }
            replay_rank = end;
            replay_lo = hi.unwrap_or(i64::MAX);
        }
        // Even without keys, a pass is needed for the structural checks.
        self.run_partition((lo, None), first_rank, &store, report, details, host)
    }

    /// A window's raw words are dropped before any way checks. Each chunk
    /// is independent after the node replay joins all workers.
    #[allow(clippy::too_many_arguments)]
    fn build_chunks(
        &self,
        range: (i64, Option<i64>),
        first_rank: u64,
        len: u64,
        chunk_slots: usize,
        projections: &mut [Option<Projection>],
        report: &mut WayLocationReport,
        host: &crate::host::Entered<'_>,
    ) -> Result<Vec<Chunk>> {
        let len = usize::try_from(len)
            .map_err(|_| Error::internal("location check build window does not fit in memory"))?;
        host.invocation.marker("CHECKLOC_REPLAY_START");
        let words: Vec<_> = std::iter::repeat_with(|| AtomicU64::new(0))
            .take(len)
            .collect();
        self.node_phase(range, first_rank, &words, projections, report, host)?;
        host.invocation.marker("CHECKLOC_REPLAY_END");

        host.invocation.marker("CHECKLOC_COMPRESS_START");
        let mut chunks = Vec::new();
        host.executor.install(|| {
            words
                .par_chunks(chunk_slots)
                .map(|words| {
                    host.invocation.check()?;
                    Ok(Chunk::encode(words, self.agreement))
                })
                .collect_into_vec(&mut chunks);
        });
        host.invocation.marker("CHECKLOC_COMPRESS_END");
        chunks.into_iter().collect()
    }

    /// Check every way reference this partition owns, then count the final
    /// slot states. Later passes retain the existing per-way ownership filter.
    fn run_partition(
        &self,
        range: (i64, Option<i64>),
        first_rank: u64,
        store: &Store,
        report: &mut WayLocationReport,
        details: &mut Details,
        host: &crate::host::Entered<'_>,
    ) -> Result<()> {
        host.invocation.check()?;
        host.invocation.marker("CHECKLOC_PARTITION_START");
        host.invocation
            .counter("checkloc_partition_store_bytes", store.budgeted_bytes());
        self.way_phase(range, first_rank, store, report, details, host)?;
        self.finish_partition(range, store, report, details);
        report.comparison_passes += 1;
        host.invocation.marker("CHECKLOC_PARTITION_END");
        Ok(())
    }

    /// The blobs holding nodes in the window's interval, as the up-front
    /// pass saw them; each record in the interval joins its temporary word.
    /// A projected blob's records come from its projection, any other blob's
    /// from the file. A projection is dropped after the last window its
    /// node range meets.
    fn node_phase(
        &self,
        range: (i64, Option<i64>),
        first_rank: u64,
        words: &[AtomicU64],
        projections: &mut [Option<Projection>],
        report: &mut WayLocationReport,
        host: &crate::host::Entered<'_>,
    ) -> Result<()> {
        let mut blobs = Vec::new();
        let mut projected = Vec::new();
        for ((blob, facts), projection) in self
            .nodes
            .blobs
            .iter()
            .zip(&self.nodes.facts)
            .zip(projections.iter())
        {
            if range_meets(facts.min_node, facts.max_node, range) {
                match projection {
                    Some(projection) => projected.push(projection),
                    None => blobs.push(*blob),
                }
            }
        }
        let keys = self.keys;
        let join = |id: i64, word: NodeWord| {
            if in_partition(id, range)
                && let Some(rank) = keys.numeric_rank_if_set(id)
            {
                join_word(&words[slot_index(rank, first_rank)], word);
            }
        };
        host.executor.install(|| {
            projected.par_iter().try_for_each(|projection| {
                host.invocation.check()?;
                projection.for_each(join);
                Ok::<_, Error>(())
            })
        })?;
        if !blobs.is_empty() {
            parallel_scan_blobs_raw(
                self.file,
                &blobs,
                None,
                Groups::new,
                |_pos, block, groups, gate| {
                    let kinds = scan_nodes(block, groups, |_ordinal, id, coord| {
                        join(id, NodeWord::of(coord));
                        Ok(())
                    })?;
                    Ok((gate.admit(kinds)?, ()))
                },
                |_pos, ()| {},
                host,
            )?;
        }
        report.blobs_decoded += blobs.len() as u64;
        // Every window below `hi` has run, and windows start at `i64::MIN`,
        // so a blob whose range ends below it has met its last one. The last
        // window (`hi` is `None`) retires everything.
        let (_, hi) = range;
        for (facts, projection) in self.nodes.facts.iter().zip(projections.iter_mut()) {
            if hi.is_none_or(|hi| facts.max_node < hi) {
                *projection = None;
            }
        }
        Ok(())
    }

    /// Every way blob, with the partition's finalized node states.
    ///
    /// The planet blob-mask trial skipped one decode in 171,301. Keeping
    /// a mask per blob did little because their references span partitions.
    /// The check streams the observations without scratch. Bucketed spill
    /// would write and reread an estimated 200-300 GB on that workload.
    ///
    /// Way blobs reference nodes across the file. A planet shadow replay
    /// that grouped references by node blob within each way blob still
    /// missed over a million times with a 12 GiB coordinate cache. Those
    /// misses represented 1.97 TB of compressed node bodies for 96 way
    /// blobs. Replaying the ways against resident partitions bounds that
    /// traffic. See the location replay in reference/performance/check.md.
    fn way_phase(
        &self,
        range: (i64, Option<i64>),
        first_rank: u64,
        store: &Store,
        report: &mut WayLocationReport,
        details: &mut Details,
        host: &crate::host::Entered<'_>,
    ) -> Result<()> {
        let facts = &self.ways.facts;
        let cap = self.cap;
        let designated = report.comparison_passes == 0;
        parallel_scan_blobs_raw(
            self.file,
            &self.ways.blobs,
            None,
            KeyWorker::default,
            |pos, block, worker, gate| {
                let ctx = WayCtx {
                    keys: self.keys,
                    store,
                    range,
                    first_rank,
                    designated,
                    agreement: self.agreement,
                    facts: facts[pos],
                };
                let mut out = WayBlob::default();
                let mut local = Details::new(cap);
                let mut way = (0_u64, 0_i64);
                let sink = |event: &WayEvent| {
                    match *event {
                        WayEvent::Way {
                            ordinal,
                            id,
                            has_refs,
                            has_coords,
                        } => {
                            way = (ordinal, id);
                            if ctx.designated {
                                ctx.way_start(way, has_refs, has_coords, &mut out, &mut local);
                            }
                        }
                        WayEvent::Ref {
                            position, node_id, ..
                        } => {
                            // Scaled once in the designated partition, which
                            // judges every coordinate; elsewhere only for an
                            // owned reference.
                            let coord = ctx.designated.then(|| {
                                let coord = event.coord();
                                ctx.structural_ref(
                                    way, position, node_id, coord, &mut out, &mut local,
                                );
                                coord
                            });
                            ctx.compare(way, position, node_id, event, coord, &mut out, &mut local);
                        }
                    }
                    Ok(())
                };
                // A blob claiming ways was not read by the up-front pass, so
                // the designated partition validates it as it scans it,
                // unless the agreement pass already did. The designated
                // partition sees every way; any other only the ways holding
                // a reference it owns, the designated partition having made
                // every structural check.
                let owns = |id: i64| in_partition(id, range);
                let owned: Option<&dyn Fn(i64) -> bool> =
                    if ctx.designated { None } else { Some(&owns) };
                let kinds = if ctx.designated
                    && !ctx.agreement
                    && ctx.facts.claim == Some(ElementKind::Way)
                {
                    validate_scan_ways(block, &mut worker.validate, ctx.facts.claim, sink)?
                } else {
                    scan_ways(block, ctx.facts.claim, owned, &mut worker.groups, sink)?
                };
                out.details = local.finish();
                Ok((gate.admit(kinds)?, out))
            },
            |_pos, blob| {
                report.ways += blob.ways;
                report.refs += blob.refs;
                report.refs_verified += blob.verified;
                report.refs_mismatched += blob.mismatched;
                report.refs_not_compared += blob.not_compared;
                report.refs_without_node += blob.without_node;
                report.refs_without_node_at_null_island += blob.null_island;
                report.refs_to_conflicting_nodes += blob.to_conflicting;
                report.refs_to_invalid_nodes += blob.to_invalid;
                report.ways_without_locations += blob.ways_without_locations;
                report.refs_invalid_inline += blob.invalid_inline;
                details.absorb(blob.details);
            },
            host,
        )?;
        report.blobs_decoded += self.ways.len();
        Ok(())
    }

    /// Count the final slot states and retain the node-ID details.
    fn finish_partition(
        &self,
        range: (i64, Option<i64>),
        store: &Store,
        report: &mut WayLocationReport,
        details: &mut Details,
    ) {
        let cap = self.cap;
        let fin = store.finish();
        let conflicting_before = report.nodes_conflicting;
        let disagreeing_before = report.nodes_disagreeing();
        report.nodes_conflicting += fin.conflicting;
        report.nodes_mismatched += fin.mismatched;
        if let Some(found) = report.agreement.as_mut() {
            found.nodes_disagreeing += fin.disagreeing;
            found.nodes_absent += store.len() as u64 - fin.present;
        }
        // Node-ID details, smallest IDs first. Partitions run in ID order, so
        // the ones earlier partitions already retained are the smallest; this
        // one needs only what the cap leaves of each category.
        let still_wanted = |found_before: u64, found_here: u64| -> u64 {
            cap.map_or(found_here, |cap| {
                found_here.min((cap as u64).saturating_sub(found_before))
            })
        };
        let mut want_conflicting = still_wanted(conflicting_before, fin.conflicting);
        let mut want_disagreeing = still_wanted(disagreeing_before, fin.disagreeing);
        if want_conflicting + want_disagreeing == 0 {
            return;
        }
        let (lo, _) = range;
        for (i, id) in self
            .keys
            .iter_numeric_from(lo)
            .take(store.len())
            .enumerate()
        {
            match store.reportable(i) {
                Some(SlotState::Conflict) if want_conflicting > 0 => {
                    want_conflicting -= 1;
                    details.push(
                        None,
                        (KEY_CONFLICTING, id_key(id), 0, 0),
                        WayLocationViolationKind::ConflictingNode { node_id: id },
                    );
                }
                Some(SlotState::Disagree) if want_disagreeing > 0 => {
                    want_disagreeing -= 1;
                    details.push(
                        None,
                        (KEY_DISAGREEING, id_key(id), 0, 0),
                        WayLocationViolationKind::DisagreeingRefs { node_id: id },
                    );
                }
                _ => {}
            }
            if want_conflicting + want_disagreeing == 0 {
                break;
            }
        }
    }
}

/// What one way-phase worker needs to check a blob against one partition.
struct WayCtx<'a> {
    keys: &'a RankedIdSet,
    store: &'a Store,
    range: (i64, Option<i64>),
    first_rank: u64,
    /// The partition that also makes the partition-independent checks.
    designated: bool,
    agreement: bool,
    facts: BlobFacts,
}

impl WayCtx<'_> {
    /// A way begins: count it, and report it if it has references but no
    /// coordinate arrays. Designated partition only.
    fn way_start(
        &self,
        (ordinal, id): (u64, i64),
        has_refs: bool,
        has_coords: bool,
        out: &mut WayBlob,
        local: &mut Details,
    ) {
        out.ways += 1;
        if has_refs && !has_coords {
            out.ways_without_locations += 1;
            local.push(
                Some(self.facts.blob),
                (KEY_WAY_WITHOUT, self.facts.blob, ordinal, 0),
                WayLocationViolationKind::WayWithoutLocations { way_id: id },
            );
        }
    }

    /// The facts about one reference that do not depend on the partition:
    /// the count, an out-of-domain inline coordinate. Designated partition
    /// only.
    fn structural_ref(
        &self,
        (ordinal, way_id): (u64, i64),
        position: u64,
        node_id: i64,
        coord: Option<Coord>,
        out: &mut WayBlob,
        local: &mut Details,
    ) {
        out.refs += 1;
        if let Some(Coord::Invalid { lat_nano, lon_nano }) = coord {
            out.invalid_inline += 1;
            local.push(
                Some(self.facts.blob),
                (KEY_INVALID_INLINE, self.facts.blob, ordinal, position),
                WayLocationViolationKind::InvalidInline {
                    way_id,
                    node_id,
                    position,
                    lat_nano,
                    lon_nano,
                },
            );
        }
    }

    /// Check one reference, if this partition owns it. `scaled` is its
    /// inline coordinate when the caller already scaled it.
    #[allow(clippy::too_many_arguments)]
    fn compare(
        &self,
        (ordinal, way_id): (u64, i64),
        position: u64,
        node_id: i64,
        event: &WayEvent,
        scaled: Option<Option<Coord>>,
        out: &mut WayBlob,
        local: &mut Details,
    ) {
        if !in_partition(node_id, self.range) {
            return;
        }
        // Scaled only for an owned reference.
        let coord = scaled.unwrap_or_else(|| event.coord());
        let slot = self
            .keys
            .numeric_rank_if_set(node_id)
            .map(|rank| slot_index(rank, self.first_rank));
        let Some((i, state)) = slot.and_then(|i| self.store.node_state(i).map(|state| (i, state)))
        else {
            out.without_node += 1;
            if coord == Some(Coord::Valid { lat: 0, lon: 0 }) {
                out.null_island += 1;
            }
            if self.agreement
                && let (Some(i), Some(Coord::Valid { lat, lon })) = (slot, coord)
            {
                self.store.agree(i, lat, lon);
            }
            return;
        };
        match state {
            SlotState::Coord {
                lat: node_lat,
                lon: node_lon,
            } => {
                // An out-of-domain inline coordinate, or a way without any,
                // was reported by the structural checks; nothing to compare.
                let Some(Coord::Valid { lat, lon }) = coord else {
                    out.not_compared += 1;
                    return;
                };
                if (lat, lon) == (node_lat, node_lon) {
                    out.verified += 1;
                } else {
                    out.mismatched += 1;
                    self.store.mark_mismatch(i);
                    local.push(
                        Some(self.facts.blob),
                        (KEY_MISMATCH, self.facts.blob, ordinal, position),
                        WayLocationViolationKind::Mismatch {
                            way_id,
                            node_id,
                            position,
                            inline: (lat, lon),
                            node: (node_lat, node_lon),
                        },
                    );
                }
            }
            SlotState::Conflict => out.to_conflicting += 1,
            SlotState::Unusable => out.to_invalid += 1,
            // A slot with a node record holds one of the three states above
            // once the node phase has joined; counted so the identity on
            // `WayLocationReport` holds even if it did not.
            SlotState::Empty | SlotState::Disagree => out.not_compared += 1,
        }
    }
}

#[cfg(test)]
mod budget_tests {
    use super::{CheckWayLocationsOptions, store_budget};

    const GIB: u64 = 1 << 30;

    fn opts(pinned: Option<u64>) -> CheckWayLocationsOptions {
        CheckWayLocationsOptions {
            store_budget_bytes: pinned,
            ..CheckWayLocationsOptions::default()
        }
    }

    /// The budget is a share of what was available less the headroom and
    /// the key set; an unknown host gets the fallback, a spent one the
    /// floor, and a pinned budget is taken as given.
    #[test]
    fn the_budget_follows_memory_measured_before_the_run_less_the_key_set() {
        assert_eq!(
            store_budget(&opts(None), Some(12 * GIB), GIB),
            9 * GIB / 100 * 60
        );
        assert_eq!(
            store_budget(&opts(None), None, GIB),
            crate::tunables::CHECK_LOCATIONS_FALLBACK_BUDGET_BYTES
        );
        assert_eq!(
            store_budget(&opts(None), Some(GIB), 4 * GIB),
            crate::tunables::CHECK_LOCATIONS_MIN_BUDGET_BYTES
        );
        assert_eq!(store_budget(&opts(Some(7)), Some(12 * GIB), GIB), 7);
    }
}
