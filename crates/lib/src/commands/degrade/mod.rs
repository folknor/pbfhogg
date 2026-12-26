//! Produce a valid-but-adversarial PBF by stripping properties or
//! perturbing structure. A "make our lives difficult" tool for exercising
//! code paths that require less-optimised inputs (unsorted, missing
//! indexdata, scattered coords).
//!
//! It is in `crate::transform`, hidden from the docs: what it does is defined
//! by the routes of this crate it makes a file take, not by anything a
//! program that uses the library sets out to do (ADR-0012).
//!
//! The transformations are defined by [`DegradeFlags`]: header edits, which
//! compose with either route, and an optional [`Reencode`], which holds the
//! transformations that need elements decoded and the block cap they are
//! re-encoded at.
//!
//! Implementation paths, chosen by [`DegradeFlags::reencode`] alone:
//!
//! - Pure passthrough (`reencode: None`; header edits only: `--strip-indexdata`,
//!   `--strip-tagdata`, `--strip-bbox` and the `--corrupt-*` rewrites): the input
//!   `HeaderBlock` payload is preserved verbatim (the outer Blob envelope is
//!   re-compressed, so the decompressed `HeaderBlock` protobuf is
//!   field-identical, not blob-byte-identical) - it is forwarded
//!   field-for-field, only the bbox (field 1) is surgically removed under
//!   `--strip-bbox`, and a `--generator` / `--output-header` override
//!   replaces only the field it names. `source`, custom optional features
//!   (`pbfhogg.WayMembers-v1`, `SharedNodePins-v1`), a non-default
//!   `writingprogram`, replication metadata, and unknown fields all survive
//!   byte-for-byte. Raw OsmData blob frames are then reframed by copying
//!   the original `BlobHeader` through byte-for-byte and clearing (or, under
//!   `--corrupt-*`, replacing) only the targeted field(s) - `indexdata`
//!   (field 2) and/or `tagdata` (field 4).
//!   `--strip-bbox` is entirely an OSMHeader change; it never touches an
//!   OsmData `BlobHeader` or payload.
//!   Every other header field is preserved verbatim: the untouched hint's
//!   original bytes (a v1 index stays v1), `WayMembers-v1` (field 5), and
//!   any unknown/extension fields. Blob bytes are bit-identical; only the
//!   targeted header field changes. Mirrors `cat`'s passthrough but drops
//!   header hints instead of adding them.
//! - Decode path (`reencode: Some`; on the command line, either unsort mode,
//!   `--strip-locations`, or `--drop-ids`): three
//!   sequential per-kind phases driven by `parallel_classify_phase_ordered`.
//!   Workers decode one input blob, filter to the current kind, and
//!   re-encode. Without an unsort mode, each worker encodes and frames its
//!   blob whole, cap-sized blocks and then the remaining `M % cap` elements
//!   as their own block, so output blobs follow input blob boundaries
//!   (sort preserved) and the merge thread only writes frames. Under
//!   either unsort mode, the merge thread applies the swap per kind to
//!   owned records. Once the cross-blob swap settles, workers encode
//!   batches of complete output blocks. After the intra-blob swap settles,
//!   the decode workers encode later input blobs at their own boundaries.
//!   The pipelined writer frames the blocks in output order.
//!
//! Both unsort modes clear `Sort.Type_then_ID` and swap one adjacent
//! same-kind element pair per kind. On input repeating an ID (a history
//! file) they move whole ID runs instead, so two versions of one ID are
//! never the pair (`UnsortKindState`). The shapes below hold for input
//! already canonically ordered, of one ID sign; on history input, blobs
//! that share an ID only at their ends (including ones the packing
//! creates) come on top of them. They differ in which pair is swapped,
//! which decides whether the disorder lands across an output-blob
//! boundary or inside a single blob:
//!
//! - `--unsort` (cross-blob overlap): swaps the pair straddling the
//!   `block_cap` boundary (elements #block_cap and #block_cap+1). The
//!   per-input-blob boundary flush is suppressed, so output packs
//!   continuously to `block_cap`: the newer element
//!   fills and flushes the current output block, and the held
//!   smaller-id element opens the next one. For every kind with more
//!   surviving elements than `block_cap`, the result is exactly one
//!   overlap component of two blobs, as `sort`'s merge planner forms
//!   them (blobs ordered by first ID, joined while a range reaches the
//!   next) - the minimum perturbation that sends `sort` down its
//!   overlap-rewrite path. The two output blobs stay internally
//!   ID-monotone. Requires `block_cap >= 2`: at a cap of 1 every blob
//!   is one element, so no two distinct-ID blobs can overlap and the
//!   swap only permutes blobs, which `sort` restores without a rewrite.
//!   Repeated IDs on history input can overlap at cap 1, but plain
//!   cap-1 packing yields those overlaps without any swap, so the mode
//!   adds no overlap there either; it is rejected up front.
//! - `--unsort-intra` (intra-blob inversion): swaps the first two
//!   same-kind elements. That pair always lands at the start of the
//!   first output block (positions 1 and 2), so the descending step
//!   sits inside a blob for any `block_cap >= 2` - independent of where
//!   input- or output-blob boundaries fall, and in particular even when
//!   one input blob carries more than `block_cap` same-kind elements.
//!   Blob ID ranges stay non-overlapping, so `sort`'s planner forms no
//!   overlap component: the blob must be caught by its separate
//!   intra-blob check (a blob internally unsorted but range-disjoint,
//!   which a range-only overlap test would pass straight through).
//!   Requires `block_cap >= 2`; a cap of 1 cannot
//!   hold two same-kind elements in one block and is rejected up front.

use super::output_header::{Bbox, Order, OutputFacts, Ways};
use crate::read::wire_schema::BlobHeaderField;
use std::collections::BTreeSet;
use std::sync::atomic::{AtomicBool, Ordering::Relaxed};

use rustc_hash::FxHashSet;

use super::Result;
use crate::ElementKind;
use crate::blob::BlobKind;
use crate::block_builder::{BlockBuilder, MemberData, OwnedBlock};
use crate::commands::header_overrides::HeaderOverrides;
use crate::commands::pbf_output::{
    ensure_node_capacity_local, ensure_relation_capacity_local, ensure_way_capacity_local,
    flush_local, writer_from_header_bytes,
};
use crate::element_kind::ElementKindSet;
use crate::error::Error;
use crate::file_reader::FileReader;
use crate::file_writer::FileWriter;
use crate::owned::{
    OwnedElement, OwnedNode, OwnedRelation, OwnedWay, dense_node_metadata, element_metadata,
    read_dense_node, read_node, read_relation, read_way,
};
use crate::read::block::NoProjection;
use crate::read::frame::{Frames, RawBlobFrame};
use crate::read::input::InputSource;
use crate::read::probe::require_indexdata;
use crate::scan::classify::{KindSchedules, PhasedRest, parallel_project_phase};
use crate::write::DEFAULT_ELEMENT_CAP;
use crate::write::OutputBackend;
use crate::writer::{Compression, PbfWriter, strip_blob_header_fields};
use crate::{Element, ElementReader};

use crate::tunables::CORRUPT_INDEXDATA_INFLATION;

mod cross_blob;

/// Reproducibility contract: map an `ElementKind` to the byte that feeds
/// `--drop-ids` selection. The exact values (Node=0, Way=1, Relation=2)
/// are load-bearing - `drop_hash` mixes this byte numerically into the
/// splitmix64 finalizer and `DropKey` orders on it, so the same
/// `--drop-ids N:SEED` must drop the byte-identical element set across
/// builds. `ElementKind` carries no `repr(u8)` and no `Ord`, so this
/// explicit match is the only sanctioned bridge from the kind enum into
/// the numeric selection domain; never route around it. The golden
/// vectors in this module's tests pin these values.
fn hash_kind(kind: ElementKind) -> u8 {
    match kind {
        ElementKind::Node => 0,
        ElementKind::Way => 1,
        ElementKind::Relation => 2,
    }
}

/// Parsed `--drop-ids N:SEED` argument.
#[derive(Clone, Copy, Debug)]
pub struct DropSpec {
    /// How many distinct identities to remove.
    pub n: std::num::NonZeroU64,
    pub seed: u64,
}

impl DropSpec {
    /// Parse the required absolute-count and seed pair.
    pub fn parse(s: &str) -> Result<Self> {
        let (n_str, seed_str) = s.split_once(':').ok_or_else(|| {
            Error::invalid_argument(
                "a drop spec is N:SEED (e.g. 5000:42); the ':' separator is required",
            )
        })?;
        let n: u64 = n_str.trim().parse().map_err(|_| {
            Error::invalid_argument(format!(
                "drop spec: N must be a non-negative integer, got {n_str:?}"
            ))
        })?;
        let seed = seed_str.trim().parse().map_err(|_| {
            Error::invalid_argument(format!(
                "drop spec: SEED must be a non-negative integer, got {seed_str:?}"
            ))
        })?;
        let n = std::num::NonZeroU64::new(n).ok_or_else(|| {
            Error::invalid_argument("drop spec: N must be >= 1 (dropping zero elements is a no-op)")
        })?;
        Ok(Self { n, seed })
    }
}

/// splitmix64 finalizer used exclusively for reproducible drop selection.
fn mix64(mut z: u64) -> u64 {
    z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
    z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
    z ^ (z >> 31)
}

fn drop_hash(kind: u8, id: i64, seed: u64) -> u64 {
    #[allow(clippy::cast_sign_loss)]
    let idw = id as u64;
    mix64(
        idw.wrapping_mul(0x9E37_79B9_7F4A_7C15)
            ^ u64::from(kind).wrapping_mul(0xD1B5_4A32_D192_ED03)
            ^ seed,
    )
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
struct DropKey {
    hash: u64,
    kind: u8,
    id: i64,
}

#[derive(Default)]
struct DropSets {
    nodes: FxHashSet<i64>,
    ways: FxHashSet<i64>,
    relations: FxHashSet<i64>,
}

impl DropSets {
    fn for_kind(&self, kind: ElementKind) -> &FxHashSet<i64> {
        match kind {
            ElementKind::Node => &self.nodes,
            ElementKind::Way => &self.ways,
            ElementKind::Relation => &self.relations,
        }
    }

    fn insert(&mut self, key: DropKey) {
        // `key.kind` is the `hash_kind()` selection byte (the domain
        // `DropKey` orders on; `ElementKind` has no `Ord`). Route to the
        // matching set through the same boundary so the byte mapping lives
        // in exactly one place.
        let set = if key.kind == hash_kind(ElementKind::Node) {
            &mut self.nodes
        } else if key.kind == hash_kind(ElementKind::Way) {
            &mut self.ways
        } else {
            &mut self.relations
        };
        set.insert(key.id);
    }
}

struct BlockDrop {
    matched: u64,
    smallest: Vec<DropKey>,
    /// The kinds the blob holds, as the selection saw its elements.
    kinds: ElementKindSet,
}

/// Keep the `n` smallest DISTINCT keys seen. Every occurrence of one
/// `(kind, signed id)` yields the same key, so repeated records (history
/// files carry one per version) take one slot, matching removal, which
/// drops every occurrence of a selected ID. A key at or above the maximum
/// of a full set is rejected; the maximum only falls, so a key rejected or
/// evicted once is rejected on every later occurrence too. Insert before
/// evicting, so a repeat of a kept key never shrinks the set. The same rule
/// merges per-block sets into the global one in any order: a block omits a
/// key only when it holds `n` distinct smaller ones.
fn keep_smallest(set: &mut BTreeSet<DropKey>, n: u64, key: DropKey) {
    if (set.len() as u64) >= n && set.last().is_some_and(|largest| key >= *largest) {
        return;
    }
    if set.insert(key) && (set.len() as u64) > n {
        set.pop_last();
    }
}

/// Which unsort shape a [`Reencode`] produces. Both clear `Sort.Type_then_ID`
/// and swap one adjacent same-kind element pair per kind; see the module
/// documentation for where each pair lands.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Unsort {
    /// Cross-blob unsort (`--unsort`): adjacent same-kind blobs get
    /// overlapping ID ranges. Needs a block cap of at least 2.
    CrossBlob,
    /// Intra-blob unsort (`--unsort-intra`): one same-kind blob gets an
    /// internal ID inversion. Needs a block cap of at least 2.
    IntraBlob,
}

/// Decode every element and re-encode it at `block_cap` elements per block
/// at most, applying the transformations that need decoded elements.
///
/// Every re-encode writes ways without inline coordinates, rebuilds each
/// blob's `indexdata` and `tagdata` from the elements it wrote (stripped
/// again where [`DegradeFlags`] asks), and builds the output header anew,
/// so a `LocationsOnWays` input loses that feature with a warning unless
/// `strip_locations` declares the loss intended. Output blocks follow the
/// input's blob boundaries, except under [`Unsort::CrossBlob`], which packs
/// each kind continuously to the cap. A `Reencode` with none of its
/// transformations set is that re-encode alone.
#[derive(Clone, Copy, Debug)]
pub struct Reencode {
    /// The per-block element cap: the most elements any output data blob
    /// holds, and under [`Unsort::CrossBlob`] the boundary the swap
    /// straddles. [`Reencode::default`] uses [`DEFAULT_ELEMENT_CAP`]; a smaller
    /// cap shrinks a block too large for the format, unless single elements
    /// are that large, and lets the unsort swaps fire on small inputs.
    pub block_cap: std::num::NonZeroUsize,
    pub unsort: Option<Unsort>,
    /// The way coordinates every re-encode drops are the request
    /// (`--strip-locations`), so their loss is not warned about.
    pub strip_locations: bool,
    /// Deterministically remove exactly this many distinct `(kind, signed
    /// id)` identities, every occurrence of each: on input repeating an ID
    /// (one record per version) more than N elements go. Fewer distinct IDs
    /// than N is refused before any output is written.
    pub drop_ids: Option<DropSpec>,
}

impl Default for Reencode {
    fn default() -> Self {
        Self {
            block_cap: DEFAULT_ELEMENT_CAP,
            unsort: None,
            strip_locations: false,
            drop_ids: None,
        }
    }
}

impl Reencode {
    /// Cross-blob unsort suppresses the per-input-blob boundary flush so
    /// the central `BlockBuilder` packs to `block_cap` and the swap straddles
    /// a genuine output-blob boundary (adjacent blobs overlap). Every other
    /// re-encode keeps output blobs mirroring input blobs, with this flush
    /// for the intra-blob splice and per-blob worker encoding for settled input.
    /// (The intra-blob swap is confined to a single
    /// blob by its hold-at-position-1 placement, not by the flush, so it
    /// stays intra-blob regardless of input blob sizes.)
    fn suppress_boundary_flush(self) -> bool {
        self.unsort == Some(Unsort::CrossBlob)
    }
}

/// Set of degradations to apply: header edits and an optional [`Reencode`].
/// At least one must be requested.
#[derive(Clone, Copy, Debug, Default)]
pub struct DegradeFlags {
    /// Decode and re-encode every element (`None`: the header-only
    /// passthrough). Every transformation that needs decoded elements lives
    /// inside it, and it may also be asked for with none of them set. The
    /// command line sets it exactly when `--unsort`, `--unsort-intra`,
    /// `--strip-locations` or `--drop-ids` is given.
    pub reencode: Option<Reencode>,
    pub strip_indexdata: bool,
    /// Clear the per-blob `BlobHeader.tagdata` (field 4) tag key index so
    /// `tags-filter`'s no-hint fallback path is exercised. Like
    /// `--strip-indexdata` it is a header-only change, so it composes with
    /// the passthrough path and leaves `indexdata` alone.
    pub strip_tagdata: bool,
    /// Replace every blob's `BlobHeader.tagdata` (field 4) with a *valid but
    /// wrong* tag key index: a well-formed index naming one key no OSM file
    /// uses, so it parses cleanly and claims the blob carries none of the keys
    /// it actually carries.
    ///
    /// This is the adversarial case `--strip-tagdata` cannot produce.
    /// Stripping removes the hint, and a blob with no hint is decoded rather
    /// than skipped, so a stripped file only exercises the slow path and can
    /// never produce a wrong answer. A *lying* hint makes `tags-filter` skip
    /// blobs whose elements match, emit fewer elements than it should, and
    /// report a cheerful "N blobs skipped by tag index" while doing it. That
    /// is the failure mode blob-level tag-index skipping risks, and until this
    /// flag existed there was no way to write a test that produced it.
    ///
    /// Header-only, so it runs on the passthrough path only: a re-encode
    /// would rebuild the hint correctly. Mutually exclusive with
    /// `--strip-tagdata`: both target field 4.
    pub corrupt_tagdata: bool,
    /// Replace every blob's `BlobHeader.indexdata` (field 2) with a *valid but
    /// wrong* index: same element kind, inflated `count` (lowered where more
    /// would be no index to a reader), widened `max_id`.
    ///
    /// The counterpart of `corrupt_tagdata` for the other sidecar hint, and
    /// the fixture `inspect --distrust-metadata` exists for. `inspect`
    /// answers counts and ID ranges straight out of indexdata whenever every
    /// blob has some, so on a file with a lying index it reports the lie as a
    /// measurement. The kind is preserved deliberately: mislabelling it would
    /// derail the per-kind classify schedules everywhere and obscure the one
    /// property under test.
    ///
    /// Header-only, and mutually exclusive with `--strip-indexdata`.
    pub corrupt_indexdata: bool,
    /// Rotate every blob's `BlobHeader.indexdata` element *kind* - node ->
    /// way -> relation -> node - leaving count, ID range and bbox honest.
    ///
    /// The kind is the field the per-kind classify schedules select blobs on
    /// (`build_classify_schedule`), so mislabelling it is the corruption that
    /// makes a consumer skip a blob outright rather than merely misreport it.
    /// `--corrupt-indexdata` deliberately preserves the kind so its own
    /// fixture stays readable; this flag is the separate mode for the
    /// blob-selection question, and it is what makes a
    /// `tags-filter --distrust-metadata` test bite through reference
    /// expansion rather than only through the direct-match pass.
    ///
    /// Header-only, mutually exclusive with `--strip-indexdata`, and
    /// combinable with `--corrupt-indexdata`.
    pub corrupt_indexdata_kind: bool,
    /// Clear the `HeaderBlock.bbox` (field 1) from the OSMHeader so the
    /// output declares no file-level bounding box. Purely an OSMHeader
    /// rewrite - every OsmData blob passes through untouched - so like the
    /// other header-only strips it composes with the passthrough path and
    /// carries no indexdata precondition.
    pub strip_bbox: bool,
}

impl DegradeFlags {
    /// What the run is asked to do, each operation by name - the library's
    /// own vocabulary, not a front end's flag spelling. The first element of
    /// each pair says whether it is requested; the second whether it is one
    /// of the top-level requests (`reencode` and the header edits), as
    /// opposed to a transformation inside the re-encode.
    fn operations(self) -> [(bool, bool, &'static str); 11] {
        let reencode = self.reencode;
        let inside = |f: fn(Reencode) -> bool| reencode.is_some_and(f);
        [
            (reencode.is_some(), true, "reencode"),
            (
                inside(|r| r.unsort == Some(Unsort::CrossBlob)),
                false,
                "unsort",
            ),
            (
                inside(|r| r.unsort == Some(Unsort::IntraBlob)),
                false,
                "unsort_intra",
            ),
            (inside(|r| r.strip_locations), false, "strip_locations"),
            (self.strip_indexdata, true, "strip_indexdata"),
            (self.strip_tagdata, true, "strip_tagdata"),
            (self.corrupt_tagdata, true, "corrupt_tagdata"),
            (self.corrupt_indexdata, true, "corrupt_indexdata"),
            (self.corrupt_indexdata_kind, true, "corrupt_indexdata_kind"),
            (self.strip_bbox, true, "strip_bbox"),
            (inside(|r| r.drop_ids.is_some()), false, "drop_ids"),
        ]
    }

    /// Whether anything at all is requested: a re-encode or a header edit.
    pub fn any(self) -> bool {
        self.operations().into_iter().any(|(enabled, _, _)| enabled)
    }
}

/// Options of [`degrade`]. What it does to the file is its `flags`.
#[derive(Clone, Debug, Default)]
pub struct DegradeOptions {
    /// Compression of every blob the run frames. Without a re-encode that is
    /// the header alone, since data blobs are copied with their own.
    pub compression: Compression,
    /// `None` is the [`Buffered`](OutputBackend::Buffered) backend.
    pub backend: Option<OutputBackend>,
    /// Without a re-encode this covers the whole input; with one, the header
    /// and the probe for indexdata.
    pub direct_reads: bool,
    /// Accept input without indexdata for a re-encode, which needs it for its
    /// per-kind phases. Without a re-encode it has no effect.
    pub allow_unindexed: bool,
    /// Header fields to write instead of the input's.
    pub header: HeaderOverrides,
}

/// What [`degrade`] wrote.
#[non_exhaustive]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct DegradeStats {
    /// Data blobs written.
    pub blobs_written: u64,
    /// Elements encoded anew. A run without a re-encode copies its blobs
    /// uncounted, and has 0.
    pub elements_reencoded: u64,
    /// Elements removed by `drop_ids`, measured: every occurrence of each
    /// selected ID, so at least N and exactly N on unique-ID input.
    pub dropped: u64,
}

impl DegradeStats {
    /// The command line's summary of a run with `flags`.
    pub fn write_summary(
        &self,
        flags: DegradeFlags,
        w: &mut impl std::io::Write,
    ) -> std::io::Result<()> {
        let applied: Vec<&str> = flags
            .operations()
            .into_iter()
            .filter_map(|(enabled, _, name)| if enabled { Some(name) } else { None })
            .collect();
        let applied = applied.join(" ");
        if flags.reencode.is_none() {
            return writeln!(
                w,
                "Degraded {} blobs (applied: {applied})",
                self.blobs_written
            );
        }
        let dropped = if self.dropped > 0 {
            format!(" (dropped {} elements)", self.dropped)
        } else {
            String::new()
        };
        writeln!(
            w,
            "Degraded {} elements across {} blobs{dropped} (applied: {applied})",
            self.elements_reencoded, self.blobs_written,
        )
    }
}

/// Apply the degradations of `flags` to `input` and write the result.
///
/// The route is chosen from [`DegradeFlags::reencode`] alone, before the
/// input is opened. The passthrough reads the input once, sequentially, so any
/// readable input serves it, a FIFO included (with buffered reads). The decode
/// path reads it in several passes, so there it must be a regular file
/// (`InvalidArgument` otherwise) and is pinned for the run (see
/// [`PinnedInput`](crate::PinnedInput)). A caller's pin is
/// used as it is on either route; where a later open cannot reach the
/// pinned file, an input replaced mid-run fails with `InputReplaced` and
/// nothing is published.
pub fn degrade<'a>(
    input: impl Into<InputSource<'a>>,
    output: impl crate::output::BindOutput,
    flags: DegradeFlags,
    options: &DegradeOptions,
    host: &crate::host::Host,
) -> Result<DegradeStats> {
    let host = &host.enter()?;
    let output = crate::output::bind_unissued(output, &host.invocation)?;
    host.invocation.check()?;
    let result = degrade_to(input.into(), &output, flags, options, host)?;
    output.publish_with(result)
}

/// [`degrade`] writing to a borrowed output it does not publish.
#[allow(clippy::too_many_lines)]
#[cfg_attr(feature = "hotpath", hotpath::measure)]
fn degrade_to(
    input: InputSource<'_>,
    output: &crate::output::BoundOutput,
    flags: DegradeFlags,
    options: &DegradeOptions,
    host: &crate::host::Entered<'_>,
) -> Result<DegradeStats> {
    if !flags.any() {
        let names: Vec<&str> = flags
            .operations()
            .into_iter()
            .filter_map(|(_, top_level, name)| top_level.then_some(name))
            .collect();
        return Err(Error::invalid_argument(format!(
            "degrade requires at least one transformation ({})",
            names.join(", ")
        )));
    }
    // The decode path rebuilds each blob's hints from the elements it just
    // re-encoded, so a corrupt hint written there would be overwritten by a
    // correct one. Refuse rather than accept a flag that would do nothing.
    if (flags.corrupt_tagdata || flags.corrupt_indexdata || flags.corrupt_indexdata_kind)
        && flags.reencode.is_some()
    {
        return Err(Error::invalid_argument(
            "corrupt_tagdata, corrupt_indexdata and corrupt_indexdata_kind are \
             header-only rewrites and cannot be combined with reencode, which \
             would rebuild the hint correctly",
        ));
    }
    if flags.strip_tagdata && flags.corrupt_tagdata {
        return Err(Error::invalid_argument(
            "strip_tagdata and corrupt_tagdata are mutually exclusive: \
             both rewrite BlobHeader field 4, one to nothing and one to a \
             deliberately wrong index",
        ));
    }
    if flags.strip_indexdata && (flags.corrupt_indexdata || flags.corrupt_indexdata_kind) {
        return Err(Error::invalid_argument(
            "strip_indexdata is mutually exclusive with corrupt_indexdata and \
             corrupt_indexdata_kind: all three rewrite BlobHeader field 2, \
             one to nothing and the others to a deliberately wrong index",
        ));
    }
    // Both unsort shapes are impossible at a cap of 1, which puts every
    // element in its own block. An intra-blob inversion needs two same-kind
    // elements inside one block. A cross-blob overlap needs two blobs whose
    // ranges meet, and single-element blobs of distinct IDs never do: the
    // swap only yields a descending file-order step between disjoint blobs,
    // which `sort`'s planner (blobs ordered by first ID) restores by
    // permuting blobs, never reaching its overlap rewrite. Repeated IDs on
    // history input do overlap at cap 1, but plain cap-1 packing produces
    // that without a swap. Reject rather than emit a different workload.
    if let Some(reencode) = flags.reencode
        && reencode.block_cap.get() < 2
    {
        match reencode.unsort {
            Some(Unsort::IntraBlob) => {
                return Err(Error::invalid_argument(
                    "an intra-blob unsort needs a block cap of at least 2: an \
                     intra-blob inversion requires at least two same-kind elements \
                     inside one output block, which a cap of 1 cannot hold",
                ));
            }
            Some(Unsort::CrossBlob) => {
                return Err(Error::invalid_argument(
                    "a cross-blob unsort needs a block cap of at least 2: \
                     single-element blobs of distinct IDs never have \
                     overlapping ranges, so a cap of 1 cannot produce the overlap",
                ));
            }
            None => {}
        }
    }

    let reencode = flags.reencode;
    let unsort = reencode.and_then(|r| r.unsort);
    host.invocation
        .counter("degrade_reencode", reencode.is_some());
    host.invocation
        .counter("degrade_unsort", unsort == Some(Unsort::CrossBlob));
    host.invocation
        .counter("degrade_unsort_intra", unsort == Some(Unsort::IntraBlob));
    host.invocation.counter(
        "degrade_strip_locations",
        reencode.is_some_and(|r| r.strip_locations),
    );
    host.invocation
        .counter("degrade_strip_indexdata", flags.strip_indexdata);
    host.invocation
        .counter("degrade_strip_tagdata", flags.strip_tagdata);
    host.invocation
        .counter("degrade_corrupt_tagdata", flags.corrupt_tagdata);
    host.invocation
        .counter("degrade_corrupt_indexdata", flags.corrupt_indexdata);
    host.invocation.counter(
        "degrade_corrupt_indexdata_kind",
        flags.corrupt_indexdata_kind,
    );
    host.invocation
        .counter("degrade_strip_bbox", flags.strip_bbox);
    let drop_ids = reencode.and_then(|r| r.drop_ids);
    host.invocation
        .counter("degrade_drop_ids", drop_ids.is_some());
    if let Some(spec) = drop_ids {
        // Both are user-supplied u64s and have always been emitted as their
        // bit pattern reinterpreted as i64 (a value from 2^63 up arrives
        // negative), so they keep that rather than the saturation
        // `emit_counter` applies to an unsigned count.
        host.invocation
            .counter("degrade_drop_n", spec.n.get().cast_signed());
        host.invocation
            .counter("degrade_drop_seed", spec.seed.cast_signed());
    }

    let stats = if let Some(reencode) = reencode {
        // The cap is a re-encode setting: a passthrough run has none to report.
        host.invocation
            .counter("degrade_block_cap", reencode.block_cap.get());
        degrade_decode_path(input, output, flags, reencode, options, host)?
    } else {
        degrade_passthrough(input, output, flags, options, host)?
    };

    host.invocation
        .counter("degrade_blobs_written", stats.blobs_written);
    host.invocation
        .counter("degrade_elements_written", stats.elements_reencoded);
    host.invocation
        .counter("degrade_dropped_elements", stats.dropped);

    Ok(stats)
}

// ---------------------------------------------------------------------------
// Passthrough: header edits only (no reencode)
// ---------------------------------------------------------------------------

/// Build the OSMHeader payload (raw `HeaderBlock` protobuf bytes) for the
/// passthrough path.
///
/// The passthrough copies every blob payload and every `BlobHeader` field but
/// the targeted hint, so the input header still describes the output: it is
/// forwarded field for field by
/// [`output_header::verbatim`](super::output_header::verbatim). `source`,
/// every optional feature (`Sort.Type_then_ID`, `LocationsOnWays`,
/// `pbfhogg.WayMembers-v1`, `pbfhogg.SharedNodePins-v1`, custom extension
/// features), the writing program, the replication metadata and unknown
/// fields survive byte for byte. `--strip-bbox` removes the bbox, and each
/// `--generator` / `--output-header` override replaces only the field it
/// names, so adding `--generator` no longer changes the declared features.
///
/// The header is deliberately not decoded, so a required feature pbfhogg
/// does not implement is forwarded rather than refused: no `PrimitiveBlock`
/// is decoded, and the requirement travels with the OSMData payloads it
/// governs.
///
/// Reads the first frame from `frames`, so the caller goes on to the data
/// frames through the same walk.
fn passthrough_header_bytes(
    frames: &mut Frames<FileReader>,
    input: &std::path::Path,
    flags: DegradeFlags,
    overrides: &HeaderOverrides,
) -> Result<Vec<u8>> {
    // The OSMHeader is always the first blob in a well-formed PBF.
    let frame = frames
        .next_raw()?
        .ok_or_else(|| crate::error::new_missing_header(input))?;
    let locate = |e: Error| frames.locate(frame.id, e);
    if !matches!(frame.blob_type, BlobKind::OsmHeader) {
        return Err(crate::error::new_missing_header(input));
    }
    let mut header_block = Vec::new();
    crate::read::decompress::decompress_blob_raw_into(frame.blob_bytes(), &mut header_block)
        .map_err(locate)?;
    super::output_header::verbatim(&header_block, flags.strip_bbox, overrides).map_err(locate)
}

/// Raw blob frame iteration that applies the requested header edits to each
/// `BlobHeader` (clearing or rewriting `indexdata` and/or `tagdata`) while
/// preserving every other header field and the entire blob payload
/// byte-for-byte.
///
/// Each output `BlobHeader` is the input header with only the targeted
/// field(s) changed - so the untargeted hint keeps its exact original bytes
/// (a v1 index is never upgraded to v2, an undeserializable index is never
/// dropped), and `WayMembers-v1` (field 5) plus any unknown/extension fields
/// carry through unchanged. Blob payload bytes are forwarded verbatim -
/// inline `LocationsOnWays` coordinates, sortedness, compression and every
/// element-level property pass through unchanged; `options.compression`
/// frames only the OSMHeader. The output's `LocationsOnWays` and
/// `Sort.Type_then_ID` header features are preserved when the input declared
/// them, since the blob bytes still encode that data. `indexdata` survives
/// unless `--strip-indexdata` clears it or `--corrupt-indexdata` /
/// `--corrupt-indexdata-kind` replaces it; `tagdata` survives unless
/// `--strip-tagdata` clears it or `--corrupt-tagdata` replaces it - so
/// `--strip-tagdata` alone yields a still-indexed file.
#[cfg_attr(feature = "hotpath", hotpath::measure)]
fn degrade_passthrough(
    source: InputSource<'_>,
    output: &crate::output::BoundOutput,
    flags: DegradeFlags,
    options: &DegradeOptions,
    host: &crate::host::Entered<'_>,
) -> Result<DegradeStats> {
    // Keep the raw-frame walk and copy. Reading directly into the rewritten
    // frame usually saved producer time on buffered Germany strip-indexdata.
    // More time went into writer submission, and flush variation left wall
    // results mixed across twelve warm pairs. Sending each frame to the
    // writer as its new header plus a range of the source, so the body never
    // enters userspace, is declined for the same reason: the copy it removes
    // measured 1-2% or noise here and in cat's reframe and ALTW's
    // passthrough, and cat's large win came from writeback instead.
    // See reference/performance/repack-degrade.md.

    // One open, one sequential traversal: the header frame and then every
    // data frame come from this reader, so the run reads exactly one file
    // whatever happens to the path after the open. That is why this route
    // takes no pin of its own (a FIFO or stdin serves it, buffered) and the
    // decode path does; a caller's pin is opened as the file it pinned.
    let input = source.path();
    let mut frames = Frames::of_file_input(
        FileReader::open_in(source, options.direct_reads, &host.invocation)?,
        input,
        host,
    );
    let header_bytes = passthrough_header_bytes(&mut frames, input, flags, &options.header)?;

    let mut writer = writer_from_header_bytes(
        output,
        options.compression,
        &header_bytes,
        options.backend.unwrap_or(OutputBackend::Buffered),
        host,
    )?;

    let mut blobs_written: u64 = 0;

    host.invocation.marker("DEGRADE_PASSTHROUGH_START");
    let mut reframe = |frames: &Frames<FileReader>, frame: RawBlobFrame| -> Result<()> {
        match &frame.blob_type {
            BlobKind::OsmHeader => {}
            BlobKind::OsmData => {
                // Preserve every original BlobHeader field verbatim and clear
                // only the field(s) the active strip flags target. Working
                // from the original header bytes (not parsed values) keeps the
                // untouched indexdata byte-identical - a v1 index stays v1 -
                // and carries WayMembers-v1 and any unknown header fields
                // through unchanged.
                let corrupt_index = corrupted_index(frame.index(), flags);
                // A blob with no readable indexdata (absent, or bytes the
                // reader treats as absent) has nothing to corrupt: refuse
                // rather than write it back honest while the flag reads as
                // applied.
                if corrupt_index.is_none()
                    && (flags.corrupt_indexdata || flags.corrupt_indexdata_kind)
                {
                    return Err(frames.locate(
                        frame.id,
                        Error::invalid_data(
                            "corrupt_indexdata and corrupt_indexdata_kind rewrite a \
                             readable indexdata, and this blob has none",
                        ),
                    ));
                }
                let reframed = reframe_raw(
                    frame.header_bytes(),
                    frame.blob_bytes(),
                    flags.strip_indexdata || corrupt_index.is_some(),
                    flags.strip_tagdata || flags.corrupt_tagdata,
                    flags.corrupt_tagdata,
                    corrupt_index,
                )
                .map_err(|e| frames.locate(frame.id, e))?;
                writer.write_raw_owned(reframed)?;
                blobs_written += 1;
            }
            _ => {}
        }
        Ok(())
    };
    frames.with_read_ahead(host, |frames| -> Result<()> {
        while let Some(frame) = frames.next_raw()? {
            reframe(frames, frame)?;
        }
        Ok(())
    })?;
    host.invocation.marker("DEGRADE_PASSTHROUGH_END");

    host.invocation.marker("DEGRADE_FLUSH_START");
    writer.flush()?;
    host.invocation.marker("DEGRADE_FLUSH_END");

    Ok(DegradeStats {
        blobs_written,
        elements_reencoded: 0,
        dropped: 0,
    })
}

/// The key a `--corrupt-tagdata` index claims the blob carries. Chosen so no
/// real OSM tag can collide with it: any expression naming it would have to be
/// written on purpose.
const CORRUPT_TAGDATA_KEY: &[u8] = b"pbfhogg:degrade:no-such-key";

/// The lying `BlobIndex` to write for one blob, or `None` when no
/// index-corrupting flag is active.
///
/// Both corruptions go through `BlobIndex::serialize`, the same encoder the
/// honest path uses, so what lands on the wire is a structurally valid v2
/// index that deserializes to exactly the values set here. That is the whole
/// point: a malformed index would be rejected by the reader's own validation
/// and every test built on it would be proving that validation works rather
/// than that the consumer stops believing a plausible lie.
fn corrupted_index(
    base: Option<crate::blob_meta::BlobIndex>,
    flags: DegradeFlags,
) -> Option<crate::blob_meta::BlobIndex> {
    if !flags.corrupt_indexdata && !flags.corrupt_indexdata_kind {
        return None;
    }
    let mut index = base?;
    if flags.corrupt_indexdata {
        // Down where up would be more than any reader takes for a claim.
        let by = CORRUPT_INDEXDATA_INFLATION.cast_unsigned();
        index.count = if index.count + by <= crate::MAX_BLOB_MESSAGE_SIZE {
            index.count + by
        } else {
            index.count - by
        };
        index.max_id = index.max_id.saturating_add(CORRUPT_INDEXDATA_INFLATION);
    }
    if flags.corrupt_indexdata_kind {
        index.kind = match index.kind {
            crate::ElementKind::Node => crate::ElementKind::Way,
            crate::ElementKind::Way => crate::ElementKind::Relation,
            crate::ElementKind::Relation => crate::ElementKind::Node,
        };
    }
    Some(index)
}

/// Reframe a raw OSMData blob, re-emitting its original `BlobHeader` with only
/// the flagged hint fields removed - `indexdata` (field 2) under
/// `strip_indexdata`, `tagdata` (field 4) under `strip_tagdata`. Every other
/// header field is copied through byte-for-byte via `strip_blob_header_fields`,
/// so the preserved `indexdata` keeps its exact on-wire form (a 26-byte v1
/// index is never upgraded to the 42-byte v2 layout), and `WayMembers-v1`
/// (field 5) plus any unknown/extension fields survive untouched. The blob
/// payload bytes - and therefore the preserved `datasize` (field 3) - are
/// copied verbatim. A header the corruption re-emits push to the reader's
/// `MAX_BLOB_HEADER_SIZE` or beyond is refused
/// ([`OversizePart::RewrittenHeader`](crate::OversizePart::RewrittenHeader)).
fn reframe_raw(
    header_bytes: &[u8],
    blob_bytes: &[u8],
    strip_indexdata: bool,
    strip_tagdata: bool,
    corrupt_tagdata: bool,
    corrupt_index: Option<crate::blob_meta::BlobIndex>,
) -> Result<Vec<u8>> {
    let mut strip_fields: Vec<BlobHeaderField> = Vec::with_capacity(2);
    if strip_indexdata {
        strip_fields.push(BlobHeaderField::Indexdata);
    }
    if strip_tagdata {
        strip_fields.push(BlobHeaderField::Tagdata);
    }
    let mut header_buf = Vec::new();
    strip_blob_header_fields(header_bytes, &strip_fields, &mut header_buf)?;
    if let Some(index) = corrupt_index {
        // Field 2 was just removed above; re-emit the lying index built by
        // `corrupted_index`.
        protohoggr::encode_bytes_field(&mut header_buf, 2, &index.serialize());
    }
    if corrupt_tagdata {
        // Field 4 was just removed above; re-emit it carrying an index that
        // parses cleanly and describes a blob other than this one.
        let bogus = crate::blob_meta::encode_tag_index(std::iter::once(CORRUPT_TAGDATA_KEY))
            .ok_or_else(|| Error::internal("could not encode the corrupt tag index"))?;
        protohoggr::encode_bytes_field(&mut header_buf, 4, &bogus);
    }
    // The frame goes to `write_raw_owned`, which trusts its framing, so the
    // reader's header bound is enforced here. Stripping only shrinks the
    // header; the corruption re-emits above can grow one that was already near
    // the limit (a large WayMembers or unknown field, or a 26-byte v1 index
    // replaced by a 42-byte one). Refuse rather than drop a field: dropping
    // the requested lie would leave the flag reading as applied, and dropping
    // an untargeted field changes what the user did not ask to touch.
    if header_buf.len() as u64 >= crate::blob::MAX_BLOB_HEADER_SIZE {
        return Err(crate::error::new_blob_too_large(
            crate::OversizePart::RewrittenHeader,
            header_buf.len() as u64,
            crate::blob::MAX_BLOB_HEADER_SIZE,
        ));
    }
    let header_len = u32::try_from(header_buf.len())
        .map_err(|_| Error::internal("a BlobHeader under the size limit fits u32"))?;
    let total_len = 4 + header_buf.len() + blob_bytes.len();
    let mut out = Vec::with_capacity(total_len);
    out.extend_from_slice(&header_len.to_be_bytes());
    out.extend_from_slice(&header_buf);
    out.extend_from_slice(blob_bytes);
    Ok(out)
}

// ---------------------------------------------------------------------------
// Decode path: a Reencode, with optional --strip-indexdata / --strip-tagdata / --strip-bbox
// ---------------------------------------------------------------------------

/// An input blob's matching elements, owned for the merge thread's builder:
/// under either unsort mode, so the merge thread can apply the swap.
enum KindPayload {
    Nodes(Vec<OwnedNode>),
    Ways(Vec<OwnedWay>),
    Relations(Vec<OwnedRelation>),
}

impl KindPayload {
    fn with_capacity(kind: ElementKind, capacity: usize) -> Self {
        match kind {
            ElementKind::Node => Self::Nodes(Vec::with_capacity(capacity)),
            ElementKind::Way => Self::Ways(Vec::with_capacity(capacity)),
            ElementKind::Relation => Self::Relations(Vec::with_capacity(capacity)),
        }
    }

    fn len(&self) -> usize {
        match self {
            Self::Nodes(v) => v.len(),
            Self::Ways(v) => v.len(),
            Self::Relations(v) => v.len(),
        }
    }

    /// Encode one input blob's records, closing its last block at the
    /// same boundary as the consumer's intra-blob path.
    fn encode(self, bb: &mut BlockBuilder) -> Result<Vec<OwnedBlock>> {
        let mut blocks = Vec::new();
        match self {
            Self::Nodes(records) => {
                for node in records {
                    crate::owned::write_single_node_local(&node, bb, &mut blocks)?;
                }
            }
            Self::Ways(records) => {
                for way in records {
                    crate::owned::write_single_way_local(&way, bb, &mut blocks)?;
                }
            }
            Self::Relations(records) => {
                for relation in records {
                    crate::owned::write_single_relation_local(&relation, bb, &mut blocks)?;
                }
            }
        }
        flush_local(bb, &mut blocks)?;
        Ok(blocks)
    }
}

/// One worker's output for one input blob.
enum WorkerOutput {
    /// Without an unsort mode: the blob's matching elements re-encoded and
    /// framed by the worker, blocks of `block_cap` and the remainder as its
    /// own block, which is the block the merge thread's boundary flush made
    /// of it when it re-encoded remainders itself.
    Framed { frames: Vec<Vec<u8>>, elements: u64 },
    /// After the intra-blob splice settles, the worker encodes a whole input
    /// blob and the ordered consumer sends its blocks to the framing writer.
    Encoded {
        blocks: Vec<OwnedBlock>,
        elements: u64,
    },
    /// An input tail for the ordered splice or cross-blob batch. Cross-blob
    /// unsort charges the allocation to its encoder batch.
    Owned { records: KindPayload, bytes: usize },
}

/// Per-kind unsort state held on the merge thread. It moves records by ID
/// run (the consecutive records of one ID, one per version on a history
/// file), never splitting the two records it reorders out of one ID, so a
/// move it reports always changes the ID sequence. On unique-ID input every
/// run is one record and both modes are the plain adjacent-pair swap.
///
/// - `--unsort` (cross-blob overlap): holds the records of the ID at
///   surviving same-kind position `block_cap`, from that position on (a
///   run begun before it keeps its earlier versions in place), writes the
///   first record of the next distinct ID, then the held records in
///   arrival order. With no next distinct ID the held records are
///   replayed in order and the mode does not fire. With the
///   boundary flush suppressed the central builder packs to `block_cap`,
///   so that record fills and flushes the current output block and the
///   held smaller ID opens the next one: one descending output boundary,
///   every blob internally ID-monotone. The held run is one ID's records,
///   unbounded by the cap; this mode generates adversarial test inputs.
/// - `--unsort-intra` (intra-blob inversion): buffers the first two ID
///   runs, at most `block_cap` records, and once the second run is
///   complete writes it before the first into the empty central builder,
///   so the descending step and both runs sit inside one blob. Input-blob
///   boundaries met while buffering are replayed as flushes after the pair
///   (and before the record that completed it, if that came from a later
///   input blob), so unique-ID output matches the record-pair swap. If the
///   two runs do not fit one block the records are replayed in arrival
///   order and the mode does not fire for that kind.
///
/// `fired` means the move was made. On input already canonically ordered
/// it certifies the introduced disorder; on unordered input it does not.
struct UnsortKindState {
    mode: Unsort,
    cap: usize,
    /// Surviving same-kind records seen before the buffer started.
    seen: u64,
    /// Buffered records with the ordinal of the input blob they came from.
    buf: Vec<(OwnedElement, u64)>,
    /// Intra only: the first run's length, once the second run has begun.
    first_run: Option<usize>,
    fired: bool,
    /// The move was made or abandoned; records pass straight through.
    done: bool,
}

impl UnsortKindState {
    fn new(mode: Unsort, cap: usize) -> Self {
        Self {
            mode,
            cap,
            seen: 0,
            buf: Vec::new(),
            first_run: None,
            fired: false,
            done: false,
        }
    }

    /// The 1-based surviving position whose run is held.
    fn hold_at(&self) -> u64 {
        match self.mode {
            Unsort::CrossBlob => self.cap as u64,
            Unsort::IntraBlob => 1,
        }
    }

    /// Feed one surviving record from input blob `blob`.
    fn push(
        &mut self,
        elem: OwnedElement,
        blob: u64,
        bb: &mut BlockBuilder,
        output: &mut Vec<OwnedBlock>,
    ) -> crate::Result<()> {
        if self.done {
            return write_owned_to_central(&elem, bb, output);
        }
        if self.buf.is_empty() {
            if self.seen + 1 == self.hold_at() {
                self.buf.push((elem, blob));
                return Ok(());
            }
            self.seen += 1;
            return write_owned_to_central(&elem, bb, output);
        }
        let first_id = self.buf[0].0.id();
        match self.mode {
            Unsort::CrossBlob => {
                if elem.id() == first_id {
                    self.buf.push((elem, blob));
                    return Ok(());
                }
                write_owned_to_central(&elem, bb, output)?;
                for (held, _) in self.buf.drain(..) {
                    write_owned_to_central(&held, bb, output)?;
                }
                self.fired = true;
                self.done = true;
                Ok(())
            }
            Unsort::IntraBlob => {
                let joins = match self.first_run {
                    None => elem.id() == first_id,
                    Some(n) => elem.id() == self.buf[n].0.id(),
                };
                if !joins && self.first_run.is_some() {
                    return self.commit_intra(Some((elem, blob)), bb, output);
                }
                if !joins {
                    self.first_run = Some(self.buf.len());
                }
                self.buf.push((elem, blob));
                if self.buf.len() > self.cap {
                    self.replay(bb, output)?;
                }
                Ok(())
            }
        }
    }

    /// Intra: write the second run, then the first, then `next` (the record
    /// that proved the second run complete, absent at end of phase).
    fn commit_intra(
        &mut self,
        next: Option<(OwnedElement, u64)>,
        bb: &mut BlockBuilder,
        output: &mut Vec<OwnedBlock>,
    ) -> crate::Result<()> {
        let Some(n) = self.first_run else {
            return Err(crate::error::Error::internal(
                "an intra unsort commit without a second ID run",
            ));
        };
        let last_blob = self.buf.last().map_or(0, |(_, b)| *b);
        let mut buf = std::mem::take(&mut self.buf);
        let second = buf.split_off(n);
        for (e, _) in second.iter().chain(buf.iter()) {
            write_owned_to_central(e, bb, output)?;
        }
        self.fired = true;
        self.done = true;
        if let Some((e, blob)) = next {
            if blob > last_blob && !bb.is_empty() {
                flush_local(bb, output)?;
            }
            write_owned_to_central(&e, bb, output)?;
        }
        Ok(())
    }

    /// Write the buffer in arrival order, reapplying the input-blob
    /// boundary flushes it was held across (intra), and give up the move.
    fn replay(&mut self, bb: &mut BlockBuilder, output: &mut Vec<OwnedBlock>) -> crate::Result<()> {
        let flush_on_boundary = !self.mode_suppresses_flush();
        let mut prev: Option<u64> = None;
        for (e, blob) in self.buf.drain(..) {
            if flush_on_boundary && prev.is_some_and(|p| blob > p) && !bb.is_empty() {
                flush_local(bb, output)?;
            }
            prev = Some(blob);
            write_owned_to_central(&e, bb, output)?;
        }
        self.done = true;
        Ok(())
    }

    fn mode_suppresses_flush(&self) -> bool {
        matches!(self.mode, Unsort::CrossBlob)
    }

    /// End of phase: an intra pair complete at EOF commits; anything else
    /// still buffered goes back in arrival order, unfired.
    fn finish(&mut self, bb: &mut BlockBuilder, output: &mut Vec<OwnedBlock>) -> crate::Result<()> {
        if self.buf.is_empty() {
            return Ok(());
        }
        if matches!(self.mode, Unsort::IntraBlob) && self.first_run.is_some() {
            return self.commit_intra(None, bb, output);
        }
        self.replay(bb, output)
    }
}

#[allow(clippy::too_many_lines)]
#[cfg_attr(feature = "hotpath", hotpath::measure)]
fn degrade_decode_path(
    input: InputSource<'_>,
    output: &crate::output::BoundOutput,
    flags: DegradeFlags,
    reencode: Reencode,
    options: &DegradeOptions,
    host: &crate::host::Entered<'_>,
) -> Result<DegradeStats> {
    let DegradeOptions {
        compression,
        backend,
        direct_reads: direct_io,
        allow_unindexed,
        header: ref overrides,
    } = *options;

    // The input is opened three times, each through its own open file
    // description: the indexdata probe, the header reader, then the schedule
    // walk whose descriptor the drop selection and every per-kind pool
    // pread (its fstat is the pre-allocation bound below). All three are
    // derived from this one pin, so a file renamed over the input mid-run
    // cannot be probed, headed and re-encoded partly from each file: where
    // `/proc/self/fd` reopens the pin every open reaches the pinned file,
    // otherwise on Unix a replaced input fails the run (`PinnedInput` says
    // what it does off Unix). Taken before any other open of the input.
    let pin = input.pin(host)?;
    let input = &pin;

    require_indexdata(
        input,
        direct_io,
        allow_unindexed,
        "input PBF has no blob-level indexdata. Without it, degrade's decode path \
         decompresses every blob in its first phase to learn which kinds each \
         holds before its per-kind phases can skip any.",
        host,
    )?;

    let header = ElementReader::open_in(input, direct_io, host)?
        .header()
        .clone();

    // Every way is re-encoded without inline coordinates or prepass fields;
    // under --strip-locations that is the request, not a loss to warn about.
    let facts = OutputFacts {
        order: if reencode.unsort.is_some() {
            Order::Unsorted
        } else {
            Order::AsInput
        },
        bbox: if flags.strip_bbox {
            Bbox::Drop
        } else {
            Bbox::Carry
        },
        ..OutputFacts::carry(if reencode.strip_locations {
            Ways::Stripped
        } else {
            Ways::Reencoded
        })
    };
    // The walk descriptor's fstat is the preallocation budget for the
    // caller-supplied cap: compressed input can expand to more elements than
    // bytes, and the vectors grow as needed without changing the requested
    // block cap.
    let prealloc_bound_of = |file: &crate::read::input::InputFile| -> Result<usize> {
        Ok(usize::try_from(file.file().metadata()?.len()).unwrap_or(usize::MAX))
    };
    let open_writer = || -> Result<PbfWriter<FileWriter>> {
        let header_bytes = super::output_header::build_one(&header, &facts, overrides, host)?.bytes;
        writer_from_header_bytes(
            output,
            compression,
            &header_bytes,
            backend.unwrap_or(OutputBackend::Buffered),
            host,
        )
    };
    let phase = |file: &crate::read::input::InputFile,
                 entries: PhaseEntries<'_>,
                 kind: ElementKind,
                 prealloc_bound: usize,
                 drop: Option<&FxHashSet<i64>>,
                 writer: &mut PbfWriter<FileWriter>,
                 held: Option<&mut dyn FnMut(usize, ElementKindSet)>| {
        run_kind_phase(
            file,
            entries,
            kind,
            reencode,
            prealloc_bound,
            flags,
            compression,
            drop,
            writer,
            held,
            host,
        )
    };

    let mut drop_occurrences: u64 = 0;
    let shared_file;
    let prealloc_bound;
    let mut writer;
    let drop_sets;
    let node_stats;
    // Keep the per-kind rewrite schedules to preserve output order and blob
    // boundaries. On a forced unindexed input, the first phase that reads
    // every blob (the drop selection, else the node phase) records the
    // kinds each holds, and each later phase reads only the blobs holding
    // its kind, never every blob once per phase. Without `--drop-ids` a
    // node-only blob is inflated once and a blob of a later kind twice; with
    // it, a one-kind blob twice (selection, its rewrite). One inflation per
    // blob would need a spool of the later kinds (forced repack's shape).
    let (way_schedule, rel_schedule) = if let Some(spec) = reencode.drop_ids {
        // Selection needs every blob's candidates, and must finish before the
        // writer opens: an over-large N must not leave a header-only output
        // behind. So this route completes the walk first.
        //
        // That barrier does not itself force the completed walk: selection
        // could read each blob's smallest-N candidates on the walk's stream
        // and reduce them globally after it, the writer still opening only
        // once the walk, the selection and the distinct-count check are
        // done. It is not done because `--drop-ids` makes fixtures for
        // benchmarks and tests, not a production cold workload, so the walk
        // it would overlap (about 1.25 s cold on Germany) buys nothing a
        // user waits on. A port would also have to keep the node, way,
        // relation precedence among payload errors the phased selection has.
        //
        // The selection checks IDs and structure only. A fault in a field it
        // does not read is refused by the output phases instead, so on a file
        // with several faults an over-large N, or a fault selection does
        // check, can be reported first.
        let (schedules, file, _max_ids) = crate::scan::classify::build_classify_schedules_split(
            input,
            crate::scan::classify::KindClaims::Refuse,
            host,
        )?;
        let bound = prealloc_bound_of(&file)?;
        host.invocation.marker("DEGRADE_DROP_SELECT_START");
        let (sets, occurrences, held) = select_drop_sets(&file, &schedules, spec, host)?;
        host.invocation.marker("DEGRADE_DROP_SELECT_END");
        drop_occurrences = occurrences;
        let mut opened = open_writer()?;
        // An unindexed file's selection saw every blob's kinds, so each
        // output phase reads only the blobs holding its kind.
        let (node_schedule, ways, relations) = match (schedules, held) {
            (
                KindSchedules::Indexed {
                    nodes,
                    ways,
                    relations,
                },
                _,
            ) => (nodes, ways, relations),
            // The selection checks IDs and framing only, so the rewrite owes
            // every blob its full validation: a blob holding no element at
            // all stays in the node phase, where it is validated and
            // writes nothing, as when every phase read every blob.
            (KindSchedules::Unindexed(_), Some(observed)) => (
                observed.holding(ElementKind::Node, true),
                observed.holding(ElementKind::Way, false),
                observed.holding(ElementKind::Relation, false),
            ),
            (KindSchedules::Unindexed(_), None) => {
                return Err(Error::internal(
                    "degrade: the drop selection kept no kinds for an unindexed file",
                ));
            }
        };
        host.invocation.marker("DEGRADE_NODES_START");
        node_stats = phase(
            &file,
            PhaseEntries::Schedule(&node_schedule),
            ElementKind::Node,
            bound,
            Some(sets.for_kind(ElementKind::Node)),
            &mut opened,
            None,
        )?;
        host.invocation.marker("DEGRADE_NODES_END");
        shared_file = file;
        prealloc_bound = bound;
        writer = opened;
        drop_sets = Some(sets);
        (ways, relations)
    } else {
        // The node phase runs on the header walk's stream. Everything it does
        // is provisional, the output's opening included: a refusal from the
        // full walk outranks its errors (a defect in pbfhogg excepted), and
        // its frames reach only the staged
        // output, which a failed run discards.
        host.invocation.marker("DEGRADE_NODES_START");
        let ((file, bound, mut opened, streamed), rest) = crate::scan::classify::stream_node_phase(
            input.into(),
            crate::scan::classify::KindClaims::Refuse,
            false,
            host,
            |file, _, entries, ready| {
                let bound = prealloc_bound_of(file)?;
                let mut opened = open_writer()?;
                let stats = phase(
                    file,
                    PhaseEntries::Stream(entries, ready),
                    ElementKind::Node,
                    bound,
                    None,
                    &mut opened,
                    None,
                )?;
                Ok((file.clone(), bound, opened, stats))
            },
        )?;
        let rest = match rest {
            PhasedRest::Indexed {
                ways, relations, ..
            } => {
                node_stats = streamed;
                (ways, relations)
            }
            // A forced unindexed input published nothing: no blob's kind is
            // known before it is decoded. The node phase reads every blob and
            // records the kinds each holds; the way and relation phases read
            // only the blobs holding theirs.
            PhasedRest::Unindexed(blobs) => {
                let mut observing = crate::scan::classify::Observing::new(blobs);
                let schedule = observing.entries().to_vec();
                node_stats = phase(
                    &file,
                    PhaseEntries::Schedule(&schedule),
                    ElementKind::Node,
                    bound,
                    None,
                    &mut opened,
                    Some(&mut |position, kinds| observing.install(position, kinds)),
                )?;
                let observed = observing.finish()?;
                (
                    observed.holding(ElementKind::Way, false),
                    observed.holding(ElementKind::Relation, false),
                )
            }
        };
        host.invocation.marker("DEGRADE_NODES_END");
        shared_file = file;
        prealloc_bound = bound;
        writer = opened;
        drop_sets = None;
        rest
    };

    let mut blobs_written: u64 = 0;
    let mut elements_written: u64 = 0;
    let mut unsort_fired = [false; 3];
    let s = node_stats;
    blobs_written += s.blobs;
    elements_written += s.elements;
    unsort_fired[0] = s.unsort_fired;

    host.invocation.marker("DEGRADE_WAYS_START");
    let s = phase(
        &shared_file,
        PhaseEntries::Schedule(&way_schedule),
        ElementKind::Way,
        prealloc_bound,
        drop_sets
            .as_ref()
            .map(|sets| sets.for_kind(ElementKind::Way)),
        &mut writer,
        None,
    )?;
    host.invocation.marker("DEGRADE_WAYS_END");
    blobs_written += s.blobs;
    elements_written += s.elements;
    unsort_fired[1] = s.unsort_fired;

    host.invocation.marker("DEGRADE_RELATIONS_START");
    let s = phase(
        &shared_file,
        PhaseEntries::Schedule(&rel_schedule),
        ElementKind::Relation,
        prealloc_bound,
        drop_sets
            .as_ref()
            .map(|sets| sets.for_kind(ElementKind::Relation)),
        &mut writer,
        None,
    )?;
    host.invocation.marker("DEGRADE_RELATIONS_END");
    blobs_written += s.blobs;
    elements_written += s.elements;
    unsort_fired[2] = s.unsort_fired;

    host.invocation.marker("DEGRADE_FLUSH_START");
    writer.flush()?;
    host.invocation.marker("DEGRADE_FLUSH_END");

    #[allow(clippy::cast_possible_wrap)]
    {
        host.invocation
            .counter("degrade_unsort_fired_nodes", i64::from(unsort_fired[0]));
        host.invocation
            .counter("degrade_unsort_fired_ways", i64::from(unsort_fired[1]));
        host.invocation
            .counter("degrade_unsort_fired_relations", i64::from(unsort_fired[2]));
    }

    // Both passes recognize the same element variants, so every occurrence
    // the selection counted was either written or removed. The difference
    // is the measured removal count, which exceeds N when a selected ID
    // occurs more than once.
    let dropped = if drop_sets.is_some() {
        drop_occurrences
            .checked_sub(elements_written)
            .ok_or_else(|| {
                Error::internal("degrade wrote more elements than the drop selection pass counted")
            })?
    } else {
        0
    };

    Ok(DegradeStats {
        blobs_written,
        elements_reencoded: elements_written,
        dropped,
    })
}

/// The drop selection, its occurrence count, and for an unindexed file
/// every blob bound to the kinds it holds: the selection reads every such
/// blob once, over all kinds, so the output phases read only the blobs
/// holding their kind.
type DropSelection = (DropSets, u64, Option<Observed>);

/// An unindexed file's blobs, each with the kinds its first phase saw in it.
type Observed =
    crate::scan::classify::ObservedFile<crate::scan::classify::ScheduledBlob, ElementKindSet>;

fn select_drop_sets(
    shared_file: &crate::read::input::InputFile,
    schedules: &KindSchedules,
    spec: DropSpec,
    host: &crate::host::Entered<'_>,
) -> Result<DropSelection> {
    let mut total = 0_u64;
    let mut heap = BTreeSet::new();
    let (phases, mut held) = match schedules {
        KindSchedules::Indexed {
            nodes,
            ways,
            relations,
        } => ([Some(nodes), Some(ways), Some(relations)], None),
        KindSchedules::Unindexed(blobs) => (
            [Some(blobs), None, None],
            Some(crate::scan::classify::Observing::new(blobs.clone())),
        ),
    };
    for schedule in phases.into_iter().flatten() {
        parallel_project_phase(
            shared_file,
            schedule,
            None,
            || (),
            |_, buffer, ()| select_block_keys(buffer, spec),
            |position, block_drop| {
                total += block_drop.matched;
                for key in block_drop.smallest {
                    keep_smallest(&mut heap, spec.n.get(), key);
                }
                if let Some(held) = held.as_mut() {
                    held.install(position, block_drop.kinds);
                }
            },
            host,
        )?;
    }
    // A full set proves at least `n` distinct IDs; a short one holds every
    // distinct key the input has, so its length is the exact distinct count.
    if (heap.len() as u64) < spec.n.get() {
        return Err(Error::invalid_argument(format!(
            "drop_ids: cannot drop {} unique element IDs, input has only {}",
            spec.n,
            heap.len(),
        )));
    }
    let mut sets = DropSets::default();
    for key in heap {
        sets.insert(key);
    }
    Ok((
        sets,
        total,
        held.map(crate::scan::classify::Observing::finish)
            .transpose()?,
    ))
}

fn select_block_keys(
    buffer: crate::read::block::BlockBuffer<'_>,
    spec: DropSpec,
) -> Result<BlockDrop> {
    let mut kinds = ElementKindSet::default();
    for kind in [ElementKind::Node, ElementKind::Way, ElementKind::Relation] {
        kinds.add(kind);
    }
    let mut matched = 0_u64;
    let mut heap = BTreeSet::new();
    let mut held = ElementKindSet::default();
    // The IDs arrive while the block is validated, and a refusal, a false kind
    // claim included, drops what they gave. Only what selecting an ID needs is
    // checked: the output phase reads every blob again and validates it whole
    // before the output is published.
    //
    // Across all kinds we still need only N candidates from this block:
    // any omitted key already has N distinct keys ahead of it here.
    buffer.project_ids(
        kinds,
        |kind, id| {
            let kind_byte = hash_kind(kind);
            matched += 1;
            held.add(kind);
            keep_smallest(
                &mut heap,
                spec.n.get(),
                DropKey {
                    hash: drop_hash(kind_byte, id, spec.seed),
                    kind: kind_byte,
                    id,
                },
            );
        },
        &mut NoProjection,
    )?;
    Ok(BlockDrop {
        matched,
        smallest: heap.into_iter().collect(),
        kinds: held,
    })
}

struct PhaseStats {
    blobs: u64,
    elements: u64,
    unsort_fired: bool,
}

impl PhaseStats {
    const EMPTY: Self = Self {
        blobs: 0,
        elements: 0,
        unsort_fired: false,
    };
}

/// The blobs one per-kind phase reads: a completed schedule, which the
/// ordered pool advises ahead of its window, or the entries the header walk
/// publishes while it is still discovering the file.
enum PhaseEntries<'a> {
    Schedule(&'a [crate::scan::classify::ScheduledBlob]),
    /// The node entries of the header walk's stream, and its helper
    /// admission, which the phase's pool opens once its workers exist.
    Stream(
        &'a mut dyn Iterator<Item = crate::scan::classify::ScheduledBlob>,
        &'a crate::read::header_walker::Admission,
    ),
}

/// Run one per-kind phase. Without an unsort mode every worker re-encodes
/// and frames its blob whole (blocks of the cap, then the remainder as its
/// own block), so output blobs follow the input's blob boundaries, IDs stay
/// ascending, and the merge thread only writes frames in schedule order.
/// Under either unsort mode the merge thread applies the adjacent-pair
/// swap to owned records in its central builder. `--unsort` suppresses the boundary
/// flush so the central builder packs to cap and the swap straddles a real
/// output-blob boundary (cross-blob overlap). Once the swap settles, the
/// consumer dispatches complete cap-sized blocks to the executor and
/// keeps only the boundary block in the builder. `--unsort-intra` keeps the
/// flush so the inversion stays inside the first output block. Once its
/// swap settles, decode workers can encode whole later input blobs.
#[allow(clippy::too_many_lines, clippy::too_many_arguments)]
#[cfg_attr(feature = "hotpath", hotpath::measure)]
fn run_kind_phase(
    shared_file: &crate::read::input::InputFile,
    entries: PhaseEntries<'_>,
    kind: ElementKind,
    reencode: Reencode,
    prealloc_bound: usize,
    flags: DegradeFlags,
    compression: Compression,
    drop: Option<&FxHashSet<i64>>,
    writer: &mut PbfWriter<FileWriter>,
    mut held: Option<&mut dyn FnMut(usize, ElementKindSet)>,
    host: &crate::host::Entered<'_>,
) -> Result<PhaseStats> {
    let cap = reencode.block_cap;

    // An empty schedule allocates nothing and writes nothing. A stream is not
    // pulled before its pool's workers exist (that pull admits the walk's
    // helpers), so an empty one runs the pool over nothing and writes
    // nothing either.
    if let PhaseEntries::Schedule([]) = entries {
        return Ok(PhaseStats::EMPTY);
    }
    // `held` is given the kinds of each blob the phase decodes, by its
    // position in a completed schedule.
    if held.is_some() && matches!(entries, PhaseEntries::Stream(..)) {
        return Err(Error::internal(
            "degrade: a streamed phase cannot record its blobs' kinds",
        ));
    }

    type PhaseResult = crate::Result<(WorkerOutput, ElementKindSet)>;

    let mut bb = BlockBuilder::with_element_cap_prealloc(cap, prealloc_bound);
    let mut output: Vec<OwnedBlock> = Vec::new();
    // Present only under an unsort mode; without one no element reaches the
    // central builder.
    let mut unsort = reencode
        .unsort
        .map(|mode| UnsortKindState::new(mode, cap.get()));
    let mut cross_blob = reencode
        .suppress_boundary_flush()
        .then(|| cross_blob::Batch::new(kind, cap, prealloc_bound, flags, host));
    // A worker that sees this flag can only be processing a blob after
    // those the ordered consumer already took for the splice. It needs
    // no data from that consumer beyond the decision to encode locally.
    let intra_settled = AtomicBool::new(false);
    let mut intra_worker_blobs = 0_u64;

    let mut blobs: u64 = 0;
    let mut elements: u64 = 0;

    // Each worker keeps one builder and its refs scratch across blobs. Its
    // preallocation is the default block's at most: the cap is user input,
    // and the vectors grow if a block needs more.
    let worker_init = || {
        (
            crate::commands::framed_blocks::WorkerBuilder::new(
                BlockBuilder::with_element_cap_prealloc(
                    cap,
                    prealloc_bound.min(crate::tunables::DEFAULT_ELEMENT_CAP.get()),
                ),
            ),
            Vec::<i64>::new(),
        )
    };
    let classify = |block: &crate::PrimitiveBlock,
                    state: &mut (crate::commands::framed_blocks::WorkerBuilder, Vec<i64>)|
     -> PhaseResult {
        let (worker, refs_buf) = state;
        worker_decode_kind(
            block,
            kind,
            reencode,
            &intra_settled,
            drop,
            worker,
            refs_buf,
            crate::commands::framed_blocks::FramedBlocks::with_fields(
                compression,
                &host.invocation.metrics().writer,
                !flags.strip_indexdata,
                !flags.strip_tagdata,
            ),
        )
        .map(|out| (out, block.element_kinds()))
    };
    // `position` is the blob's ordinal within this phase; the unsort replay
    // restores input-blob boundaries from it.
    let mut merge = |position: usize, (out, kinds): (WorkerOutput, ElementKindSet)| -> Result<()> {
        if let Some(held) = held.as_deref_mut() {
            held(position, kinds);
        }
        match out {
            WorkerOutput::Framed {
                frames,
                elements: n,
            } => {
                // No unsort mode: nothing is ever in the central
                // builder, so the frames go out as they are, in
                // schedule order.
                blobs += frames.len() as u64;
                for frame in frames {
                    writer.write_raw_owned(frame)?;
                }
                elements += n;
            }
            WorkerOutput::Encoded {
                mut blocks,
                elements: n,
            } => {
                // A preceding owned tail can leave a partial block at
                // its input boundary. Close it before the worker's blocks.
                if !bb.is_empty() {
                    flush_local(&mut bb, &mut output)?;
                    blobs += write_central(&mut output, writer, flags)?;
                }
                blobs += write_central(&mut blocks, writer, flags)?;
                elements += n;
                intra_worker_blobs += 1;
            }
            WorkerOutput::Owned { records, bytes } => {
                let tail_n = records.len() as u64;
                // The worker and this state both follow
                // `reencode.unsort`, so owned elements come only with it.
                let Some(state) = unsort.as_mut() else {
                    return Err(crate::error::Error::internal(
                        "a degrade worker shipped owned elements without an unsort mode",
                    ));
                };
                if state.done
                    && let Some(batch) = &mut cross_blob
                {
                    blobs += batch.push(records, bytes, &mut bb, writer)?;
                    elements += tail_n;
                    return Ok(());
                }
                // `--unsort-intra` flushes the central builder at every
                // input-blob boundary, so output blobs mirror input
                // blobs (the swap of the first two same-kind elements
                // lands inside the first output block whatever the
                // boundaries). `--unsort` suppresses the flush so the
                // central builder packs continuously to cap across
                // input blobs and the boundary swap straddles a real
                // output-blob boundary (cross-blob overlap).
                if !reencode.suppress_boundary_flush() && !bb.is_empty() {
                    flush_local(&mut bb, &mut output)?;
                }
                let was_done = state.done;
                feed_tail_unsort(records, position as u64, state, &mut bb, &mut output)?;
                if !was_done && state.done && state.mode == Unsort::IntraBlob {
                    intra_settled.store(true, Relaxed);
                }
                blobs += write_central(&mut output, writer, flags)?;
                elements += tail_n;
            }
        }
        Ok(())
    };

    // Results arrive in schedule order through the ordered pool, whose window
    // bounds the decoded payloads in flight. A write or encode error ends the
    // phase at its position.
    match entries {
        PhaseEntries::Schedule(schedule) => {
            crate::scan::classify::parallel_classify_phase_ordered(
                shared_file,
                schedule,
                None,
                None,
                worker_init,
                classify,
                &mut merge,
                host,
            )?;
        }
        PhaseEntries::Stream(rest, ready) => {
            let mut position = 0_usize;
            crate::scan::classify::run_stream_ordered(
                shared_file,
                rest,
                None,
                None,
                worker_init,
                |buffer, state| classify(&buffer.block()?, state),
                |_, _, out| {
                    let at = position;
                    position += 1;
                    merge(at, out)
                },
                host,
                Some(ready),
            )?;
        }
    }

    // End-of-phase: settle anything still buffered (its elements were
    // already counted in their input tails), then flush the central builder
    // one last time.
    if let Some(state) = unsort.as_mut() {
        state.finish(&mut bb, &mut output)?;
    }
    if let Some(batch) = &mut cross_blob {
        blobs += batch.flush(&mut bb, writer)?;
    }

    flush_local(&mut bb, &mut output)?;
    // Under the unsort modes this flush can be the writer executor's first
    // job, after the phase's pool has ended, and the pool started there idles
    // through the next phase holding the exited workers' arenas
    // (`reference/performance/memory.md`, "Idle executor threads take exited
    // workers' arenas"). That retention can raise peak anonymous memory
    // while the next phase allocates its own buffers.
    blobs += write_central(&mut output, writer, flags)?;

    if reencode.unsort == Some(Unsort::IntraBlob) {
        let counter = match kind {
            ElementKind::Node => "degrade_intra_worker_blobs_nodes",
            ElementKind::Way => "degrade_intra_worker_blobs_ways",
            ElementKind::Relation => "degrade_intra_worker_blobs_relations",
        };
        host.invocation.counter(counter, intra_worker_blobs);
    }

    Ok(PhaseStats {
        blobs,
        elements,
        unsort_fired: unsort.is_some_and(|state| state.fired),
    })
}

/// Worker body: decode and filter to one kind. Without an unsort mode,
/// re-encode every matching element through the worker's builder, each
/// block framed as it fills, the remainder as its own block. Under either
/// unsort mode the decoder gathers owned records. Once the intra-blob
/// splice settles, the worker encodes them at the input boundary.
#[cfg_attr(feature = "hotpath", hotpath::measure)]
#[allow(clippy::too_many_arguments)]
fn worker_decode_kind(
    block: &crate::PrimitiveBlock,
    kind: ElementKind,
    reencode: Reencode,
    intra_settled: &AtomicBool,
    drop: Option<&FxHashSet<i64>>,
    worker: &mut crate::commands::framed_blocks::WorkerBuilder,
    refs_buf: &mut Vec<i64>,
    mut framed: crate::commands::framed_blocks::FramedBlocks<'_>,
) -> crate::Result<WorkerOutput> {
    // Trust: the schedules (drop selection included) are built with
    // `KindClaims::Refuse`, so the pool that decoded this block has already
    // refused it if it holds an element of a kind other than the one its
    // indexdata claimed; nothing is dropped silently. An unindexed blob
    // (`--force`) carries no claim and is not refused (see the same note in
    // repack's worker_split_blob and reference/pipeline.md "Blob Filtering").
    // `element_matches_kind` already discriminates by `kind`, so no per-kind
    // match is needed.
    if reencode.unsort.is_some() {
        let total = block
            .elements()
            .filter(|e| element_matches_kind(e, kind, drop))
            .count();
        let mut tail = KindPayload::with_capacity(kind, total);
        for element in block.elements() {
            if !element_matches_kind(&element, kind, drop) {
                continue;
            }
            match (&element, &mut tail) {
                (Element::DenseNode(dn), KindPayload::Nodes(v)) => v.push(read_dense_node(dn)?),
                (Element::Node(n), KindPayload::Nodes(v)) => v.push(read_node(n)?),
                (Element::Way(w), KindPayload::Ways(v)) => v.push(read_way(w)?),
                (Element::Relation(r), KindPayload::Relations(v)) => v.push(read_relation(r)?),
                _ => {}
            }
        }
        if reencode.unsort == Some(Unsort::IntraBlob) && intra_settled.load(Relaxed) {
            return Ok(WorkerOutput::Encoded {
                elements: tail.len() as u64,
                blocks: tail.encode(worker.task()?)?,
            });
        }
        let bytes = if reencode.suppress_boundary_flush() {
            cross_blob::record_bytes(&tail)
        } else {
            0
        };
        return Ok(WorkerOutput::Owned {
            records: tail,
            bytes,
        });
    }

    let bb = worker.task()?;
    let mut elements: u64 = 0;
    let mut members_buf: Vec<MemberData<'_>> = Vec::new();
    for element in block.elements() {
        if !element_matches_kind(&element, kind, drop) {
            continue;
        }
        match (&element, kind) {
            (Element::DenseNode(dn), ElementKind::Node) => {
                ensure_node_capacity_local(bb, &mut framed)?;
                let meta = dense_node_metadata(dn)?;
                bb.add_node_dense(
                    dn.id(),
                    dn.decimicro_lat()?,
                    dn.decimicro_lon()?,
                    dn.tags(),
                    meta.as_ref(),
                );
            }
            (Element::Node(n), ElementKind::Node) => {
                ensure_node_capacity_local(bb, &mut framed)?;
                let meta = element_metadata(ElementKind::Node, n.id(), &n.info())?;
                bb.add_node_partial(
                    n.id(),
                    n.decimicro_lat()?,
                    n.decimicro_lon()?,
                    n.tags(),
                    meta.as_ref(),
                );
            }
            (Element::Way(w), ElementKind::Way) => {
                ensure_way_capacity_local(bb, &mut framed)?;
                refs_buf.clear();
                refs_buf.extend(w.refs());
                let meta = element_metadata(ElementKind::Way, w.id(), &w.info())?;
                // add_way drops inline LOW coords - the documented
                // behaviour for the decode path regardless of
                // --strip-locations.
                bb.add_way_partial(w.id(), w.tags(), refs_buf, meta.as_ref());
            }
            (Element::Relation(r), ElementKind::Relation) => {
                ensure_relation_capacity_local(bb, &mut framed)?;
                r.members_into(&mut members_buf)?;
                let meta = element_metadata(ElementKind::Relation, r.id(), &r.info())?;
                bb.add_relation_partial(r.id(), r.tags(), &members_buf, meta.as_ref());
            }
            _ => {}
        }
        elements += 1;
    }

    // The final block, framed under the same strip flags as every other.
    flush_local(bb, &mut framed)?;
    crate::retention::release_scratch(refs_buf);
    let frames = framed.frames.into_iter().map(|(_, frame)| frame).collect();

    Ok(WorkerOutput::Framed { frames, elements })
}

fn element_matches_kind(
    element: &Element<'_>,
    kind: ElementKind,
    drop: Option<&FxHashSet<i64>>,
) -> bool {
    element.kind() == kind && drop.is_none_or(|ids| !ids.contains(&element.id()))
}

/// Feed an entire unsort-mode tail into the central builder, applying the
/// per-kind ID-run move (see [`UnsortKindState`]). Elements are moved out
/// of the tail (no clones). Mid-stream cap fires append blocks to `output`.
/// `blob` is the input blob's ordinal within the phase.
fn feed_tail_unsort(
    tail: KindPayload,
    blob: u64,
    unsort: &mut UnsortKindState,
    bb: &mut BlockBuilder,
    output: &mut Vec<OwnedBlock>,
) -> crate::Result<()> {
    // Once the move is settled every record goes straight to the builder,
    // unwrapped: the per-record `OwnedElement` move measured as a wall cost.
    match tail {
        KindPayload::Nodes(v) => {
            for n in v {
                if unsort.done {
                    crate::owned::write_single_node_local(&n, bb, output)?;
                } else {
                    unsort.push(OwnedElement::Node(n), blob, bb, output)?;
                }
            }
        }
        KindPayload::Ways(v) => {
            for w in v {
                if unsort.done {
                    crate::owned::write_single_way_local(&w, bb, output)?;
                } else {
                    unsort.push(OwnedElement::Way(w), blob, bb, output)?;
                }
            }
        }
        KindPayload::Relations(v) => {
            for r in v {
                if unsort.done {
                    crate::owned::write_single_relation_local(&r, bb, output)?;
                } else {
                    unsort.push(OwnedElement::Relation(r), blob, bb, output)?;
                }
            }
        }
    }
    Ok(())
}

fn write_owned_to_central(
    element: &OwnedElement,
    bb: &mut BlockBuilder,
    output: &mut Vec<OwnedBlock>,
) -> crate::Result<()> {
    match element {
        OwnedElement::Node(n) => crate::owned::write_single_node_local(n, bb, output),
        OwnedElement::Way(w) => crate::owned::write_single_way_local(w, bb, output),
        OwnedElement::Relation(r) => crate::owned::write_single_relation_local(r, bb, output),
    }
}

/// Hand every central block in `output` to the pipelined writer, which
/// frames it on its executor and writes it in submission order, under the
/// same strip flags as the workers' frames; returns how many there were.
fn write_central(
    output: &mut Vec<OwnedBlock>,
    writer: &mut PbfWriter<FileWriter>,
    flags: DegradeFlags,
) -> Result<u64> {
    let n = output.len() as u64;
    for mut block in output.drain(..) {
        if flags.strip_tagdata {
            block.tagdata = None;
        }
        if flags.strip_indexdata {
            writer.write_primitive_block_owned_no_indexdata(block)?;
        } else {
            writer.write_primitive_block_owned(block)?;
        }
    }
    Ok(n)
}

#[cfg(test)]
mod tests {
    use super::{DropKey, drop_hash, hash_kind, keep_smallest, mix64};
    use crate::ElementKind;
    use std::collections::BTreeSet;

    const BODY: &[u8] = b"body";

    /// A `BlobHeader` of `type = OSMData`, `datasize` matching [`BODY`], an
    /// optional v1 (26-byte) indexdata, and `pad` bytes in an unknown
    /// length-delimited field standing in for a large WayMembers bitmap.
    fn header(pad: usize, v1_index: bool) -> Vec<u8> {
        let mut h = Vec::new();
        protohoggr::encode_bytes_field(&mut h, 1, b"OSMData");
        protohoggr::encode_tag(&mut h, 3, protohoggr::WIRE_VARINT);
        protohoggr::encode_varint(&mut h, BODY.len() as u64);
        if v1_index {
            let mut v1 = [0u8; 26];
            v1[0] = 0x01;
            v1[2..10].copy_from_slice(&1i64.to_le_bytes());
            v1[10..18].copy_from_slice(&100i64.to_le_bytes());
            v1[18..26].copy_from_slice(&100u64.to_le_bytes());
            protohoggr::encode_bytes_field(&mut h, 2, &v1);
        }
        protohoggr::encode_bytes_field(&mut h, 15, &vec![0xAB; pad]);
        h
    }

    /// `(corrupt_tagdata, corrupt_index)` reframe of `header(pad, v1_index)`.
    fn reframe(pad: usize, v1_index: bool, corrupt_tagdata: bool) -> crate::Result<Vec<u8>> {
        let h = header(pad, v1_index);
        let corrupt_index = v1_index.then(|| {
            let mut index =
                crate::blob_meta::BlobIndex::deserialize(&h[13..39]).expect("v1 index parses");
            index.kind = ElementKind::Way;
            index
        });
        super::reframe_raw(
            &h,
            BODY,
            corrupt_index.is_some(),
            corrupt_tagdata,
            corrupt_tagdata,
            corrupt_index,
        )
    }

    /// Both corruption re-emits grow the header; the largest header the
    /// reader accepts (limit - 1) is written with its replacement, one byte
    /// more is refused as a rewritten header rather than published.
    #[test]
    fn corruption_growth_is_refused_at_the_header_limit() {
        let limit = usize::try_from(crate::blob::MAX_BLOB_HEADER_SIZE).expect("limit fits");
        for (v1_index, corrupt_tagdata) in [(false, true), (true, false), (true, true)] {
            // Pads stay in the 3-byte length-varint range, so header length
            // is linear in pad and the growth is constant.
            let probe = 20_000;
            let small = reframe(probe, v1_index, corrupt_tagdata).expect("small header fits");
            let out_len = u32::from_be_bytes(small[..4].try_into().expect("prefix")) as usize;
            let growth = out_len - header(probe, v1_index).len();
            assert!(growth > 0, "the re-emit grows the header");

            let fit = probe + (limit - 1 - out_len);
            let out = reframe(fit, v1_index, corrupt_tagdata).expect("limit - 1 fits");
            let len = u32::from_be_bytes(out[..4].try_into().expect("prefix")) as usize;
            assert_eq!(len, limit - 1);
            assert_eq!(out.len(), 4 + len + BODY.len());
            let emitted = &out[4..4 + len];
            if corrupt_tagdata {
                let key = super::CORRUPT_TAGDATA_KEY;
                assert!(emitted.windows(key.len()).any(|w| w == key));
            }
            if v1_index {
                // The v1 index was replaced by the 42-byte layout.
                assert!(emitted.windows(2).any(|w| w == [0x12, 42]));
            }

            let err = reframe(fit + 1, v1_index, corrupt_tagdata).expect_err("limit refused");
            match err.kind() {
                crate::ErrorKind::BlobTooLarge {
                    part,
                    size,
                    limit: l,
                } => {
                    assert_eq!(*part, crate::OversizePart::RewrittenHeader);
                    assert_eq!(*size, limit as u64);
                    assert_eq!(*l, limit as u64);
                }
                other => panic!("unexpected error {other:?}"),
            }
        }
    }

    #[test]
    fn unsort_accepts_the_largest_block_cap_without_overflow() {
        let state = super::UnsortKindState::new(super::Unsort::CrossBlob, usize::MAX);
        assert_eq!(state.hold_at(), u64::MAX);
        assert_ne!(state.seen + 1, state.hold_at());
    }

    fn select(keys: impl IntoIterator<Item = DropKey>, n: u64) -> Vec<DropKey> {
        let mut set = BTreeSet::new();
        for key in keys {
            keep_smallest(&mut set, n, key);
        }
        set.into_iter().collect()
    }

    /// The oracle: sort, drop repeats, keep the first `n`.
    fn oracle(keys: &[DropKey], n: usize) -> Vec<DropKey> {
        let mut all = keys.to_vec();
        all.sort();
        all.dedup();
        all.truncate(n);
        all
    }

    /// Repeated keys (one `(kind, id)` per version in a history file) take
    /// one slot at block and global level, in any partition and order.
    #[test]
    fn drop_selection_counts_repeated_ids_once() {
        let base = keys();
        let mut all = Vec::new();
        for (i, key) in base.iter().enumerate() {
            for _ in 0..=(i % 3) {
                all.push(*key);
            }
        }
        all.rotate_left(5);
        for n in 1..=base.len() + 1 {
            let expected = oracle(&all, n);
            assert_eq!(select(all.clone(), n as u64), expected);
            for chunk_len in [1, 2, 3, 5] {
                let mut global = BTreeSet::new();
                for chunk in all.chunks(chunk_len) {
                    let mut local = BTreeSet::new();
                    for &key in chunk {
                        keep_smallest(&mut local, n as u64, key);
                    }
                    for key in local {
                        keep_smallest(&mut global, n as u64, key);
                    }
                }
                assert_eq!(global.into_iter().collect::<Vec<_>>(), expected);
            }
        }
    }

    fn keys() -> Vec<DropKey> {
        vec![
            DropKey {
                hash: 9,
                kind: 2,
                id: 1,
            },
            DropKey {
                hash: 2,
                kind: 1,
                id: 4,
            },
            DropKey {
                hash: 2,
                kind: 0,
                id: 9,
            },
            DropKey {
                hash: 7,
                kind: 0,
                id: 2,
            },
            DropKey {
                hash: 1,
                kind: 2,
                id: 8,
            },
            DropKey {
                hash: 5,
                kind: 1,
                id: 3,
            },
        ]
    }

    /// Pins the `ElementKind` -> byte bridge itself. The golden vectors below
    /// are expressed as bare literals (0/1/2) for historical/readability
    /// reasons, but this assertion is what actually guarantees those
    /// literals still match what `hash_kind` produces - an accidental
    /// reordering of the `hash_kind` match arms would fail here even
    /// though the bare-literal vectors alone could not detect it.
    #[test]
    fn hash_kind_matches_pinned_bytes() {
        assert_eq!(hash_kind(ElementKind::Node), 0);
        assert_eq!(hash_kind(ElementKind::Way), 1);
        assert_eq!(hash_kind(ElementKind::Relation), 2);
    }

    #[test]
    fn drop_hash_golden_vectors() {
        assert_eq!(mix64(0), 0);
        assert_eq!(mix64(1), 0x5692_161d_100b_05e5);
        assert_eq!(mix64(u64::MAX), 0xb4d0_55fc_f2cb_bd7b);
        assert_eq!(drop_hash(0, 1, 0), 0xe220_a839_7b1d_cdaf);
        assert_eq!(drop_hash(1, 1, 0), 0xd28f_0491_68bd_d34c);
        assert_eq!(drop_hash(2, 42, 0), 0x454c_0046_9e53_63e2);
        assert_eq!(drop_hash(0, 1, 1), 0xe4d9_7177_1b65_2c20);
        assert_eq!(drop_hash(0, 1, 0x1_0000_0000), 0x219f_c13d_6bc5_b015);
        assert_eq!(
            drop_hash(2, 42, 0xdead_beef_cafe_babe),
            0xdd1c_b91c_cef4_8036
        );

        // Same golden vectors, but routed through `hash_kind` so this test
        // fails if the ElementKind-to-byte bridge ever drifts from the
        // reproducibility contract, not just if `drop_hash` itself changes.
        assert_eq!(
            drop_hash(hash_kind(ElementKind::Node), 1, 0),
            0xe220_a839_7b1d_cdaf
        );
        assert_eq!(
            drop_hash(hash_kind(ElementKind::Way), 1, 0),
            0xd28f_0491_68bd_d34c
        );
        assert_eq!(
            drop_hash(hash_kind(ElementKind::Relation), 42, 0),
            0x454c_0046_9e53_63e2
        );
    }

    #[test]
    fn drop_selection_matches_full_sort() {
        let all = keys();
        for n in [3, all.len() as u64, all.len() as u64 + 2] {
            let mut expected = all.clone();
            expected.sort();
            expected.truncate(usize::try_from(n).unwrap_or(usize::MAX));
            assert_eq!(select(all.clone(), n), expected);
        }
    }

    #[test]
    fn projected_drop_candidates_match_full_element_walk() {
        use crate::read::block::BlockBuffer;
        use crate::{Element, PrimitiveBlock};

        let (mut strings, mut groups) = (Vec::new(), Vec::new());
        for (name, bytes) in crate::read::wire_fixtures::projection_fixtures() {
            let block = PrimitiveBlock::from_vec(bytes.clone()).expect("fixture");
            let spec = super::DropSpec {
                n: std::num::NonZeroU64::new(3).expect("not zero"),
                seed: 42,
            };
            let mut expected = Vec::new();
            for element in block.elements() {
                let (kind, id) = match element {
                    Element::DenseNode(node) => (ElementKind::Node, node.id()),
                    Element::Node(node) => (ElementKind::Node, node.id()),
                    Element::Way(way) => (ElementKind::Way, way.id()),
                    Element::Relation(relation) => (ElementKind::Relation, relation.id()),
                };
                let kind = hash_kind(kind);
                expected.push(DropKey {
                    hash: drop_hash(kind, id, spec.seed),
                    kind,
                    id,
                });
            }
            let buffer = BlockBuffer::new(bytes, None, &mut strings, &mut groups, None);
            let result = super::select_block_keys(buffer, spec).expect("fixture");
            assert_eq!(result.matched, expected.len() as u64, "{name}");
            assert_eq!(result.smallest, oracle(&expected, 3), "{name}");
        }
    }

    #[test]
    fn drop_selection_permutation_invariant() {
        let all = keys();
        let expected = select(all.clone(), 4);
        let mut reversed = all;
        reversed.reverse();
        assert_eq!(select(reversed, 4), expected);
    }

    #[test]
    fn drop_selection_partition_invariant() {
        let all = keys();
        let expected = select(all.clone(), 4);
        let mut global = BTreeSet::new();
        for chunk in all.chunks(2) {
            let mut local = BTreeSet::new();
            for &key in chunk {
                keep_smallest(&mut local, 4, key);
            }
            for key in local {
                keep_smallest(&mut global, 4, key);
            }
        }
        assert_eq!(global.into_iter().collect::<Vec<_>>(), expected);
    }

    #[test]
    fn drop_key_orders_by_hash_then_kind_then_id() {
        let keys = vec![
            DropKey {
                hash: 1,
                kind: 1,
                id: 1,
            },
            DropKey {
                hash: 1,
                kind: 0,
                id: 9,
            },
            DropKey {
                hash: 1,
                kind: 0,
                id: 2,
            },
        ];
        assert_eq!(
            select(keys, 3),
            vec![
                DropKey {
                    hash: 1,
                    kind: 0,
                    id: 2
                },
                DropKey {
                    hash: 1,
                    kind: 0,
                    id: 9
                },
                DropKey {
                    hash: 1,
                    kind: 1,
                    id: 1
                },
            ]
        );
    }
}
