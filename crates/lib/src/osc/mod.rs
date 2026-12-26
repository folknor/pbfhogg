//! Read OpenStreetMap change files (OSC). Needs the `osc` feature.
//!
//! A change file, `.osc` or `.osc.gz`, lists elements that were created,
//! modified or deleted. [`parse_osc_file`] reads one into memory, as a
//! [`CompactDiffOverlay`], and [`parse_osc_file_into`] adds another to it. The
//! overlay has the last change of each object: the elements to create or replace,
//! and separately the IDs of the deleted ones. A change that would take an object
//! back to a lower version is refused by default.
//!
//! To apply, combine, filter or make change files there is no need to parse
//! them: `pbfhogg::changes` does that from file to file, and needs the `changes`
//! feature. The library has no public writer for change files.
//!
//! # Example
//!
//! ```rust,no_run
//! use std::path::Path;
//!
//! let changes = pbfhogg::osc::parse_osc_file(Path::new("today.osc.gz"))?;
//! println!("{} ways to create or replace", changes.way_count());
//! # Ok::<(), pbfhogg::Error>(())
//! ```

mod compact;
mod interner;
pub(crate) mod parse;
#[cfg(feature = "changes")]
pub(crate) mod sorted;
pub(crate) mod version_floor;
#[cfg(feature = "changes")]
pub(crate) mod write;
pub(crate) mod xml_parse;

// OSC parsing reports typed `pbfhogg::Error`s: malformed OSC content is
// `InvalidData`, a failing read is `Io`.
type ParseResult<T> = crate::Result<T>;

pub use compact::{
    CompactMemberIter, CompactNodeRef, CompactRefIter, CompactRelationRef, CompactTagIter,
    CompactWayRef,
};
pub use parse::{CompactDiffOverlay, load_all_diffs, parse_osc_file, parse_osc_file_into};
