//! The command `inspect`. [`summary`] and [`blob_indexes`] are the two halves of its
//! report as documented operations of `crate::inspect`, one element and the
//! statistics of the node coordinates are others. The report that the command
//! line prints from them, its keys and the header read are the command line's own.

pub(crate) mod blob_indexes;
pub(crate) mod find_element;
mod format;
mod json;
mod keys;
pub(crate) mod node_stats;
mod project;
mod report;
mod scan;
pub(crate) mod summary;
mod types;

pub use keys::InspectGetKey;
pub use report::{BlockDetail, InspectReport};
pub use scan::{
    InspectHeader, InspectRequest, InspectValue, inspect_get, inspect_header, inspect_report,
};
