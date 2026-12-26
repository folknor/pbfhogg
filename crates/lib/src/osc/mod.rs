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
pub mod parse;
#[cfg(feature = "changes")]
pub(crate) mod sorted;
pub(crate) mod version_floor;
#[cfg(feature = "changes")]
pub(crate) mod write;
pub(crate) mod xml_parse;

// OSC parsing reports typed `pbfhogg::Error`s: malformed OSC content is
// `InvalidData`, a failing read is `Io`.
type ParseResult<T> = crate::Result<T>;

pub use parse::*;

/// The one rule every OSC producer (`merge-changes`, `tags-filter` on an OSC,
/// `diff --format osc`) uses to frame its output, from the name the caller
/// chose: a name ending `.osc` is written plain (`Ok(false)`), a name ending
/// `.osc.gz` is gzipped (`Ok(true)`), and any other name is refused with an
/// `InvalidArgument` error naming both suffixes.
///
/// The match is on the final path component's raw bytes, so a non-UTF-8 name
/// is judged like any other, and it is case-sensitive: `.OSC` is refused.
/// Producers call this before any work, and never with a staging name.
///
/// # Errors
///
/// `InvalidArgument` when `destination` ends in neither suffix.
pub fn output_is_gzip(destination: &std::path::Path) -> crate::Result<bool> {
    let name = destination.as_os_str().as_encoded_bytes();
    if name.ends_with(b".osc.gz") {
        Ok(true)
    } else if name.ends_with(b".osc") {
        Ok(false)
    } else {
        Err(crate::Error::invalid_argument(format!(
            "OSC output name {} must end in .osc (written plain) or .osc.gz (gzipped)",
            destination.display()
        )))
    }
}
