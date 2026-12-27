//! Make, combine, filter and apply OpenStreetMap changes. Needs the
//! `changes` feature.
//!
//! Changes come as change files (OSC, `.osc` or `.osc.gz`), data as PBF.
//!
//! | To | Call | Command |
//! |---|---|---|
//! | bring a PBF up to date | [`apply_changes`] | `apply-changes` |
//! | put change files together | [`merge_changes`] | `merge-changes` |
//! | the same, keeping only the last change of each object | [`simplify_changes`] | `merge-changes --simplify` |
//! | filter by tag, keeping all deletes and all creates and modifies marked `visible="false"` | [`filter_changes`] | `tags-filter` |
//! | get the changes between two PBFs | [`derive_changes`] | `diff --format osc` |
//! | read the differences between two PBFs | [`diff`] | `diff` |
//! | count them | [`diff_stats`] | `diff --quiet` |
//!
//! To read change files into memory instead, see [`osc`](crate::osc).
//!
//! # Calling an operation
//!
//! An operation takes its inputs, its output, what else it cannot do
//! without, its options, and a [`Host`](crate::host::Host). Everything with a
//! sensible default is in the options, so a struct literal names what it
//! changes and ends in `..Default::default()`. The result says what was done.
//!
//! An [`Output`](crate::Output) appears under its name only once it is
//! complete: until then it is a temporary file, by default beside it, which
//! a run that fails tries to remove. The name of a change file decides its form:
//! `.osc` is written plain and `.osc.gz` gzipped.
//!
//! # Errors
//!
//! Every operation returns [`Error`](crate::Error), and lists the
//! [`ErrorKind`](crate::ErrorKind)s that are its own. The others are:
//!
//! - [`Io`](crate::ErrorKind::Io): reading or writing failed, or gzipped
//!   input is damaged.
//! - [`PlatformUnsupported`](crate::ErrorKind::PlatformUnsupported): the
//!   system refuses the direct reads or the output backend that were asked
//!   for.
//!
//! From an operation that takes an [`Output`](crate::Output):
//!
//! - [`Output`](crate::ErrorKind::Output): the output could not be put in its
//!   place. An error after it replaced a file can leave the new one there:
//!   see [`Output`](crate::Output#the-contract). If only the sync of a directory
//!   failed, with the output in its place, the error has the result of the
//!   operation: see [`published_result`](crate::Error::published_result).
//! - [`InvalidArgument`](crate::ErrorKind::InvalidArgument): the output was
//!   bound to another invocation than the host's.
//!
//! From an operation that reads a PBF:
//!
//! - The kinds for a PBF that cannot be decoded, such as
//!   [`Blob`](crate::ErrorKind::Blob),
//!   [`WireFormat`](crate::ErrorKind::WireFormat),
//!   [`MissingHeader`](crate::ErrorKind::MissingHeader) and
//!   [`UnsupportedRequiredFeature`](crate::ErrorKind::UnsupportedRequiredFeature).
//! - [`InvalidArgument`](crate::ErrorKind::InvalidArgument): direct reads were
//!   asked for in a build without the `linux-direct-io` feature.
//! - [`InputReplaced`](crate::ErrorKind::InputReplaced): the PBF was replaced
//!   by another file during the run, and the first could not be reached again.
//!
//! And from any of them:
//!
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
//! Send someone the changes between two extracts instead of the whole new
//! one, and bring their old extract up to date with them:
//!
//! ```rust,no_run
//! use std::path::Path;
//! use std::sync::Arc;
//!
//! use pbfhogg::changes::{
//!     ApplyChangesOptions, DeriveChangesOptions, apply_changes, derive_changes,
//! };
//! use pbfhogg::host::{
//!     Diagnostics, Executor, Host, Invocation, MachineProbe, NoProcessActions, PageCachePolicy,
//! };
//! use pbfhogg::scratch::RunScratch;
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
//! let old = Path::new("monday.osm.pbf");
//! let new = Path::new("tuesday.osm.pbf");
//! let changes = Path::new("monday-to-tuesday.osc.gz");
//!
//! derive_changes(
//!     old,
//!     new,
//!     Output::new(changes, Overwrite::Refuse, &host.diagnostics)?,
//!     RunScratch::create(Path::new("."), &host)?,
//!     &DeriveChangesOptions::default(),
//!     &host,
//! )?;
//!
//! apply_changes(
//!     old,
//!     changes,
//!     Output::new(Path::new("updated.osm.pbf"), Overwrite::Refuse, &host.diagnostics)?,
//!     &ApplyChangesOptions::default(),
//!     &host,
//! )?;
//! # Ok::<(), pbfhogg::Error>(())
//! ```
//!
//! `updated.osm.pbf` then has the content of `tuesday.osm.pbf`, as [`diff`]
//! compares it; [`derive_changes`] says what that takes and what is left out.
//! Its header does not say which state of the data it is at: set that with
//! [`ApplyChangesOptions::header`].

pub use crate::commands::apply_changes::{
    ApplyChangesOptions, ApplyChangesStats, LocationStats, LocationsOnWays, apply_changes,
};
pub use crate::commands::diff::derive::{DeriveChangesOptions, DeriveChangesStats, derive_changes};
// Whether the name of an OSC output is one the operations take.
pub use crate::commands::diff::{CompareOptions, DiffOptions, DiffStats, diff, diff_stats};
pub use crate::commands::merge_changes::{
    MergeChangesOptions, MergeChangesStats, SimplifyChangesOptions, merge_changes, simplify_changes,
};
pub use crate::commands::tags_filter::osc::{
    FilterChangesOptions, FilterChangesStats, filter_changes,
};
#[doc(hidden)]
pub use crate::osc::write::output_is_gzip;
