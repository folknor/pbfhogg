//! Look at an OpenStreetMap PBF. Needs the `inspect` feature.
//!
//! | To | Call | Command |
//! |---|---|---|
//! | count the tags | [`count_tags`] | `inspect tags` |
//! | compute a digest, to compare what files hold | [`digest`] | `digest` |
//!
//! What the commands `check` and `inspect` do besides has no documented
//! function yet.
//!
//! # Calling an operation
//!
//! An operation takes its input, its options, and a
//! [`Host`](crate::host::Host). Everything with a sensible default is in the
//! options, so a struct literal names what it changes and ends in
//! `..Default::default()`. The result is what was found. No operation
//! here writes a file.
//!
//! That an operation succeeds does not mean that the input is sound. Each says
//! what it checks, and what it does with a file without the indexdata that
//! pbfhogg puts in the PBFs it writes.
//!
//! # Errors
//!
//! Every operation returns [`Error`](crate::Error), and lists the
//! [`ErrorKind`](crate::ErrorKind)s that are its own. The others are:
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
//!   replaced by another file during the run, and the first could not be
//!   reached again.
//! - [`InvalidArgument`](crate::ErrorKind::InvalidArgument): an operation that
//!   has direct reads was asked for them in a build without the
//!   `linux-direct-io` feature.
//! - [`PlatformUnsupported`](crate::ErrorKind::PlatformUnsupported): the
//!   system refuses the direct reads that were asked for.
//! - [`Cancelled`](crate::ErrorKind::Cancelled): the host's invocation was
//!   cancelled.
//! - [`Sealed`](crate::ErrorKind::Sealed): the host's invocation had ended.
//! - [`Internal`](crate::ErrorKind::Internal) and
//!   [`Panicked`](crate::ErrorKind::Panicked): a defect in pbfhogg.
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

pub use crate::commands::digest::{Digest, DigestForm, DigestOptions, KindDigest, digest};
pub use crate::commands::tags_count::{
    CountTagsOptions, TagCount, TagCountOrder, TagCounts, count_tags,
};

// The command line's `inspect`, whose entry points are not designed yet.
#[doc(hidden)]
pub use crate::commands::inspect::{
    InspectGetKeyKind, InspectGetLookup, InspectGetNeed, InspectHeader, InspectOptions,
    InspectReport, format_replication_timestamp, inspect, inspect_get_lookup, inspect_header,
    inspect_with_get, node_stats, show_element_to,
};
