//! Filter elements by tag expressions, as `osmium tags-filter` does.
//!
//! One operation over two kinds of file, each its own implementation in its
//! own feature: a PBF (`tags_filter`, under `subset`) and an OSC change file
//! (`osc`, under `changes`, public as `crate::changes::filter_changes`).

#[cfg(feature = "changes")]
pub(crate) mod osc;
#[cfg(feature = "subset")]
mod pbf;

#[cfg(feature = "subset")]
pub use pbf::{AddReferenced, TagsFilterOptions, TagsFilterStats, tags_filter};
