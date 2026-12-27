//! Look at an OpenStreetMap PBF, or check it. Needs the `inspect` feature.
//!
//! | To | Call | Command |
//! |---|---|---|
//! | count what is in a file, and learn how it is laid out | [`summarize`] | `inspect` |
//! | add up what the blobs claim, without decoding them | [`summarize_blob_indexes`] | `inspect` |
//! | look at one element | [`find_element`] | `inspect --show` |
//! | count the tags | [`count_tags`] | `inspect tags` |
//! | measure the coordinates of the nodes | [`measure_node_coordinates`] | `inspect --nodes` |
//! | compute a digest, to compare what files hold | [`digest`] | `digest` |
//! | check that the elements are in order and no ID occurs twice | [`check_ids`] | `check --ids` |
//! | check way references and, with `relations: true`, relation members | [`check_references`] | `check --refs` |
//! | make both of these checks at once | [`check_ids_and_references`] | `check` |
//! | check what the blobs claim about themselves | [`check_blob_indexes`] | `check --index` |
//! | check the locations that ways carry | [`check_way_locations`] | `check --locations` |
//!
//! The command `inspect` answers from [`summarize_blob_indexes`] where it can, and
//! else from [`summarize`]. For the header alone no operation is needed:
//! [`ElementReader::header`](crate::ElementReader::header) has it.
//!
//! # Calling an operation
//!
//! Pass the input, options and a [`Host`](crate::host::Host). [`find_element`]
//! also takes an `ElementId`. [`check_ids_and_references`] takes both
//! `CheckIdsOptions` and `CheckReferencesOptions`.
//! Everything with a sensible default is in the
//! options, so a struct literal names what it changes and ends in
//! `..Default::default()`. The result is what was found. No operation
//! here writes a file.
//!
//! That an operation succeeds does not mean that the input is sound. Each says
//! what it checks, and what it does with a file without the indexdata that
//! pbfhogg puts in the PBFs it writes.
//!
//! # Checking a file
//!
//! A check can end in three ways:
//!
//! - It is made to its end. The report says what was found, and `passed` tells
//!   whether that is nothing. A file that does not pass is no error: the
//!   operation returns `Ok`.
//! - It stops, because the indexdata of a blob is wrong or missing in a way that
//!   could make the rest of its findings false. That is `Ok` as well, with
//!   [`CheckOutcome::Stopped`]. The file did not pass. [`check_blob_indexes`]
//!   never stops: finding this is its job.
//! - It cannot be made, for example because a blob cannot be decoded. That is an
//!   error, and says nothing about what was to be checked.
//!
//! A file that passes one check can fail another, and none of them looks at
//! everything. That a file passes all of them does not mean that every field of
//! every element can be decoded, or makes sense.
//!
//! To call several operations on one file, pin it once with
//! [`PinnedInput::pin`](crate::PinnedInput::pin) and give each the
//! pin, so that none of them reads another file that has taken its place.
//! [`PinnedInput`](crate::PinnedInput) says how far that goes. It
//! does not help against changes to the file itself.
//!
//! # Errors
//!
//! Every operation returns [`Error`](crate::Error), and lists the
//! [`ErrorKind`](crate::ErrorKind)s that are its own. The others can come from any of
//! them, as far as it does what they are about: an operation that decodes no
//! elements does not find a broken one. They are:
//!
//! - [`Io`](crate::ErrorKind::Io): reading failed, or a thread could not be
//!   started.
//! - The kinds for a PBF that cannot be decoded, such as
//!   [`Blob`](crate::ErrorKind::Blob),
//!   [`WireFormat`](crate::ErrorKind::WireFormat),
//!   [`StringtableUtf8`](crate::ErrorKind::StringtableUtf8),
//!   [`StringtableIndexOutOfBounds`](crate::ErrorKind::StringtableIndexOutOfBounds),
//!   [`InvalidData`](crate::ErrorKind::InvalidData),
//!   [`MissingHeader`](crate::ErrorKind::MissingHeader) and
//!   [`UnsupportedRequiredFeature`](crate::ErrorKind::UnsupportedRequiredFeature).
//! - [`InputReplaced`](crate::ErrorKind::InputReplaced): the input was
//!   replaced by another file during the run, or since the caller pinned it, and
//!   the first could not be reached again.
//! - [`InvalidArgument`](crate::ErrorKind::InvalidArgument): an operation that
//!   has direct reads was asked for them in a build without the
//!   `linux-direct-io` feature.
//! - [`PlatformUnsupported`](crate::ErrorKind::PlatformUnsupported): the
//!   system refuses the direct reads that were asked for.
//! - [`Cancelled`](crate::ErrorKind::Cancelled): the host's invocation was
//!   cancelled.
//! - [`Sealed`](crate::ErrorKind::Sealed): the host's invocation had ended.
//! - [`Internal`](crate::ErrorKind::Internal) and
//!   [`Panicked`](crate::ErrorKind::Panicked): a defect in pbfhogg, or a panic
//!   in a callback it was given. Not every panic becomes an error: one can also
//!   go on in the thread that made the call, and one in the work given to the
//!   host's [`Executor`](crate::host::Executor) is handled as that says.
//!
//! # Example
//!
//! Print the ten most frequent keys of a file:
//!
//! ```rust,no_run
//! use std::path::Path;
//! use std::sync::Arc;
//!
//! use pbfhogg::host::{
//!     Diagnostics, Executor, Host, Invocation, MachineProbe, NoProcessActions, PageCachePolicy,
//! };
//! use pbfhogg::inspect::{CountTagsOptions, count_tags};
//!
//! let host = Host {
//!     diagnostics: Diagnostics::discard(),
//!     process: Arc::new(NoProcessActions),
//!     resources: Arc::new(MachineProbe),
//!     page_cache: PageCachePolicy::Keep,
//!     executor: Executor::Ambient,
//!     invocation: Invocation::new(),
//! };
//! let counts = count_tags(
//!     Path::new("denmark.osm.pbf"),
//!     &CountTagsOptions::default(),
//!     &host,
//! )?;
//! for row in counts.rows.iter().take(10) {
//!     println!("{} {}", row.count, row.key);
//! }
//! # Ok::<(), pbfhogg::Error>(())
//! ```

pub use crate::commands::check::index::{
    BlobIndexReport, BlobIndexViolation, BlobIndexViolationKind, CheckBlobIndexesOptions,
    check_blob_indexes,
};
pub use crate::commands::check::locations::{
    CheckWayLocationsOptions, LocationAgreement, WayLocationReport, WayLocationViolation,
    WayLocationViolationKind, check_way_locations,
};
pub use crate::commands::check::pair::{IdAndReferenceOutcomes, check_ids_and_references};
pub use crate::commands::check::refs::{
    CheckReferencesOptions, MissingCount, MissingReference, ReferenceReport, RelationReferences,
    check_references,
};
pub use crate::commands::check::verify_ids::{
    CheckIdsOptions, IdKindReport, IdReport, IdViolation, check_ids,
};
pub use crate::commands::check::{CheckOutcome, StopReason, StoppedCheck};
pub use crate::commands::digest::{Digest, DigestForm, DigestOptions, KindDigest, digest};
pub use crate::commands::inspect::blob_indexes::{
    BlobIndexEntry, BlobIndexSummary, BlobIndexTotals, ClaimedIdRange, SummarizeBlobIndexesOptions,
    summarize_blob_indexes,
};
pub use crate::commands::inspect::find_element::{FindElementOptions, FoundElement, find_element};
pub use crate::commands::inspect::node_stats::{
    AxisStats, CoordinateRange, MeasureNodeCoordinatesOptions, NodeCoordinateStats,
    measure_node_coordinates,
};
pub use crate::commands::inspect::summary::{
    BlobOrder, BlobRun, BlobRunKind, BlobSummary, BlobTotals, FileSummary, IdRange, IdSummary,
    MetadataSummary, NodeBounds, SummarizeOptions, TimestampRange, summarize,
};
pub use crate::commands::tags_count::{
    CountTagsOptions, TagCount, TagCountOrder, TagCounts, count_tags,
};

// The report that the command line prints, its keys, and the header read.
#[doc(hidden)]
pub use crate::commands::inspect::{
    BlockDetail, InspectGetKey, InspectHeader, InspectReport, InspectRequest, InspectValue,
    inspect_get, inspect_header, inspect_report,
};
