//! Turn an OpenStreetMap PBF into GeoJSON. Needs the `geojson` feature.
//!
//! | To | Call | Command |
//! |---|---|---|
//! | export nodes, and ways that have locations in the file | [`export`] | `export` |
//! | export ways, taking node locations from a sorted, indexed PBF | [`locate_and_export_ways`] | `export --resolve-way-locations` |
//!
//! In OpenStreetMap a way has no coordinates of its own, only the IDs of its
//! nodes. Some files have the locations stored with the ways as well, and declare
//! `LocationsOnWays` in the header. Common downloads do not. [`export`] takes
//! such a file only if it is asked for nodes alone. To export the ways of one
//! many times, or if it is too large for [`locate_and_export_ways`], first make a
//! file with locations of it: `pbfhogg::transform::add_locations_to_ways`, which
//! needs the `transform` feature.
//!
//! # Which elements become features
//!
//! A node becomes a `Point`, and a way a `LineString` or a `Polygon`. Relations
//! are not exported, multipolygons and boundaries included.
//!
//! An element needs a tag to be exported, namely one that is written as a
//! [property](#properties). So most nodes, which only give ways their shape, are
//! left out, and so is an element whose tags are all left out by `properties`.
//! Then the tag expressions choose, which can match any tag of the element, written
//! or not, and the box.
//!
//! The features are in the order of the input.
//!
//! # Geometry
//!
//! Coordinates are in degrees, longitude first, with at most 7 decimals.
//!
//! A way is an area if it has at least four references to nodes, the first and
//! the last to the same node, and is tagged `area=yes` or with one of the keys
//! `building`, `landuse`, `natural`, `leisure`, `amenity`, `boundary` and
//! `waterway`, but not `area=no`. All tags in the input decide this, whether they
//! are written or not. An area becomes a `Polygon`, whose ring is closed and runs
//! counterclockwise. Every other way becomes a `LineString`, whose positions can
//! all be the same.
//!
//! An element that is chosen and has no valid geometry is left out and counted:
//!
//! - one with a position that, as it would be written, is outside longitude -180
//!   to 180 or latitude -90 to 90 ([`locate_and_export_ways`] fails for a node of a
//!   way that is not on the globe);
//! - a way with fewer than two locations;
//! - an area whose ring, as it would be written, has a signed area of 0: its
//!   corners are on one line, or it crosses itself and its loops cancel out. That a
//!   ring crosses itself is not checked otherwise.
//!
//! # Properties
//!
//! Every feature has the properties `@id`, a number, and `@type`, which is `node`
//! or `way`. The feature has no `id` member. The two together are unique unless an
//! element is in the input more than once, as in a file with history.
//!
//! With the option `metadata` come `@version`, `@timestamp`, `@changeset`, `@uid`,
//! `@user` and `@visible`, each only if the element has it. A node that is stored
//! packed with others, as most are, and has a version also gets `@visible`, as
//! `true`, if the file does not say. The time is in UTC, such as
//! `2026-12-26T09:30:00Z`, with milliseconds if they are not 0. A time outside
//! the years 0000 to 9999 and a user name that the blob does not have are errors.
//!
//! The tags of the element come last, by default all but those with one of the
//! names above. The names of metadata are only taken if metadata is asked for.
//! If an element has a key twice, the first is written. Tag expressions, and what
//! makes a way an area, look at both.
//!
//! # Calling an operation
//!
//! An operation takes its input, the writer for the output, what else it cannot do
//! without, its options, and a [`Host`](crate::host::Host). Everything with a
//! sensible default is in the options, so a struct literal names what it changes and
//! ends in `..Default::default()`. The result says what was written.
//!
//! The features go to the writer as the run goes, in many small writes, so a file or
//! a socket should be buffered. When all is written, the writer is flushed. A
//! run that fails can have written anything from nothing to the whole output, does
//! not take it back, and need not have flushed it. If writing is what failed, it
//! can have ended in the middle of a feature.
//!
//! For a file that appears only if the export succeeds, write to an
//! [`Output`](crate::Output) and publish it after, as the examples of both
//! operations do. [`BoundOutput::publish`](crate::BoundOutput::publish) says what
//! an error of its own means.
//!
//! Do not write over the input. It is still being read, and what would take its
//! place is no PBF.
//!
//! # Errors
//!
//! Both operations return [`Error`](crate::Error), and list the
//! [`ErrorKind`](crate::ErrorKind)s that are their own. The others are:
//!
//! - [`Io`](crate::ErrorKind::Io): reading or writing failed. If the writer's
//!   [`std::io::Error`] is itself made from an [`Error`](crate::Error), as those of
//!   an [`OutputWriter`](crate::output::OutputWriter) can be, the call returns that
//!   one, of whatever kind it is.
//! - The kinds for a PBF that cannot be decoded, such as
//!   [`Blob`](crate::ErrorKind::Blob),
//!   [`WireFormat`](crate::ErrorKind::WireFormat),
//!   [`StringtableUtf8`](crate::ErrorKind::StringtableUtf8),
//!   [`StringtableIndexOutOfBounds`](crate::ErrorKind::StringtableIndexOutOfBounds),
//!   [`InvalidData`](crate::ErrorKind::InvalidData),
//!   [`MissingHeader`](crate::ErrorKind::MissingHeader) and
//!   [`UnsupportedRequiredFeature`](crate::ErrorKind::UnsupportedRequiredFeature).
//! - [`InvalidArgument`](crate::ErrorKind::InvalidArgument): the box in the options
//!   is not valid: see [`Bbox::validate`](crate::geo::Bbox::validate). The input has
//!   not been opened, and nothing has been written.
//! - [`Cancelled`](crate::ErrorKind::Cancelled): the host's invocation was
//!   cancelled. The whole output can have been written by then.
//! - [`Sealed`](crate::ErrorKind::Sealed): the host's invocation had ended.
//! - [`Internal`](crate::ErrorKind::Internal) and
//!   [`Panicked`](crate::ErrorKind::Panicked): a defect in pbfhogg, or a panic
//!   in a callback it was given. Not every panic becomes an error: one can also
//!   go on in the thread that made the call, and one in the work given to the
//!   host's [`Executor`](crate::host::Executor) is handled as that says.
//!
//! # Example
//!
//! Print the nodes that are named cities, one on each line, with the name as the
//! only tag:
//!
//! ```rust,no_run
//! use std::io::BufWriter;
//! use std::path::Path;
//! use std::sync::Arc;
//!
//! use pbfhogg::geojson::{ExportKinds, ExportOptions, export};
//! use pbfhogg::host::{
//!     Diagnostics, Executor, Host, Invocation, MachineProbe, NoProcessActions, PageCachePolicy,
//! };
//!
//! let host = Host {
//!     diagnostics: Diagnostics::discard(),
//!     process: Arc::new(NoProcessActions),
//!     resources: Arc::new(MachineProbe),
//!     page_cache: PageCachePolicy::Keep,
//!     executor: Executor::Ambient,
//!     invocation: Invocation::new(),
//! };
//! let options = ExportOptions {
//!     kinds: ExportKinds::Nodes,
//!     expressions: vec!["place=city".parse()?],
//!     properties: Some(["name".to_owned()].into()),
//!     ..ExportOptions::default()
//! };
//! let stats = export(
//!     Path::new("denmark.osm.pbf"),
//!     &mut BufWriter::new(std::io::stdout()),
//!     &options,
//!     &host,
//! )?;
//! eprintln!("{} cities", stats.nodes_written);
//! # Ok::<(), pbfhogg::Error>(())
//! ```

pub use crate::commands::export::located::{
    LocateAndExportWaysOptions, LocateAndExportWaysStats, locate_and_export_ways,
};
pub use crate::commands::export::{ExportFormat, ExportKinds, ExportOptions, ExportStats, export};
