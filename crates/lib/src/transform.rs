//! Rewrite an OpenStreetMap PBF. Needs the `transform` feature.
//!
//! | To | Call | Command |
//! |---|---|---|
//! | put files one after the other | [`concatenate`] | `cat` |
//! | give a file indexdata | [`concatenate`] | `cat` |
//! | keep only some kinds of element | [`concatenate`] | `cat --type` |
//! | clean metadata, such as user names | [`concatenate`] | `cat --clean` |
//! | repair metadata stored in several parts | [`concatenate`] | `cat --repair` |
//! | combine sorted files without the copies they share | [`merge`] | `cat --dedupe` |
//! | replace wrong indexdata | [`reindex`] | `cat --reindex` |
//! | put a file in order | [`sort`] | `sort` |
//! | give the elements new IDs | [`renumber`] | `renumber` |
//! | give the ways the locations of their nodes | [`add_locations_to_ways`] | `add-locations-to-ways` |
//! | change how many elements a blob holds | [`repack`] | `repack` |
//!
//! To take part of a file by region, tags or IDs instead, see `pbfhogg::subset`,
//! which needs the `subset` feature. The command `degrade`, which makes files
//! that are hard on pbfhogg, to test it with, has no documented function.
//!
//! # Calling an operation
//!
//! An operation takes its input or inputs, its output, its options, and a
//! [`Host`](crate::host::Host). Everything with a sensible default is in the
//! options, so a struct literal names what it changes and ends in
//! `..Default::default()`. The result says what was written.
//!
//! [`add_locations_to_ways`] also takes a
//! [`RunScratch`](crate::scratch::RunScratch), the directory for its temporary
//! files. Some of the others can write temporary files beside the output, and
//! say when.
//!
//! An [`Output`](crate::Output) appears under its name only once it is
//! complete: until then it is a temporary file, by default beside it, which
//! a run that fails tries to remove. With
//! [`Overwrite::Replace`](crate::Overwrite::Replace) it can take the place of
//! an input itself, which stays as it is until the output is complete.
//!
//! Where an output has a bounding box worked out from the inputs, an edge finer
//! than 10^-7 degree can move outwards, by less than that.
//!
//! # Indexdata
//!
//! pbfhogg puts indexdata in the PBFs it writes: with each blob, which kind of
//! element it holds, which IDs and how many. Many operations use it to copy or
//! skip blobs without decoding them, and trust it. Files from elsewhere commonly
//! have none, and each operation says what it does with such a file.
//! [`concatenate`] adds what is missing, [`reindex`] replaces what is wrong.
//!
//! Not every blob can have indexdata. It describes elements of one kind, stored
//! in one way, so there is none for a blob that is empty, mixes kinds of element,
//! or has nodes both singly and packed in one group. Files that are written
//! today rarely have such blobs. Each operation says what it does with one.
//!
//! With the indexdata, a list of the tag keys in the blob can be written, which
//! lets a filter by tags skip blobs. There is none if there are too many keys
//! for the space, [`renumber`] leaves it out, and [`add_locations_to_ways`]
//! mostly does for ways. [`reindex`] adds it.
//!
//! # Errors
//!
//! Every operation returns [`Error`](crate::Error), and lists the
//! [`ErrorKind`](crate::ErrorKind)s that are its own. The others are:
//!
//! - [`Io`](crate::ErrorKind::Io): reading or writing failed.
//! - The kinds for a PBF that cannot be decoded, such as
//!   [`Blob`](crate::ErrorKind::Blob),
//!   [`WireFormat`](crate::ErrorKind::WireFormat),
//!   [`StringtableUtf8`](crate::ErrorKind::StringtableUtf8),
//!   [`StringtableIndexOutOfBounds`](crate::ErrorKind::StringtableIndexOutOfBounds),
//!   [`InvalidData`](crate::ErrorKind::InvalidData),
//!   [`MissingHeader`](crate::ErrorKind::MissingHeader) and
//!   [`UnsupportedRequiredFeature`](crate::ErrorKind::UnsupportedRequiredFeature).
//!   The data of a blob that is copied need not have been checked, so that an
//!   operation succeeds does not mean that the input is sound.
//! - [`BlobTooLarge`](crate::ErrorKind::BlobTooLarge): something to be written
//!   does not fit a PBF blob: a single element, a group of them that cannot be
//!   divided further, or the header with the fields set through `header`.
//! - [`InputReplaced`](crate::ErrorKind::InputReplaced): an input was
//!   replaced by another file during the run, and the first could not be
//!   reached again.
//! - [`Output`](crate::ErrorKind::Output): the output could not be put in its
//!   place. An error after it replaced a file can leave the new one there:
//!   see [`Output`](crate::Output#the-contract). If only the sync of a directory
//!   failed, with the output in its place, the error has the result of the
//!   operation: see [`published_result`](crate::Error::published_result).
//! - [`InvalidArgument`](crate::ErrorKind::InvalidArgument): the output was
//!   bound to another invocation than the host's, or an operation that has
//!   direct reads was asked for them in a build without the `linux-direct-io`
//!   feature.
//! - [`PlatformUnsupported`](crate::ErrorKind::PlatformUnsupported): the
//!   system refuses the direct reads or the output backend that were asked
//!   for.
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
//! Give a file from elsewhere indexdata, so that later operations on it are
//! faster:
//!
//! ```rust,no_run
//! use std::path::Path;
//! use std::sync::Arc;
//!
//! use pbfhogg::host::{
//!     Diagnostics, Executor, Host, Invocation, MachineProbe, NoProcessActions, PageCachePolicy,
//! };
//! use pbfhogg::transform::{ConcatenateOptions, concatenate};
//! use pbfhogg::{Output, Overwrite};
//!
//! let host = Host {
//!     diagnostics: Diagnostics::discard(),
//!     process: Arc::new(NoProcessActions),
//!     resources: Arc::new(MachineProbe),
//!     page_cache: PageCachePolicy::Keep,
//!     executor: Executor::Ambient,
//!     invocation: Invocation::new(),
//! };
//! let stats = concatenate(
//!     &[Path::new("denmark-latest.osm.pbf")],
//!     Output::new(
//!         Path::new("denmark.osm.pbf"),
//!         Overwrite::Refuse,
//!         &host.diagnostics,
//!     )?,
//!     &ConcatenateOptions::default(),
//!     &host,
//! )?;
//! println!("{} blobs had no indexdata", stats.blobs_opened);
//! # Ok::<(), pbfhogg::Error>(())
//! ```
//!
//! Say what a file holds also if the call failed only once the file was in its
//! place:
//!
//! ```rust,no_run
//! use std::path::Path;
//!
//! use pbfhogg::transform::{SortOptions, SortStats, sort};
//! use pbfhogg::{Output, Overwrite};
//!
//! # fn run(host: &pbfhogg::host::Host) -> pbfhogg::Result<()> {
//! let output = Output::new(Path::new("sorted.osm.pbf"), Overwrite::Refuse, &host.diagnostics)?;
//! let sorted = sort(Path::new("a.osm.pbf"), output, &SortOptions::default(), host);
//! let stats = match &sorted {
//!     Ok(stats) => Some(stats),
//!     // The file is there, but might not be after a crash of the system.
//!     Err(error) => error.published_result::<SortStats>(),
//! };
//! if let Some(stats) = stats {
//!     println!("{} blobs rewritten", stats.blobs_rewritten);
//! }
//! sorted.map(drop)
//! # }
//! ```

pub use crate::commands::altw::{
    AddLocationsToWaysOptions, AddLocationsToWaysStats, LocationIndex, add_locations_to_ways,
};
pub use crate::commands::cat::dedupe::{MergeOptions, MergeStats, merge};
pub use crate::commands::cat::reindex::{ReindexOptions, ReindexStats, reindex};
pub use crate::commands::cat::{ConcatenateOptions, ConcatenateStats, concatenate};
// Makes test files for the routes of this crate: see ADR-0012.
#[doc(hidden)]
pub use crate::commands::degrade::{
    DegradeFlags, DegradeOptions, DegradeStats, DropSpec, Reencode, Unsort, degrade,
};
pub use crate::commands::renumber::{RenumberOptions, RenumberStats, renumber};
pub use crate::commands::repack::{RepackOptions, RepackStats, repack};
pub use crate::commands::sort::{SortOptions, SortStats, sort};
