//! One module per check. Each `run` makes its outputs in a fresh directory
//! of the run, records every comparison on the harness and returns its
//! claim.
pub(crate) mod apply_changes;
pub(crate) mod apply_model;
pub(crate) mod sort;

pub(crate) mod add_locations;
pub(crate) mod add_locations_forced;
pub(crate) mod cat;
pub(crate) mod cat_dedupe;
pub(crate) mod check_refs;
pub(crate) mod dedupe_plan;
pub(crate) mod digest;
pub(crate) mod field_policies;
pub(crate) mod geocode;
pub(crate) mod getparents;
pub(crate) mod inspect;
pub(crate) mod inspect_tags;
pub(crate) mod tags_filter;
pub(crate) type ReadCheck = fn(
    &mut crate::harness::Harness,
    &std::path::Path,
    bool,
) -> Result<Option<String>, crate::error::Error>;

pub(crate) mod getid_removeid;

pub(crate) mod extract;
pub(crate) mod extract_history;

pub(crate) mod multi_extract;

pub(crate) mod check_ids;
pub(crate) mod degrade;
pub(crate) mod repack;

pub(crate) mod hidden_changes;
pub(crate) mod merge_changes;
pub(crate) mod tags_filter_osc;

pub(crate) mod derive_changes;
pub(crate) mod diff;
pub(crate) mod renumber;
pub(crate) mod time_filter;
pub(crate) type PairCheck = fn(
    &mut crate::harness::Harness,
    &std::path::Path,
    &std::path::Path,
    bool,
) -> Result<Option<String>, crate::error::Error>;
