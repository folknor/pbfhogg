//! The command layer: one module per command, and the modules they share.
//!
//! Every declaration names the features (groups of commands) that use the
//! module, never `commands`, which is only their sum.
//!
//! Output files are written only through `crate::output`, unless the caller hands
//! over a writer, and scratch only through `crate::scratch`; the crate root denies
//! the methods clippy.toml lists.

// The commands. `crates/lib/tests/cancel.rs` reads the declarations up to
// "Used by one group" as the inventory of commands. Each group has a public
// module (`crate::changes`), and its commands are private to the crate.
#[cfg(feature = "transform")]
pub(crate) mod altw;
#[cfg(feature = "changes")]
pub(crate) mod apply_changes;
#[cfg(feature = "transform")]
pub(crate) mod cat;
#[cfg(feature = "inspect")]
pub(crate) mod check;
#[cfg(feature = "transform")]
pub(crate) mod degrade;
#[cfg(feature = "changes")]
pub(crate) mod diff;
#[cfg(feature = "inspect")]
pub(crate) mod digest;
#[cfg(feature = "geojson")]
pub(crate) mod export;
#[cfg(feature = "subset")]
pub(crate) mod extract;
#[cfg(feature = "subset")]
pub(crate) mod getid;
#[cfg(feature = "subset")]
pub(crate) mod getparents;
#[cfg(feature = "inspect")]
pub(crate) mod inspect;
#[cfg(feature = "changes")]
pub(crate) mod merge_changes;
#[cfg(feature = "transform")]
pub(crate) mod renumber;
#[cfg(feature = "transform")]
pub(crate) mod repack;
#[cfg(feature = "transform")]
pub(crate) mod sort;
#[cfg(feature = "inspect")]
pub(crate) mod tags_count;
// One operation in two groups: `subset` filters a PBF, `changes` an OSC.
#[cfg(any(feature = "changes", feature = "subset"))]
pub(crate) mod tags_filter;
#[cfg(feature = "subset")]
pub(crate) mod time_filter;

// Used by one group.
#[cfg(feature = "transform")]
pub(crate) mod blob_merge;
#[cfg(feature = "subset")]
pub(crate) mod prepared;
#[cfg(feature = "subset")]
pub(crate) mod relation_closure;
#[cfg(feature = "subset")]
pub(crate) mod spatial;

// Shared by several.
#[cfg(any(feature = "subset", feature = "transform"))]
pub(crate) mod clean;
#[cfg(any(feature = "subset", feature = "transform"))]
pub(crate) mod descriptors;
#[cfg(any(feature = "changes", feature = "subset", feature = "transform"))]
#[cfg_attr(not(feature = "commands"), allow(dead_code))]
pub(crate) mod framed_blocks;
#[cfg(any(
    feature = "changes",
    feature = "subset",
    feature = "transform",
    feature = "geojson"
))]
#[cfg_attr(not(feature = "commands"), allow(dead_code))]
pub(crate) mod header_overrides;
#[cfg_attr(not(feature = "commands"), allow(dead_code))]
pub(crate) mod input_front;
#[cfg(any(
    feature = "changes",
    feature = "subset",
    feature = "transform",
    feature = "geojson"
))]
#[cfg_attr(not(feature = "commands"), allow(dead_code))]
pub(crate) mod output_header;
#[cfg(any(
    feature = "changes",
    feature = "subset",
    feature = "transform",
    feature = "geojson"
))]
#[cfg_attr(not(feature = "commands"), allow(dead_code))]
pub(crate) mod pbf_output;
#[cfg(any(
    feature = "changes",
    feature = "subset",
    feature = "transform",
    feature = "geojson"
))]
pub(crate) mod split;
#[cfg(any(feature = "subset", feature = "inspect"))]
#[cfg_attr(not(feature = "commands"), allow(dead_code))]
pub(crate) mod tag_select;
#[cfg(any(feature = "transform", feature = "geojson"))]
pub(crate) mod way_locations;

pub use crate::read::probe::{has_indexdata, has_indexdata_in, has_tagdata};
pub use crate::timestamp::{TimestampError, parse_rfc3339_utc};

// Alias for crate::Result kept for short `super::Result` imports inside command
// implementations.
pub(crate) type Result<T> = crate::Result<T>;
