//! Take part of an OpenStreetMap PBF. Needs the `subset` feature.
//!
//! | To | Call | Command |
//! |---|---|---|
//! | take the elements in a region | [`extract`] | `extract` |
//! | take several regions in one run | [`extract_many`] | `extract --config` |
//!
//! # Calling an operation
//!
//! An operation takes its input, its output, what else it cannot do without,
//! its options, and a [`Host`](crate::host::Host). Everything with a sensible
//! default is in the options, so a struct literal names what it changes and
//! ends in `..Default::default()`. The result says what was written.
//!
//! An [`Output`](crate::Output) appears under its name only once it is
//! complete: until then it is a temporary file, by default beside it, which
//! a run that fails tries to remove.
//!
//! The operations skip what they do not need by the indexdata that pbfhogg
//! puts in the PBFs it writes. Files from elsewhere commonly have none. Each
//! operation says what it does with such a file.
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
//!   [`MissingHeader`](crate::ErrorKind::MissingHeader) and
//!   [`UnsupportedRequiredFeature`](crate::ErrorKind::UnsupportedRequiredFeature).
//! - [`InputReplaced`](crate::ErrorKind::InputReplaced): the input was
//!   replaced by another file during the run, and the first could not be
//!   reached again.
//! - [`Output`](crate::ErrorKind::Output): the output could not be put in its
//!   place. An error after it replaced a file can leave the new one there:
//!   see [`publication`](crate::publication).
//! - [`InvalidArgument`](crate::ErrorKind::InvalidArgument): the output was
//!   bound to another invocation than the host's.
//! - [`PlatformUnsupported`](crate::ErrorKind::PlatformUnsupported): the
//!   system refuses the output backend that was asked for.
//! - [`Cancelled`](crate::ErrorKind::Cancelled): the host's invocation was
//!   cancelled.
//! - [`Sealed`](crate::ErrorKind::Sealed): the host's invocation had ended.
//! - [`Internal`](crate::ErrorKind::Internal) and
//!   [`Panicked`](crate::ErrorKind::Panicked): a defect in pbfhogg.
//!
//! # Example
//!
//! Cut a city out of a country:
//!
//! ```rust,no_run
//! use std::path::Path;
//! use std::sync::Arc;
//!
//! use pbfhogg::geo::Bbox;
//! use pbfhogg::host::{
//!     Diagnostics, Executor, Host, Invocation, MachineProbe, NoProcessActions, PageCachePolicy,
//! };
//! use pbfhogg::subset::{ExtractOptions, extract};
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
//! let bbox: Bbox = "12.4,55.6,12.7,55.8".parse()?;
//! let stats = extract(
//!     Path::new("denmark.osm.pbf"),
//!     Output::new(
//!         Path::new("copenhagen.osm.pbf"),
//!         Overwrite::Refuse,
//!         &host.diagnostics,
//!     )?,
//!     &bbox.into(),
//!     &ExtractOptions {
//!         // For a file without indexdata.
//!         allow_unindexed: true,
//!         ..ExtractOptions::default()
//!     },
//!     &host,
//! )?;
//! println!("{} nodes, {} ways", stats.total_nodes(), stats.total_ways());
//! # Ok::<(), pbfhogg::Error>(())
//! ```

pub use crate::commands::extract::{
    ExtractManyOptions, ExtractOptions, ExtractStats, ExtractStrategy, Polygon, PolygonRings,
    Region, extract, extract_many,
};

// The config file of the command line's `extract --config`.
#[doc(hidden)]
pub use crate::commands::extract::{ExtractSlot, parse_extract_config};
