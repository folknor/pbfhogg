//! all: every check in suite order, each reported on its own line.
//!
//! A failing check does not stop the suite; an interrupt or an unsettled
//! launch or verifier error does. Absent optional inputs produce explicit skips.
//! An input declaring `HistoricalInformation` runs the history-only suite
//! ([`HISTORY_CHECKS`]), every other check an explicit skip.
use std::path::Path;
use std::time::Instant;

use crate::checks;
use crate::error::Error;
use crate::harness::{CheckStatus, Harness};
use crate::output;

#[derive(Debug, Default, PartialEq, Eq)]
pub(crate) struct Counts {
    pub(crate) passed: u32,
    pub(crate) failed: u32,
    pub(crate) environment: u32,
    pub(crate) skipped: u32,
    /// Every skipped entry and its reason, in suite order.
    pub(crate) skips: Vec<(String, String)>,
}

impl Counts {
    fn skip(&mut self, name: &str, why: &str) {
        self.skipped += 1;
        self.skips.push((name.to_owned(), why.to_owned()));
        output::result(&format!("{name}: SKIPPED ({why})"));
    }

    fn add(&mut self, status: CheckStatus) {
        match status {
            CheckStatus::Passed => self.passed += 1,
            CheckStatus::Failed => self.failed += 1,
            CheckStatus::Environment => self.environment += 1,
        }
    }
}

/// Before any check launches a tool: a bbox, or a multi-extract strip of it,
/// that one of the tools cannot take is a verifier error, and refusing it only
/// when extract is reached would spend the checks before it.
fn comparable_bbox(bbox: &pbfhogg_devkit::Bbox) -> Result<(), Error> {
    checks::extract::osmium_bbox(bbox)?;
    crate::extract_config::strips(bbox, crate::tunables::MULTI_EXTRACT_REGIONS)?;
    Ok(())
}

/// The checks with a route designed for input whose header declares
/// `HistoricalInformation`: on such input the suite runs these alone.
///
/// Every other check compares one record per kind and ID, and the suite's
/// shared ground is built the same way: field-policies' slice takes every
/// record of its first IDs and its strict walk refuses a repeat, and the
/// order gates the other checks share cannot tell an input's repeat from a
/// reference that misorders. Those checks are excluded rather than run, so a
/// history suite claims exactly what `verify extract` and `verify
/// multi-extract` run alone claim, and the result lines show every check it
/// left out. Input that repeats IDs without declaring history takes the
/// ordinary suite.
const HISTORY_CHECKS: [&str; 2] = ["extract", "multi-extract"];

/// The skip reason of a check the history-only suite leaves out.
pub(crate) const EXCLUDED: &str =
    "input declares HistoricalInformation; excluded from the history-only suite";

/// The suite's walk: which checks run, and their counts.
struct Suite<'h> {
    h: &'h mut Harness,
    counts: Counts,
    /// The input declares history: only [`HISTORY_CHECKS`] run.
    history: bool,
}

impl Suite<'_> {
    /// Run `check` as `name`, or skip it where the history-only suite
    /// excludes it.
    fn check(
        &mut self,
        name: &str,
        check: impl FnOnce(&mut Harness) -> Result<Option<String>, Error>,
    ) -> Result<(), Error> {
        if self.history && !HISTORY_CHECKS.contains(&name) {
            self.counts.skip(name, EXCLUDED);
            return Ok(());
        }
        let status = self.h.run_check(name, check)?;
        self.counts.add(status);
        Ok(())
    }

    /// A check whose operand is not configured: skipped for that reason,
    /// or for the history-only suite's where it excludes the check anyway.
    fn skip(&mut self, name: &str, why: &str) {
        if self.history && !HISTORY_CHECKS.contains(&name) {
            self.counts.skip(name, EXCLUDED);
        } else {
            self.counts.skip(name, why);
        }
    }
}

/// `require_seam`: the input is a dataset admitted for its antimeridian
/// data, so `geocode` must judge across it (`SEAM_DATASETS` in main.rs).
#[allow(clippy::too_many_lines, clippy::too_many_arguments)]
pub(crate) fn run(
    h: &mut Harness,
    pbf: &Path,
    direct_io: bool,
    bbox: Option<&pbfhogg_devkit::Bbox>,
    polygons: &[crate::extract_config::PolygonInput],
    osc: Option<&Path>,
    locations_base: Result<&Path, &str>,
    require_seam: bool,
) -> Result<Counts, Error> {
    let start = Instant::now();
    if let Some(bbox) = bbox {
        comparable_bbox(bbox)?;
    }
    let regions = bbox.is_some() || !polygons.is_empty();
    let history = crate::pbf_frames::header(pbf, crate::pbf_frames::Origin::Other)?
        .required
        .iter()
        .any(|f| f == checks::extract_history::HISTORY);
    if history {
        // Without a region both history checks would skip, and a suite that
        // ran nothing would end without a failure.
        if !regions {
            return Err(Error::Tool(format!(
                "{} declares HistoricalInformation, so verify all runs only {}, and those need \
                 a region: no --bbox, and the dataset configures neither a bbox nor a polygon",
                pbf.display(),
                HISTORY_CHECKS.join(" and ")
            )));
        }
        output::result(&format!(
            "input declares HistoricalInformation: history-only suite ({})",
            HISTORY_CHECKS.join(", ")
        ));
    }
    let mut s = Suite {
        h,
        counts: Counts::default(),
        history,
    };
    // First: every element comparison below rests on what it establishes.
    s.check("field-policies", |h| {
        checks::field_policies::run(h, pbf, direct_io)
    })?;
    s.check("sort", |h| checks::sort::run(h, pbf, direct_io))?;
    s.check("cat", |h| checks::cat::run(h, pbf, direct_io))?;
    s.check("cat --dedupe", |h| {
        checks::cat_dedupe::run(h, pbf, direct_io)
    })?;
    if regions {
        s.check("extract", |h| {
            checks::extract::run(h, pbf, bbox, polygons, direct_io)
        })?;
        s.check("multi-extract", |h| {
            checks::multi_extract::run(
                h,
                pbf,
                bbox,
                polygons,
                bbox.map_or(0, |_| crate::tunables::MULTI_EXTRACT_REGIONS),
                direct_io,
            )
        })?;
    } else {
        s.skip("extract", "no bbox or dataset polygon configured");
        s.skip("multi-extract", "no bbox or dataset polygon configured");
    }
    s.check("tags-filter", |h| {
        checks::tags_filter::run(h, pbf, direct_io)
    })?;
    s.check("inspect-tags", |h| {
        checks::inspect_tags::run(h, pbf, direct_io)
    })?;
    s.check("inspect", |h| checks::inspect::run(h, pbf, direct_io))?;
    s.check("digest", |h| checks::digest::run(h, pbf, direct_io))?;
    s.check("getid-removeid", |h| {
        checks::getid_removeid::run(h, pbf, direct_io)
    })?;
    s.check("getparents", |h| checks::getparents::run(h, pbf, direct_io))?;
    s.check("add-locations-to-ways", |h| {
        checks::add_locations::run(h, pbf, checks::add_locations::AltwMode::All, direct_io)
    })?;
    s.check("add-locations-to-ways --force", |h| {
        checks::add_locations_forced::run(h, pbf, direct_io)
    })?;
    s.check("geocode", |h| {
        checks::geocode::run(h, pbf, direct_io, require_seam)
    })?;
    s.check("geocode-seam", |h| checks::geocode::seam::run(h, direct_io))?;
    s.check("check-refs", |h| checks::check_refs::run(h, pbf))?;
    s.check("check-ids", |h| checks::check_ids::run(h, pbf, direct_io))?;
    s.check("repack", |h| checks::repack::run(h, pbf, direct_io))?;
    s.check("degrade", |h| checks::degrade::run(h, pbf, direct_io))?;
    // Text diff can build a missing strip alongside its indexed diffs.
    // Each OSC command reads the file through its own public invocation.
    // Reuse the completed plain apply where arguments agree. Apply -l,
    // merge and tags-filter establish distinct input and output semantics.
    if let Some(osc) = osc {
        s.check("apply-changes", |h| {
            checks::apply_changes::run(h, pbf, osc, direct_io, false)
        })?;
        s.check("diff", |h| checks::diff::run(h, pbf, osc, direct_io))?;
        s.check("diff --format osc", |h| {
            checks::derive_changes::run(h, pbf, osc, direct_io)
        })?;
    } else {
        s.skip("apply-changes", "no OSC configured");
        s.skip("diff", "no OSC configured");
        s.skip("diff --format osc", "no OSC configured");
    }
    match locations_base {
        Ok(base) => s.check("degrade -l", |h| {
            checks::degrade::run_locations(h, base, direct_io)
        })?,
        Err(why) => s.skip("degrade -l", why),
    }
    match locations_base {
        Ok(base) => s.check("digest -l", |h| {
            checks::digest::run_locations(h, base, direct_io)
        })?,
        Err(why) => s.skip("digest -l", why),
    }
    if let Some(osc) = osc {
        match locations_base {
            Ok(base) => s.check("apply-changes -l", |h| {
                checks::apply_changes::run(h, base, osc, direct_io, true)
            })?,
            Err(why) => s.skip("apply-changes -l", why),
        }
    } else {
        s.skip("apply-changes -l", "no OSC configured");
    }
    if let Some(osc) = osc {
        s.check("merge-changes", |h| {
            checks::merge_changes::run(h, &[osc.to_path_buf()])
        })?;
        s.check("tags-filter --input-kind osc", |h| {
            checks::tags_filter_osc::run(h, osc)
        })?;
    } else {
        s.skip("merge-changes", "no OSC configured");
        s.skip("tags-filter --input-kind osc", "no OSC configured");
    }
    s.check("hidden-changes", |h| {
        checks::hidden_changes::run(h, direct_io)
    })?;
    s.check("time-filter", |h| {
        checks::time_filter::run(h, pbf, osc, direct_io)
    })?;
    s.check("renumber", |h| {
        checks::renumber::run(h, pbf, "input", None, true, direct_io)
    })?;
    output::result(&banner(&s.counts, start.elapsed()));
    Ok(s.counts)
}

fn banner(counts: &Counts, took: std::time::Duration) -> String {
    format!(
        "all done in {}: {} passed, {} failed, {} environment, {} skipped out of {}",
        output::duration(took),
        counts.passed,
        counts.failed,
        counts.environment,
        counts.skipped,
        counts.passed + counts.failed + counts.environment + counts.skipped
    )
}

#[cfg(test)]
mod tests {
    #[test]
    fn complete_suite_accounts_for_skips() {
        let counts = super::Counts {
            passed: 11,
            skipped: 9,
            ..Default::default()
        };
        let line = super::banner(&counts, std::time::Duration::ZERO);
        assert!(
            line.ends_with("11 passed, 0 failed, 0 environment, 9 skipped out of 20"),
            "{line}"
        );
    }
}
