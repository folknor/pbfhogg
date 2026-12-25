//! Filter elements by tag expressions, as `osmium tags-filter` does.
//!
//! One operation over two kinds of file, each its own implementation in its
//! own feature: a PBF (`pbf`, under `subset`, public as
//! `crate::subset::filter_by_tags`) and an OSC change file (`osc`, under
//! `changes`, public as `crate::changes::filter_changes`).

#[cfg(feature = "changes")]
pub(crate) mod osc;
#[cfg(feature = "subset")]
pub(crate) mod pbf;
