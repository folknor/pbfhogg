//! Take part of an OpenStreetMap PBF. Needs the `subset` feature.
//!
//! | To | Call | Command |
//! |---|---|---|
//! | take the elements in a region | [`extract`] | `extract` |
//! | take several regions in one run | [`extract_many`] | `extract --config` |
//! | take the elements with certain tags | [`filter_by_tags`] | `tags-filter` |
//! | take elements by their IDs | [`select_by_id`] | `getid` |
//! | take all others | [`remove_by_id`] | `getid --invert` |
//! | take what refers to certain elements | [`select_parents`] | `getparents` |
//! | take the last versions up to a point in time | [`snapshot_at`] | `time-filter` |
//!
//! What a way or relation in the output refers to need not be in it.
//! [`extract`] and [`extract_many`] have an [`ExtractStrategy`] for that.
//! [`filter_by_tags`] and [`select_by_id`] have [`References`]: the first adds
//! what the elements refer to by default, the second does not. The others
//! do not follow references.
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
//! a run that fails tries to remove. With
//! [`Overwrite::Replace`](crate::Overwrite::Replace) it can take the place of
//! the input itself, which stays as it is until the output is complete.
//!
//! Where an output carries over the bounding box of the input, an edge finer
//! than 10^-7 degree can move outwards, by less than that.
//!
//! Most operations skip what they do not need by the indexdata that pbfhogg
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
//!   see [`Output`](crate::Output#the-contract). If only the sync of a directory
//!   failed, with the output in its place, the error has the result of the
//!   operation: see [`published_result`](crate::Error::published_result).
//! - [`InvalidArgument`](crate::ErrorKind::InvalidArgument): the output was
//!   bound to another invocation than the host's, or direct reads were asked
//!   for in a build without the `linux-direct-io` feature.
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
//!         // For a file without indexdata, as downloads commonly are.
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

pub use crate::commands::getid::{
    ElementIds, RemoveByIdOptions, RemoveByIdStats, SelectByIdOptions, SelectByIdStats,
    remove_by_id, select_by_id,
};
pub use crate::commands::getparents::{SelectParentsOptions, SelectParentsStats, select_parents};
pub use crate::commands::relation_closure::References;
pub use crate::commands::tags_filter::pbf::{
    FilterByTagsOptions, FilterByTagsStats, filter_by_tags,
};
pub use crate::commands::time_filter::{SnapshotAtOptions, SnapshotAtStats, snapshot_at};

// The ID arguments and files of the command line.
#[doc(hidden)]
pub use crate::commands::getid::{parse_ids, read_id_file, read_ids_from_pbf};
// The cutoff argument of the command line's `time-filter`.
#[doc(hidden)]
pub use crate::commands::time_filter::parse_cutoff;
// The config file of the command line's `extract --config`.
#[doc(hidden)]
pub use crate::commands::extract::{ExtractSlot, parse_extract_config};
