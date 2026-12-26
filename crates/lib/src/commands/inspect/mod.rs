//! The command `inspect`: the report (metadata, block breakdown, ordering), and
//! beside it one element and the statistics of the node coordinates, which are
//! documented operations of `crate::inspect`.

pub(crate) mod find_element;
mod format;
mod json;
mod keys;
pub(crate) mod node_stats;
mod project;
mod report;
mod scan;
mod types;

pub use format::format_replication_timestamp;
pub use keys::{InspectGetKeyKind, InspectGetLookup, InspectGetNeed, inspect_get_lookup};
pub use scan::{InspectHeader, InspectOptions, inspect, inspect_header, inspect_with_get};
pub use types::InspectReport;
