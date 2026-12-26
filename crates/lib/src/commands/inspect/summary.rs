//! Summarize a PBF by decoding it: [`summarize`] and the types of its answer.

use std::collections::BTreeMap;

use super::scan::{Scan, decode_scan};
use super::types::Collect;
use crate::error::Result;
use crate::read::input::InputSource;
use crate::tunables::INSPECT_ORDERING_HEAD_SEGMENTS;
use crate::{ElementKind, ElementKindSet, HeaderBlock};

/// Options of [`summarize`].
///
/// By default the elements are counted, and nothing more is collected than the
/// fields of [`FileSummary`] that are always there.
#[derive(Clone, Copy, Debug, Default)]
pub struct SummarizeOptions {
    /// Describe each blob, in [`FileSummary::blob_list`]. The list takes memory
    /// for every blob with data.
    pub list_blobs: bool,
    /// Find the range of the IDs, and whether the elements are in order. Fills
    /// [`FileSummary::ids`].
    pub ids: bool,
    /// Find the range of the timestamps, and count the elements that have a
    /// version, a timestamp, a changeset, a user ID and a user name. Fills
    /// [`FileSummary::metadata`].
    pub metadata: bool,
    /// Find the smallest box around the nodes. Fills
    /// [`FileSummary::node_bounds`].
    pub node_bounds: bool,
    /// Count the locations that ways carry. Fills
    /// [`FileSummary::locations_per_way`].
    pub way_locations: bool,
    /// Read the input with `O_DIRECT`, past the page cache. All of its element
    /// data is read that way.
    pub direct_reads: bool,
}

/// The sort of blob that a [`BlobRun`] is made of.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum BlobRunKind {
    /// Blobs with nodes only.
    Nodes,
    /// Blobs with ways only.
    Ways,
    /// Blobs with relations only.
    Relations,
    /// Blobs with elements of more than one kind, whichever these are.
    Mixed,
}

impl From<ElementKind> for BlobRunKind {
    fn from(kind: ElementKind) -> Self {
        match kind {
            ElementKind::Node => Self::Nodes,
            ElementKind::Way => Self::Ways,
            ElementKind::Relation => Self::Relations,
        }
    }
}

impl BlobRunKind {
    /// What a blob with elements of these kinds is. `None` for one without
    /// elements.
    pub(super) fn of(kinds: ElementKindSet) -> Option<Self> {
        match kinds.single() {
            Some(kind) => Some(kind.into()),
            None if kinds.is_empty() => None,
            None => Some(Self::Mixed),
        }
    }
}

/// Blobs of one sort that follow each other, with no blob of another sort
/// between them.
#[non_exhaustive]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct BlobRun {
    /// The sort of the blobs.
    pub kind: BlobRunKind,
    /// The number of the first blob, by its place in the file. The header is
    /// number 0.
    pub first_blob: u64,
    /// The number of the last one, which can be the same. Blobs that do not count
    /// for the order can lie between the two.
    pub last_blob: u64,
}

const _: () = assert!(
    INSPECT_ORDERING_HEAD_SEGMENTS >= 4,
    "the list must reach the fourth run, where a standard order can first break"
);

/// In which order the blobs of nodes, ways and relations come, as runs of
/// blobs of one sort. A [`FileSummary`] leaves out the blobs without elements. A
/// [`BlobIndexSummary`](crate::inspect::BlobIndexSummary) takes each blob as the
/// kind it claims, even if it claims no elements.
#[non_exhaustive]
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct BlobOrder {
    /// How many runs there are.
    pub run_count: u64,
    /// The first of them, at most [`MAX_RUNS_LISTED`](Self::MAX_RUNS_LISTED).
    pub first_runs: Vec<BlobRun>,
}

impl BlobOrder {
    /// How many runs are described. The others are only counted.
    pub const MAX_RUNS_LISTED: usize = INSPECT_ORDERING_HEAD_SEGMENTS;

    /// Whether the blobs are in the usual order: those with nodes, then those
    /// with ways, then those with relations, and none that mixes them. It says
    /// nothing about the order inside a blob, or about IDs.
    #[must_use]
    pub fn is_standard(&self) -> bool {
        let rank = |kind| match kind {
            BlobRunKind::Nodes => Some(1),
            BlobRunKind::Ways => Some(2),
            BlobRunKind::Relations => Some(3),
            BlobRunKind::Mixed => None,
        };
        // More than three runs cannot be standard, and up to three are listed.
        self.run_count <= 3
            && self.first_runs.iter().all(|run| rank(run.kind).is_some())
            && self
                .first_runs
                .is_sorted_by(|a, b| rank(a.kind) < rank(b.kind))
    }
}

/// The blobs of one sort in a [`FileSummary`], added up.
#[non_exhaustive]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct BlobTotals {
    /// How many there are.
    pub blobs: u64,
    /// How many bytes of the file they take, each with its header and the length
    /// before it.
    pub frame_bytes: u64,
    /// How many elements they hold.
    pub elements: u64,
}

/// One blob in a [`FileSummary`].
#[non_exhaustive]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct BlobSummary {
    /// Its place in the file. The header is number 0.
    pub number: u64,
    /// The kinds of the elements it holds. Empty if it holds none.
    pub kinds: ElementKindSet,
    /// How many elements it holds.
    pub elements: u64,
    /// How many bytes of the file it takes, with its header and the length
    /// before it.
    pub frame_bytes: u64,
    /// How many of these are the body: the data, usually compressed, and a few
    /// bytes that say how.
    pub body_bytes: u64,
    /// How many bytes the data takes when decompressed: the elements, and the
    /// texts they refer to.
    pub raw_bytes: u64,
    /// Whether it has indexdata that pbfhogg can read. That does not mean that
    /// the indexdata is right.
    pub indexed: bool,
}

/// The IDs of one kind of element.
#[non_exhaustive]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct IdRange {
    /// The lowest ID, as a number.
    pub min: i64,
    /// The highest ID, as a number.
    pub max: i64,
    /// Whether each ID is a higher number than the one before it, so that none
    /// occurs twice. This is not the order in which `pbfhogg` sorts negative
    /// IDs: see [`IdSummary::in_canonical_order`].
    pub strictly_ascending: bool,
}

/// What [`summarize`] found about IDs.
#[non_exhaustive]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct IdSummary {
    /// The IDs of the nodes. `None` if there are no nodes.
    pub nodes: Option<IdRange>,
    /// The IDs of the ways. `None` if there are no ways.
    pub ways: Option<IdRange>,
    /// The IDs of the relations. `None` if there are no relations.
    pub relations: Option<IdRange>,
    /// Whether the elements come in the usual order for OpenStreetMap files, and
    /// no ID occurs twice within a kind: nodes, then ways, then relations, and
    /// within each kind the ID 0, then the negative IDs from -1 downwards, then
    /// the positive ones upwards.
    ///
    /// It goes by the elements, one after another. So it can be true where
    /// [`BlobOrder::is_standard`] is false, because a blob holds the last nodes
    /// and the first ways. A file that has several versions of an element is not in
    /// order by this, since it repeats the ID.
    pub in_canonical_order: bool,
}

impl IdSummary {
    /// Whether an element has a negative ID, which some programs give to elements
    /// that are not in OpenStreetMap yet.
    #[must_use]
    pub fn has_negative(&self) -> bool {
        [self.nodes, self.ways, self.relations]
            .into_iter()
            .flatten()
            .map(|ids| ids.min)
            .any(|min_id| min_id < 0)
    }
}

/// The earliest and the latest of some timestamps, in milliseconds since the
/// start of 1970, UTC.
#[non_exhaustive]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct TimestampRange {
    /// The earliest.
    pub min: i64,
    /// The latest.
    pub max: i64,
}

/// What [`summarize`] found about the metadata of the elements.
///
/// An element counts for a field if the field has a value that says something.
/// That a field is there is not enough: many programs
/// write a 0 for what they do not know. Each field counts for itself.
#[non_exhaustive]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct MetadataSummary {
    /// The range of the timestamps that are not 0. `None` if there are none.
    pub timestamps: Option<TimestampRange>,
    /// How many elements have a version of 1 or more.
    pub with_version: u64,
    /// How many have a timestamp that is not 0.
    pub with_timestamp: u64,
    /// How many have a changeset above 0.
    pub with_changeset: u64,
    /// How many have a user ID above 0.
    pub with_uid: u64,
    /// How many have a user name that is not empty. A reference to a name that is
    /// not in the file does not count.
    pub with_user: u64,
}

/// The lowest and highest coordinates of some nodes, in units of 10^-9 degrees. For
/// nodes on both sides of the 180th meridian that is a box around most of the world,
/// not the small one across the meridian. The values are as stored, and need not be a
/// place in the world.
#[non_exhaustive]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct NodeBounds {
    /// The lowest latitude.
    pub min_lat_nano: i64,
    /// The highest latitude.
    pub max_lat_nano: i64,
    /// The lowest longitude.
    pub min_lon_nano: i64,
    /// The highest longitude.
    pub max_lon_nano: i64,
}

impl NodeBounds {
    /// The box around both.
    pub(super) fn union(self, other: Self) -> Self {
        Self {
            min_lat_nano: self.min_lat_nano.min(other.min_lat_nano),
            max_lat_nano: self.max_lat_nano.max(other.max_lat_nano),
            min_lon_nano: self.min_lon_nano.min(other.min_lon_nano),
            max_lon_nano: self.max_lon_nano.max(other.max_lon_nano),
        }
    }
}

/// What [`summarize`] found in a file.
///
/// The numbers of elements are given twice, by the kind of the elements and by
/// the sort of blob they are in. Both add up to [`elements`](Self::elements).
#[non_exhaustive]
#[derive(Clone, Debug)]
pub struct FileSummary {
    /// The size of the file in bytes, as the system gives it. That is 0 for a
    /// pipe.
    pub file_size: u64,
    /// The header of the file. What it says is not checked against the elements.
    pub header: HeaderBlock,
    /// How many of the [`blobs`](Self::blobs) have indexdata that pbfhogg can read. If it is some but
    /// not all, the file is partially indexed, which most operations refuse.
    pub indexed_blobs: u64,
    /// The blobs that hold nodes only.
    pub node_blobs: BlobTotals,
    /// The blobs that hold ways only.
    pub way_blobs: BlobTotals,
    /// The blobs that hold relations only.
    pub relation_blobs: BlobTotals,
    /// The blobs that hold elements of more than one kind.
    pub mixed_blobs: BlobTotals,
    /// The blobs that hold no elements.
    pub empty_blobs: BlobTotals,
    /// How the blobs with elements follow each other.
    pub blob_order: BlobOrder,
    /// How many nodes there are.
    pub nodes: u64,
    /// How many of them have a tag.
    pub tagged_nodes: u64,
    /// How many ways there are.
    pub ways: u64,
    /// How many relations there are.
    pub relations: u64,
    /// Every blob with data, in the order of the file. `None` unless
    /// [`list_blobs`](SummarizeOptions::list_blobs) is on.
    pub blob_list: Option<Vec<BlobSummary>>,
    /// The IDs. `None` unless [`ids`](SummarizeOptions::ids) is on.
    pub ids: Option<IdSummary>,
    /// The metadata. `None` unless [`metadata`](SummarizeOptions::metadata) is on.
    pub metadata: Option<MetadataSummary>,
    /// The box around the nodes. `None` unless
    /// [`node_bounds`](SummarizeOptions::node_bounds) is on, or if there are no
    /// nodes. Locations that ways carry do not count.
    pub node_bounds: Option<NodeBounds>,
    /// How many ways carry how many locations: the entry for 5 is the number of
    /// ways with 5 of them, and the entry for 0 the number of ways without. There
    /// is no entry for a number that does not occur. `None` unless
    /// [`way_locations`](SummarizeOptions::way_locations) is on.
    ///
    /// A way has a location for each of its nodes or none at all: anything else is an
    /// error. Whether the locations are right is not looked at.
    /// [`check_way_locations`](crate::inspect::check_way_locations) does that.
    pub locations_per_way: Option<BTreeMap<u32, u64>>,
}

impl FileSummary {
    /// How many blobs with data there are, whether or not they hold elements. The
    /// header does not count, nor do blobs of a type that pbfhogg does not know.
    #[must_use]
    pub fn blobs(&self) -> u64 {
        [
            self.node_blobs,
            self.way_blobs,
            self.relation_blobs,
            self.mixed_blobs,
            self.empty_blobs,
        ]
        .iter()
        .map(|totals| totals.blobs)
        .sum()
    }

    /// How many elements there are.
    #[must_use]
    pub fn elements(&self) -> u64 {
        self.nodes + self.ways + self.relations
    }
}

impl SummarizeOptions {
    /// What the decode collects for these options.
    pub(super) fn collect(&self) -> Collect {
        Collect {
            tagged: true,
            ids: self.ids,
            way_locations: self.way_locations,
            bounds: self.node_bounds,
            ..Collect::default()
        }
        .with_all_metadata(self.metadata)
    }

    /// The answer to these options from the scan that [`collect`](Self::collect)
    /// planned.
    pub(super) fn finish(&self, scan: Scan) -> FileSummary {
        let mut state = scan.state;
        FileSummary {
            file_size: scan.file_size,
            header: scan.header,
            indexed_blobs: scan.indexed_blobs,
            node_blobs: scan.totals.nodes,
            way_blobs: scan.totals.ways,
            relation_blobs: scan.totals.relations,
            mixed_blobs: scan.totals.mixed,
            empty_blobs: scan.totals.empty,
            blob_order: scan.order,
            nodes: state.nodes,
            tagged_nodes: state.tagged_nodes,
            ways: state.ways,
            relations: state.relations,
            blob_list: scan.blob_list,
            ids: self.ids.then(|| state.id_summary()),
            metadata: self.metadata.then(|| state.census.summary()),
            node_bounds: state.bounds,
            locations_per_way: self.way_locations.then(|| state.take_locations_per_way()),
        }
    }
}

/// Decode a PBF and say what is in it: how many elements of each kind, in what
/// sort of blobs, and on request the range of the IDs and of the timestamps, how
/// much metadata there is, the box around the nodes, and more.
///
/// Everything is counted. The indexdata of a blob is looked at only to say whether it
/// is there, so indexdata that is wrong cannot change what this says about the
/// elements. [`summarize_blob_indexes`](crate::inspect::summarize_blob_indexes) is
/// the opposite: it adds up what the indexdata says and decodes no elements, which
/// is much faster and only as good as the file.
///
/// # Input
///
/// The input can be in any order, with or without indexdata, or with indexdata on
/// only some of its blobs. It is read once from start to end, so it can be a pipe,
/// unless [`direct_reads`](SummarizeOptions::direct_reads) is on. The header must
/// come first. After it, blobs of a type that pbfhogg does not know are passed over.
///
/// In a file with history every version of an element counts, and deleted ones do
/// too.
///
/// # Errors
///
/// Besides the [errors every operation shares](crate::inspect#errors), by
/// [`ErrorKind`](crate::ErrorKind):
///
/// - [`WireFormat`](crate::ErrorKind::WireFormat), besides malformed input:
///   [`node_bounds`](SummarizeOptions::node_bounds) is on, and a coordinate of a
///   node, cut to units of 10^-7 degrees, does not fit into an `i32`. Or
///   [`metadata`](SummarizeOptions::metadata) is on, and a timestamp does not fit
///   into an `i64` in milliseconds.
///
/// A blob that cannot be decoded fails the whole call. There is no summary of the
/// rest.
///
/// # Example
///
/// Print how many elements a file has, and when the newest one was made.
/// [`Host`](crate::host::Host#example) shows how to build `host`.
///
/// ```rust,no_run
/// use std::path::Path;
///
/// use pbfhogg::inspect::{SummarizeOptions, summarize};
///
/// # fn example(host: &pbfhogg::host::Host) -> pbfhogg::Result<()> {
/// let options = SummarizeOptions {
///     metadata: true,
///     ..Default::default()
/// };
/// let summary = summarize(Path::new("denmark.osm.pbf"), &options, host)?;
/// println!("{} nodes, {} of them with tags", summary.nodes, summary.tagged_nodes);
/// println!("{} ways, {} relations", summary.ways, summary.relations);
/// if let Some(timestamps) = summary.metadata.and_then(|metadata| metadata.timestamps) {
///     println!("newest: {} milliseconds after the start of 1970", timestamps.max);
/// }
/// # Ok(())
/// # }
/// ```
#[cfg_attr(feature = "hotpath", hotpath::measure)]
pub fn summarize<'a>(
    input: impl Into<InputSource<'a>>,
    options: &SummarizeOptions,
    host: &crate::host::Host,
) -> Result<FileSummary> {
    let host = &host.enter()?;
    let input = input.into();
    host.invocation.decided(|| {
        let scan = decode_scan(
            input,
            options.collect(),
            options.list_blobs,
            options.direct_reads,
            host,
        )?;
        Ok(options.finish(scan))
    })
}
