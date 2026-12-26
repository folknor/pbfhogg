//! The paths of `inspect --get`: what each one needs, and its value.

use super::blob_indexes::BlobIndexSummary;
use super::format::{format_bounds, format_replication_timestamp, format_timestamp, yes_no};
use super::scan::Scan;
use super::types::Collect;
use crate::HeaderBlock;

/// A path that `inspect --get` knows.
#[doc(hidden)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum InspectGetKey {
    /// The input file name.
    FileName,
    /// The input file size.
    FileSize,
    /// The input file format.
    FileFormat,
    /// The PBF header bounding box.
    HeaderBbox,
    /// The PBF writing program.
    HeaderWritingProgram,
    /// The PBF replication URL.
    HeaderReplicationUrl,
    /// The PBF replication sequence number.
    HeaderReplicationSequence,
    /// The PBF replication timestamp.
    HeaderReplicationTimestamp,
    /// Whether the input has blob-level indexdata.
    Indexed,
    /// The number of input blocks.
    BlocksTotal,
    /// The number of nodes.
    ElementsNodes,
    /// The number of ways.
    ElementsWays,
    /// The number of relations.
    ElementsRelations,
    /// The total number of elements.
    ElementsTotal,
    /// Whether the decoded elements strictly ascend by kind, then canonical
    /// OSM ID.
    DataObjectsOrdered,
    /// Whether some decoded element ID is negative.
    DataHasNegativeIds,
    /// The first element timestamp.
    DataTimestampFirst,
    /// The last element timestamp.
    DataTimestampLast,
    /// The data bounding box.
    DataBbox,
    /// The number of nodes from the extended scan.
    DataCountNodes,
    /// The number of ways from the extended scan.
    DataCountWays,
    /// The number of relations from the extended scan.
    DataCountRelations,
    /// Whether every object has a version.
    MetadataAllObjectsVersion,
    /// Whether every object has a timestamp.
    MetadataAllObjectsTimestamp,
    /// Whether every object has a changeset.
    MetadataAllObjectsChangeset,
    /// Whether every object has a user ID.
    MetadataAllObjectsUid,
    /// Whether every object has a user name.
    MetadataAllObjectsUser,
    /// Whether any object has a version.
    MetadataSomeObjectsVersion,
    /// Whether any object has a timestamp.
    MetadataSomeObjectsTimestamp,
    /// Whether any object has a changeset.
    MetadataSomeObjectsChangeset,
    /// Whether any object has a user ID.
    MetadataSomeObjectsUid,
    /// Whether any object has a user name.
    MetadataSomeObjectsUser,
}

const INSPECT_GET_KEYS: &[(&str, InspectGetKey)] = &[
    ("file.name", InspectGetKey::FileName),
    ("file.size", InspectGetKey::FileSize),
    ("file.format", InspectGetKey::FileFormat),
    ("header.bbox", InspectGetKey::HeaderBbox),
    (
        "header.writing_program",
        InspectGetKey::HeaderWritingProgram,
    ),
    (
        "header.replication.url",
        InspectGetKey::HeaderReplicationUrl,
    ),
    (
        "header.replication.sequence",
        InspectGetKey::HeaderReplicationSequence,
    ),
    (
        "header.replication.timestamp",
        InspectGetKey::HeaderReplicationTimestamp,
    ),
    ("indexed", InspectGetKey::Indexed),
    ("blocks.total", InspectGetKey::BlocksTotal),
    ("elements.nodes", InspectGetKey::ElementsNodes),
    ("elements.ways", InspectGetKey::ElementsWays),
    ("elements.relations", InspectGetKey::ElementsRelations),
    ("elements.total", InspectGetKey::ElementsTotal),
    ("data.objects_ordered", InspectGetKey::DataObjectsOrdered),
    ("data.has_negative_ids", InspectGetKey::DataHasNegativeIds),
    ("data.timestamp.first", InspectGetKey::DataTimestampFirst),
    ("data.timestamp.last", InspectGetKey::DataTimestampLast),
    ("data.bbox", InspectGetKey::DataBbox),
    ("data.count.nodes", InspectGetKey::DataCountNodes),
    ("data.count.ways", InspectGetKey::DataCountWays),
    ("data.count.relations", InspectGetKey::DataCountRelations),
    (
        "metadata.all_objects.version",
        InspectGetKey::MetadataAllObjectsVersion,
    ),
    (
        "metadata.all_objects.timestamp",
        InspectGetKey::MetadataAllObjectsTimestamp,
    ),
    (
        "metadata.all_objects.changeset",
        InspectGetKey::MetadataAllObjectsChangeset,
    ),
    (
        "metadata.all_objects.uid",
        InspectGetKey::MetadataAllObjectsUid,
    ),
    (
        "metadata.all_objects.user",
        InspectGetKey::MetadataAllObjectsUser,
    ),
    (
        "metadata.some_objects.version",
        InspectGetKey::MetadataSomeObjectsVersion,
    ),
    (
        "metadata.some_objects.timestamp",
        InspectGetKey::MetadataSomeObjectsTimestamp,
    ),
    (
        "metadata.some_objects.changeset",
        InspectGetKey::MetadataSomeObjectsChangeset,
    ),
    (
        "metadata.some_objects.uid",
        InspectGetKey::MetadataSomeObjectsUid,
    ),
    (
        "metadata.some_objects.user",
        InspectGetKey::MetadataSomeObjectsUser,
    ),
];

impl InspectGetKey {
    /// The key at `path`, or `None` if there is none.
    #[must_use]
    pub fn parse(path: &str) -> Option<Self> {
        INSPECT_GET_KEYS
            .iter()
            .find(|(name, _)| *name == path)
            .map(|(_, key)| *key)
    }

    /// Whether the header of the file, its name and its size answer this, so that
    /// no blob need be looked at.
    #[must_use]
    pub const fn needs_only_the_header(self) -> bool {
        matches!(
            self,
            Self::FileName
                | Self::FileSize
                | Self::FileFormat
                | Self::HeaderBbox
                | Self::HeaderWritingProgram
                | Self::HeaderReplicationUrl
                | Self::HeaderReplicationSequence
                | Self::HeaderReplicationTimestamp
        )
    }

    /// Whether the claims of the blobs cannot answer this. An early answer from a
    /// prefix of the file is given by none: it could miss a later malformed
    /// frame.
    pub(super) const fn needs_decode(self) -> bool {
        !self.needs_only_the_header()
            && !matches!(
                self,
                Self::Indexed
                    | Self::BlocksTotal
                    | Self::ElementsNodes
                    | Self::ElementsWays
                    | Self::ElementsRelations
                    | Self::ElementsTotal
            )
    }

    /// What a decode collects for this key alone. Every key that needs a decode
    /// also has the timestamps checked, even if its value uses none: these keys
    /// all came with the extended scan once, and refuse the same files still.
    pub(super) fn collect(self) -> Collect {
        let plan = Collect {
            check_timestamps: self.needs_decode(),
            ..Collect::default()
        };
        match self {
            Self::DataObjectsOrdered | Self::DataHasNegativeIds => Collect { ids: true, ..plan },
            Self::DataBbox => Collect {
                bounds: true,
                ..plan
            },
            Self::DataTimestampFirst
            | Self::DataTimestampLast
            | Self::MetadataAllObjectsTimestamp
            | Self::MetadataSomeObjectsTimestamp => Collect {
                timestamps: true,
                ..plan
            },
            Self::MetadataAllObjectsVersion | Self::MetadataSomeObjectsVersion => Collect {
                versions: true,
                ..plan
            },
            Self::MetadataAllObjectsChangeset | Self::MetadataSomeObjectsChangeset => Collect {
                changesets: true,
                ..plan
            },
            Self::MetadataAllObjectsUid | Self::MetadataSomeObjectsUid => {
                Collect { uids: true, ..plan }
            }
            Self::MetadataAllObjectsUser | Self::MetadataSomeObjectsUser => Collect {
                users: true,
                ..plan
            },
            // The header, or the counts that every scan has.
            Self::FileName
            | Self::FileSize
            | Self::FileFormat
            | Self::HeaderBbox
            | Self::HeaderWritingProgram
            | Self::HeaderReplicationUrl
            | Self::HeaderReplicationSequence
            | Self::HeaderReplicationTimestamp
            | Self::Indexed
            | Self::BlocksTotal
            | Self::ElementsNodes
            | Self::ElementsWays
            | Self::ElementsRelations
            | Self::ElementsTotal
            | Self::DataCountNodes
            | Self::DataCountWays
            | Self::DataCountRelations => plan,
        }
    }

    /// The value by the claims of the blobs. `None` for a header field that the
    /// file does not have, and for a key that [needs a
    /// decode](Self::needs_decode).
    pub(super) fn of_claims(self, file_name: &str, claims: &BlobIndexSummary) -> Option<String> {
        let value = match self {
            Self::Indexed => return Some(true.to_string()),
            Self::BlocksTotal => claims.blobs(),
            Self::ElementsNodes => claims.nodes.elements_claimed,
            Self::ElementsWays => claims.ways.elements_claimed,
            Self::ElementsRelations => claims.relations.elements_claimed,
            Self::ElementsTotal => claims.elements_claimed(),
            _ => return self.of_header(file_name, claims.file_size, &claims.header),
        };
        Some(value.to_string())
    }

    /// The value by a decode under the plan of [`Self::collect`] or a fuller one.
    /// `None` for a header field that the file does not have. An empty text where
    /// there is no timestamp or node to take the value from.
    pub(super) fn of_scan(self, file_name: &str, scan: &Scan) -> Option<String> {
        let state = &scan.state;
        let census = &state.census;
        let elements = state.nodes + state.ways + state.relations;
        let all = |count: u64| Some(yes_no(elements > 0 && count == elements));
        let some = |count: u64| Some(yes_no(count > 0));
        match self {
            Self::Indexed => Some((scan.indexed_blobs == scan.blobs).to_string()),
            Self::BlocksTotal => Some(scan.blobs.to_string()),
            Self::ElementsNodes | Self::DataCountNodes => Some(state.nodes.to_string()),
            Self::ElementsWays | Self::DataCountWays => Some(state.ways.to_string()),
            Self::ElementsRelations | Self::DataCountRelations => Some(state.relations.to_string()),
            Self::ElementsTotal => Some(elements.to_string()),
            Self::DataObjectsOrdered => Some(yes_no(state.id_summary().in_canonical_order)),
            Self::DataHasNegativeIds => Some(yes_no(state.id_summary().has_negative())),
            Self::DataTimestampFirst => Some(
                census
                    .timestamps()
                    .map_or_else(String::new, |range| format_timestamp(range.min)),
            ),
            Self::DataTimestampLast => Some(
                census
                    .timestamps()
                    .map_or_else(String::new, |range| format_timestamp(range.max)),
            ),
            Self::DataBbox => Some(
                state
                    .bounds
                    .map_or_else(String::new, |bounds| format_bounds(&bounds, " ")),
            ),
            Self::MetadataAllObjectsVersion => all(census.with_version),
            Self::MetadataAllObjectsTimestamp => all(census.with_timestamp),
            Self::MetadataAllObjectsChangeset => all(census.with_changeset),
            Self::MetadataAllObjectsUid => all(census.with_uid),
            Self::MetadataAllObjectsUser => all(census.with_user),
            Self::MetadataSomeObjectsVersion => some(census.with_version),
            Self::MetadataSomeObjectsTimestamp => some(census.with_timestamp),
            Self::MetadataSomeObjectsChangeset => some(census.with_changeset),
            Self::MetadataSomeObjectsUid => some(census.with_uid),
            Self::MetadataSomeObjectsUser => some(census.with_user),
            _ => self.of_header(file_name, scan.file_size, &scan.header),
        }
    }

    /// The value by the file itself and its header. `None` for a field that the
    /// file does not have, and for a key that needs more.
    #[must_use]
    pub fn of_header(
        self,
        file_name: &str,
        file_size: u64,
        header: &HeaderBlock,
    ) -> Option<String> {
        match self {
            Self::FileName => Some(file_name.to_string()),
            Self::FileSize => Some(file_size.to_string()),
            Self::FileFormat => Some("PBF".to_string()),
            Self::HeaderBbox => header
                .bbox()
                .map(|bb| format!("{} {} {} {}", bb.left, bb.bottom, bb.right, bb.top)),
            Self::HeaderWritingProgram => header.writing_program().map(String::from),
            Self::HeaderReplicationUrl => header.osmosis_replication_base_url().map(String::from),
            Self::HeaderReplicationSequence => header
                .osmosis_replication_sequence_number()
                .map(|s| s.to_string()),
            Self::HeaderReplicationTimestamp => header
                .osmosis_replication_timestamp()
                .map(format_replication_timestamp),
            _ => None,
        }
    }
}
