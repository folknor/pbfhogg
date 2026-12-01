//! Verify: multi-extract - compare single-pass multi-extract against
//! N sequential single-region extracts, for every strategy.
//!
//! Generates N adjacent longitude strips from the dataset bbox (neighbours
//! share an inclusive edge, so a node on it belongs to both), and for each
//! strategy (simple, complete-ways, smart) runs `pbfhogg extract --config
//! <json>` with that strategy (single-pass), then one `pbfhogg extract` per
//! region with the same strategy (the sequential reference). Per region, the
//! multi output must hold the same elements as its sequential extract, record
//! for record as osmium decodes both (`crate::opl_compare`, metadata included,
//! headers left out). The reference is pbfhogg's own sequential extract, so
//! this is single-pass/sequential parity: an extraction bug both paths share
//! passes, and `verify extract` is what holds extraction to osmium.
//!
//! Simple takes its own single pass; complete-ways and smart take the shared
//! dependency engine (region masks per kind). The sequential single-region
//! extract runs a different engine (one ID set per kind), so for those two
//! strategies the reference is an independent implementation of the same
//! selection.
//!
//! Two configs per strategy. The first holds the strips alone. When the
//! dataset configures polygons, a second holds the strips and then every
//! polygon, as `polygon_file` entries naming the file by its absolute path:
//! pbfhogg's single pass takes another route once any region is a polygon (an
//! all-bbox config may copy node blobs raw), so the mixed config re-checks the
//! strips too. Both compare against the same sequential extracts, one per
//! region. With zero strips, the only config contains the dataset polygons.
//!
//! Input order. With `Sort.Type_then_ID` among the input header's optional
//! features, each multi output must be in strict order. Without it (an
//! unsorted snapshot) pbfhogg still takes its single pass, writing each
//! region in the input's file order as the sequential extract does; every
//! multi and sequential output must then not claim the flag (an extract
//! keeps its input's order claim), each multi output must hold the same
//! bytes as its sequential extract (which judges file order, which no
//! sorted comparison can), and each is also compared through an
//! osmium-sorted copy whose strict order proves it repeats no ID.
//!
//! A header claiming `Sort.Type_then_ID` over content osmium reads out of
//! order is refused before any run, as by the extract check
//! (`extract_history::probe`): the comparisons below take the claim as true.
//!
//! Input repeating IDs. An input that declares `HistoricalInformation`, or
//! one osmium reads repeated IDs in (the extract check's history-route test,
//! `extract_history::probe`: the input itself when osmium reads it as
//! ordered, else its osmium-sorted copy), has every record of a
//! selected ID written, so no output is held to strict order. Each multi
//! output is instead compared with its sequential extract as written, record
//! for record and in sequence (metadata included), and file order follows
//! from that, so no bytes are compared. On sort-claiming input the multi
//! output's kind then ID must never descend, judged over the records the
//! sequence walk paired (established on a pass, or by a descent; otherwise
//! not reported); without the claim neither output may claim it. On
//! declared history both outputs must keep declaring it.
//!
//! Route. Each config run's stderr must carry the single-pass banner naming
//! the run's strategy, on sorted and unsorted input alike; pbfhogg has no
//! per-region fallback. Which simple single-pass route ran (kind by kind on
//! sorted input, file order on unsorted; the all-bbox or the polygon
//! classifier) has no diagnostic and is not confirmed.
//!
//! The strips are adjacent, and polygons overlap them only where the dataset's
//! polygons happen to; identical regions with distinct outputs and a
//! deliberately empty region are never constructed (an element can still
//! fall in several regions, and a region can still come out empty). osmium's
//! extract membership is not consulted (osmium only decodes the compared
//! files and, on unsorted input, sorts the comparison copies); `verify
//! extract` holds membership to osmium.

use std::collections::HashMap;
use std::path::{Path, PathBuf};

use crate::argv::PbfArgv;
use crate::checks::sort as verify_sort;
use crate::error::Error;
use crate::extract_config::PolygonInput;
use crate::extract_config::{ExtractStrategy, NamedRegion, PbfhoggCommand};
use crate::harness::{Harness, Role, Verdict};
use crate::opl_compare::{self, Policy};
use crate::pbf_frames::{Origin, SORT_TYPE_THEN_ID};
use crate::run::Source;
use pbfhogg_devkit::Bbox;

/// The claim a passing multi-extract check's summary line carries.
fn claim(input_sorted: bool, strips: usize, polygons: &[PolygonInput]) -> String {
    let configs = configs(strips, polygons);
    if input_sorted {
        format!(
            "for each of the simple, complete-ways and smart strategies, the config runs report \
             that strategy's single pass, and per region the multi-extract output is in strict \
             order and element-content identical, as osmium decodes both, to a sequential \
             pbfhogg extract of the same strategy, {configs}; osmium's extract membership is not \
             consulted"
        )
    } else {
        format!(
            "on unsorted input, for each of the simple, complete-ways and smart strategies, the \
             config runs report that strategy's single pass, and per region neither output \
             claims {SORT_TYPE_THEN_ID}, the multi output holds the same bytes as a sequential \
             pbfhogg extract of the same strategy, and through an osmium-sorted copy it repeats \
             no ID and is element-content identical, as osmium decodes both, to that extract, \
             {configs}; osmium's extract membership is not consulted"
        )
    }
}

/// The configs a claim names.
fn configs(strips: usize, polygons: &[PolygonInput]) -> String {
    if strips == 0 {
        let names: Vec<&str> = polygons.iter().map(|p| p.name.as_str()).collect();
        format!("for a polygon-only config of {}", names.join(", "))
    } else if polygons.is_empty() {
        "for an all-strip config; no dataset polygon is configured, so no mixed strip and polygon \
         config is run"
            .to_owned()
    } else {
        let names: Vec<&str> = polygons.iter().map(|p| p.name.as_str()).collect();
        format!(
            "for an all-strip config and a config of the strips and polygons {}",
            names.join(", ")
        )
    }
}

/// One region's sequential extract as compared: the output itself on sorted
/// input or input repeating IDs, its osmium-sorted copy otherwise.
struct Sequential {
    /// The extract as written, for the byte comparison on unsorted input.
    output: PathBuf,
    compared: PathBuf,
    retained: Option<Source>,
}

/// Cross-validate single-pass multi-extract against sequential extracts.
pub fn run(
    harness: &mut Harness,
    pbf: &Path,
    bbox: Option<&Bbox>,
    polygons: &[PolygonInput],
    regions: usize,
    direct_io: bool,
) -> Result<Option<String>, Error> {
    let strips = if regions == 0 {
        if polygons.is_empty() {
            return Err(Error::tool("--regions 0 requires a dataset polygon"));
        }
        Vec::new()
    } else {
        let bbox = bbox.ok_or_else(|| {
            Error::tool("multi-extract needs a bbox for strips; use --regions 0 for polygons alone")
        })?;
        crate::extract_config::strips(bbox, regions)?
    };
    let all = crate::extract_config::multi_extract_regions(&strips, polygons);
    let outdir = harness.subdir("multi-extract")?;

    harness.msg(&format!(
        "=== verify multi-extract ({regions} strips, {} polygons) ===",
        polygons.len()
    ));

    // --- Input order: the header claim the single pass needs ---
    let header = crate::verify_input_order::input_header(harness, pbf, &outdir)?;
    let input_sorted = header.optional_sorted();
    // Input repeating IDs, chosen as the extract check's history route
    // chooses it: declared history, or repeats osmium reads.
    let probe = super::extract_history::probe(harness, pbf, &header, &outdir)?;
    let history = probe.repeats.then_some(probe.declared);
    if history.is_some() {
        harness.msg(
            "  input repeats IDs: outputs are compared with their sequential extracts record for \
             record, in sequence",
        );
    } else if !input_sorted {
        harness.msg(&format!(
            "  input header does not declare {SORT_TYPE_THEN_ID} as an optional feature: \
             outputs are compared by bytes and through osmium-sorted copies"
        ));
    }
    let unindexed =
        crate::pbf_frames::framing(pbf, Origin::Other)? == crate::pbf_frames::Framing::Unindexed;
    let mut claim = match history {
        Some(declared) => history_claim(input_sorted, declared, strips.len(), polygons),
        None => claim(input_sorted, strips.len(), polygons),
    };
    if unindexed {
        claim.push_str("; complete-ways and smart run with --force on unindexed input");
    }

    for strategy in ExtractStrategy::all() {
        let dir = outdir.join(strategy.name());
        std::fs::create_dir_all(&dir)?;
        let run = StrategyRun {
            pbf,
            strips: strips.len(),
            all: &all,
            polygons: !polygons.is_empty(),
            strategy: *strategy,
            input_sorted,
            history,
            unindexed,
            direct_io,
            outdir: &dir,
        };
        run.run(harness)?;
    }

    Ok(Some(claim))
}

/// One strategy's share of the check.
struct StrategyRun<'a> {
    pbf: &'a Path,
    /// How many of `all`'s leading regions are the strips.
    strips: usize,
    all: &'a [NamedRegion],
    /// Whether the dataset configures polygons, so a mixed config runs.
    polygons: bool,
    strategy: ExtractStrategy,
    input_sorted: bool,
    /// `Some` when the input repeats IDs, holding whether its header
    /// declares history.
    history: Option<bool>,
    unindexed: bool,
    direct_io: bool,
    outdir: &'a Path,
}

impl StrategyRun<'_> {
    /// Its sequential extracts, then each config's single pass against them,
    /// recorded into the harness.
    fn run(&self, harness: &mut Harness) -> Result<(), Error> {
        opl_compare::with_sequential_decodings(harness, |h| self.compare_configs(h))
    }

    #[allow(clippy::too_many_lines)]
    fn compare_configs(&self, harness: &mut Harness) -> Result<(), Error> {
        let (pbf, strategy, input_sorted, outdir) =
            (self.pbf, self.strategy, self.input_sorted, self.outdir);
        let name = strategy.name();
        harness.msg(&format!("  --- strategy {name} ---"));

        // --- Sequential single-region extracts, one per region ---
        // These are the reference each region is diffed against, so they run
        // buffered: under `direct_io` an O_DIRECT fault shared by both extract
        // paths would otherwise sit on both sides of the diff and pass. The
        // single-region extract's own O_DIRECT path is held to osmium by
        // `verify extract`.
        let seq_dir = outdir.join("sequential");
        std::fs::create_dir_all(&seq_dir)?;
        harness.msg(&format!("  running sequential {name} extracts..."));
        let mut sequential: HashMap<String, Sequential> = HashMap::new();
        for (index, named) in self.all.iter().enumerate() {
            let seq_out = seq_dir.join(named.output_name());
            let command = PbfhoggCommand::Extract {
                strategy,
                unindexed: self.unindexed,
            };
            let seq_args = command.extract_args_for(pbf, &named.region, &seq_out)?;
            let captured = harness.pbfhogg_discard(seq_args)?;
            harness.require_success(
                &captured,
                &format!("pbfhogg extract --{name} {}", named.stem),
            )?;
            let label = format!("sequential {name} extract {}", named.stem);
            harness.judge_way_locations(
                &label,
                &[pbf],
                &seq_out,
                &captured,
                crate::harness::WayLocations::Kept,
            )?;
            let compared = if input_sorted || self.history.is_some() {
                if !input_sorted {
                    record_no_sort_claim(harness, &label, &seq_out)?;
                }
                if self.history == Some(true) {
                    record_keeps_history(harness, &label, &seq_out)?;
                }
                seq_out.clone()
            } else {
                record_no_sort_claim(harness, &label, &seq_out)?;
                sorted_copy(harness, &seq_out)?
            };
            let keyed_unsorted = !input_sorted && self.history.is_none();
            let retained = if keyed_unsorted || (self.polygons && index < self.strips) {
                Some(opl_compare::retain_sequential(harness, &compared)?)
            } else {
                None
            };
            if keyed_unsorted {
                // Record this verdict before either config runs. Read under
                // the copy's comparison policy so its later merges can reuse
                // this decoding. If its header is unreadable, keep the order
                // scan's original policy and let the later comparison judge it.
                let seq_side = (compared.as_path(), Origin::Other);
                let policy = crate::pbf_frames::header(seq_side.0, seq_side.1).map_or(
                    Policy::CONTENT,
                    |header| Policy {
                        metadata: true,
                        locations: header.optional_feature("LocationsOnWays"),
                    },
                );
                let unique = harness.check_sorted_as(&label, seq_side, policy)?;
                harness.record(&format!("{label} output repeats an ID"), unique);
            }
            sequential.insert(
                named.stem.clone(),
                Sequential {
                    output: seq_out,
                    compared,
                    retained,
                },
            );
        }

        // --- Each config: single pass, then every region against its sequential ---
        let mut passes: Vec<(&str, &[NamedRegion])> = Vec::new();
        if self.strips == 0 {
            passes.push(("polygons", self.all));
        } else {
            passes.push(("multi", &self.all[..self.strips]));
        }
        if self.strips > 0 && self.polygons {
            passes.push(("mixed", self.all));
        }
        for (pass, pass_regions) in passes {
            let label_prefix = if pass == "multi" {
                format!("multi-extract {name}")
            } else {
                format!("multi-extract {name} {pass}")
            };
            let multi_dir = outdir.join(pass);
            std::fs::create_dir_all(&multi_dir)?;
            let config = crate::extract_config::multi_extract_config(&multi_dir, pass_regions)?;
            let config_path = if pass == "multi" {
                crate::extract_config::multi_extract_config_path(outdir)
            } else {
                outdir.join(format!("{pass}-extract-config.json"))
            };
            std::fs::write(&config_path, config.json.as_bytes())?;

            harness.msg(&format!("  running single-pass {label_prefix}..."));
            let mut multi_args = PbfArgv::new("extract")
                .input(pbf)
                .extract_config(&config_path, config)
                .arg_if(strategy.needs_force(self.unindexed), "--force");
            if let Some(flag) = strategy.flag() {
                multi_args = multi_args.arg(flag);
            }
            // The config declares every output, so the argv supplies private staging.
            let captured =
                harness.pbfhogg_discard(multi_args.arg_if(self.direct_io, "--direct-io"))?;
            harness.require_success(&captured, &format!("pbfhogg {label_prefix}"))?;

            // A run of one extract per region would equal the sequential
            // reference by construction, so parity alone cannot show the
            // single pass ran: the route is judged from the run's own
            // diagnostics.
            let single = single_pass_reported(&captured.stderr_text(), strategy);
            harness.msg(&format!(
                "  {label_prefix}: single-pass banner {} {}",
                if single { "reported" } else { "missing" },
                if single { "PASS" } else { "FAIL" }
            ));
            harness.record(
                &format!("{label_prefix} did not report the {name} single pass"),
                Verdict::from_pass(single),
            );

            // Counts alone let a region with substituted IDs or changed content
            // pass, so each region is diffed against its sequential extract; the
            // counts are printed as context. The diff refuses a side out of
            // strict order, so the multi output's order, a verdict of its own,
            // is judged from the diff's own decoding.
            harness.msg(&format!("  comparing {label_prefix} regions..."));
            let last_pass = pass == "mixed" || !self.polygons;
            for named in pass_regions {
                let multi_pbf = multi_dir.join(named.output_name());
                let label = format!("{label_prefix} {}", named.stem);
                // One invocation writes every region: each region is held to
                // keeping the declaration, with no loss warning for it.
                harness.judge_way_locations(
                    &label,
                    &[pbf],
                    &multi_pbf,
                    &captured,
                    crate::harness::WayLocations::Kept,
                )?;
                let seq = sequential.get(&named.stem).ok_or_else(|| {
                    Error::Tool(format!("no sequential extract for {}", named.stem))
                })?;
                if let Some(declared) = self.history {
                    let same = self.compare_history(harness, &label, &multi_pbf, seq, declared)?;
                    if last_pass
                        && same
                        && let Some(source) = &seq.retained
                    {
                        opl_compare::retire_sequential(harness, source)?;
                    }
                    continue;
                }
                let (compared, order) = if input_sorted {
                    (multi_pbf.clone(), format!("{label} output order"))
                } else {
                    record_no_sort_claim(harness, &label, &multi_pbf)?;
                    // File order is the input's on unsorted input, which the
                    // sorted copies below cannot judge: the bytes must match.
                    let same = crate::checks::degrade::same_bytes(&multi_pbf, &seq.output)?;
                    harness.msg(&format!(
                        "  {label}: same bytes as sequential {}",
                        if same { "PASS" } else { "FAIL" }
                    ));
                    harness.record(
                        &format!("{label} output bytes differ from the sequential extract"),
                        Verdict::from_pass(same),
                    );
                    (
                        sorted_copy(harness, &multi_pbf)?,
                        format!("{label} output repeats an ID"),
                    )
                };
                // Both sides are pbfhogg's outputs on sorted input, osmium's
                // sorted copies of them otherwise.
                let origin = if input_sorted {
                    Origin::Pbfhogg
                } else {
                    Origin::Other
                };
                let policy = Policy::between((&compared, origin), (&seq.compared, origin))?;
                // The sequential side is read again by the mixed pass. On
                // unsorted input the passes' sorted copies share one name and
                // can be one cached inode, so before the last pass the multi
                // side may be read again too.
                let multi_use = if input_sorted || last_pass {
                    opl_compare::Use::Last
                } else {
                    opl_compare::Use::Shared
                };
                let (same, [counts, _]) = harness.same_elements_judged(
                    (
                        (&compared, origin),
                        Role::Judged {
                            label: &label,
                            record: &order,
                        },
                    ),
                    ((&seq.compared, origin), Role::Required),
                    &crate::harness::listing_beside(&compared),
                    (policy, [multi_use, opl_compare::Use::Shared]),
                )?;
                harness.record(
                    &format!("{label} element content differs from the sequential extract"),
                    same,
                );
                let outcome = if same.is_pass() { "PASS" } else { "FAIL" };
                harness.msg(&format!(
                    "  {label}: same elements as sequential {outcome} ({} nodes, {} ways, {} \
                     relations)",
                    counts.nodes, counts.ways, counts.relations
                ));
                if last_pass
                    && same.is_pass()
                    && let Some(source) = &seq.retained
                {
                    opl_compare::retire_sequential(harness, source)?;
                }
            }
        }
        Ok(())
    }

    /// One region on input repeating IDs: the multi output against its
    /// sequential extract record for record, in sequence, metadata included
    /// ([`opl_compare::compare_sequence_paired`]); neither side is held to
    /// strict order, since every record of a repeated ID is written. Returns
    /// whether the sequences are equal.
    fn compare_history(
        &self,
        harness: &mut Harness,
        label: &str,
        multi_pbf: &Path,
        seq: &Sequential,
        declared: bool,
    ) -> Result<bool, Error> {
        if !self.input_sorted {
            // The sequence comparison judges file order, so the bytes are
            // not compared: blob cuts may differ between the engines.
            record_no_sort_claim(harness, label, multi_pbf)?;
        }
        if declared {
            record_keeps_history(harness, label, multi_pbf)?;
        }
        let first = (multi_pbf, Origin::Pbfhogg);
        let second = (seq.output.as_path(), Origin::Pbfhogg);
        let policy = Policy::between(first, second)?;
        let mut order = PairedOrder::default();
        let merged = opl_compare::compare_sequence_paired(
            harness,
            first,
            second,
            &crate::harness::listing_beside(multi_pbf),
            policy,
            |_| {},
            |pair| order.observe((pair.kind, pair.id)),
        )?;
        let same = merged.identical();
        harness.record(
            &format!("{label} element content differs from the sequential extract"),
            Verdict::from_pass(same),
        );
        harness.msg(&format!(
            "  {label}: same record sequence as sequential {} ({} same, {} differ, {} only in \
             multi, {} only in sequential)",
            if same { "PASS" } else { "FAIL" },
            merged.same,
            merged.differs,
            merged.first_only,
            merged.second_only
        ));
        if self.input_sorted {
            match order.verdict(same) {
                Some(ordered) => {
                    harness.msg(&format!(
                        "  {label}: kind then ID never descending {}",
                        if ordered { "PASS" } else { "FAIL" }
                    ));
                    harness.record(
                        &format!("{label} output order"),
                        Verdict::from_pass(ordered),
                    );
                }
                None => harness.msg(&format!(
                    "  {label}: order not established, the sequences differ"
                )),
            }
        }
        Ok(same)
    }
}

/// Order over the records a sequence walk paired. Each pair consumes one
/// record of each side, so the paired keys are a subsequence of both
/// streams: a descent among them is a descent in both. When the sequences
/// are equal every record is paired, so no descent means both streams keep
/// kind then ID never descending. When they differ and no paired key
/// descends, unpaired records may still descend, and order is undetermined.
#[derive(Default)]
struct PairedOrder {
    last: Option<(usize, bool, u64)>,
    descends: bool,
}

impl PairedOrder {
    fn observe(&mut self, key: (usize, i64)) {
        let rank = opl_compare::rank(key);
        if self.last.is_some_and(|last| rank < last) {
            self.descends = true;
        }
        self.last = Some(rank);
    }

    /// `Some(ordered)` where the walk establishes it, given whether the
    /// sequences were equal.
    fn verdict(&self, same: bool) -> Option<bool> {
        if self.descends {
            Some(false)
        } else {
            same.then_some(true)
        }
    }
}

/// The claim a passing check carries on input repeating IDs.
fn history_claim(
    input_sorted: bool,
    declared: bool,
    strips: usize,
    polygons: &[PolygonInput],
) -> String {
    let configs = configs(strips, polygons);
    let mut text = String::from(
        "on input repeating IDs, for each of the simple, complete-ways and smart strategies, the \
         config runs report that strategy's single pass, and per region the multi-extract output \
         holds the same records in the same sequence, as osmium decodes both, as a sequential \
         pbfhogg extract of the same strategy",
    );
    if input_sorted {
        text.push_str(", with kind then ID never descending");
    } else {
        text.push_str(&format!(", and neither output claims {SORT_TYPE_THEN_ID}"));
    }
    if declared {
        text.push_str(&format!(
            ", and both outputs declare {}",
            super::extract_history::HISTORY
        ));
    }
    text.push_str(&format!(
        ", {configs}; osmium's extract membership is not consulted"
    ));
    text
}

/// On declared history input, `output` must keep declaring it.
fn record_keeps_history(harness: &mut Harness, label: &str, output: &Path) -> Result<(), Error> {
    let history = super::extract_history::HISTORY;
    let keeps = crate::pbf_frames::header(output, Origin::Pbfhogg)?
        .required
        .iter()
        .any(|f| f == history);
    harness.msg(&format!(
        "  {label}: output declares {history} {}",
        if keeps { "PASS" } else { "FAIL" }
    ));
    harness.record(
        &format!("{label} output drops {history}"),
        Verdict::from_pass(keeps),
    );
    Ok(())
}

/// Whether a config run's stderr carries the single-pass banner naming the
/// run's strategy. Requiring positive evidence makes a reworded diagnostic
/// fail rather than pass.
fn single_pass_reported(stderr: &str, strategy: ExtractStrategy) -> bool {
    // The banner names the strategy by its stats name, which is osmium's.
    let tail = format!(" regions, {} strategy", strategy.osmium_name());
    stderr.lines().any(|l| {
        l.strip_prefix("[multi-extract] single-pass: ")
            .and_then(|rest| rest.strip_suffix(tail.as_str()))
            .is_some_and(|n| !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit()))
    })
}

/// On unsorted input, `output` must not claim the sort flag.
fn record_no_sort_claim(harness: &mut Harness, label: &str, output: &Path) -> Result<(), Error> {
    let claims = harness.has_sort_flag(output, Origin::Pbfhogg)?;
    harness.msg(&format!(
        "  {label}: header {} {SORT_TYPE_THEN_ID} on unsorted input {}",
        if claims { "claims" } else { "does not claim" },
        if claims { "FAIL" } else { "PASS" }
    ));
    harness.record(
        &format!("{label} output claims {SORT_TYPE_THEN_ID} on unsorted input"),
        Verdict::from_pass(!claims),
    );
    Ok(())
}

/// An osmium-sorted copy of `output`, beside it.
fn sorted_copy(harness: &mut Harness, output: &Path) -> Result<PathBuf, Error> {
    let stem = output
        .file_name()
        .and_then(|n| n.to_str())
        .and_then(|n| n.strip_suffix(".osm.pbf"))
        .ok_or_else(|| Error::Tool(format!("unexpected output name {}", output.display())))?;
    let copy = output.with_file_name(format!("{stem}.sorted.osm.pbf"));
    verify_sort::osmium_sort(
        harness,
        (output, Origin::Pbfhogg),
        &copy,
        &output.with_file_name(format!("{stem}.sorted.stdout")),
    )?;
    Ok(copy)
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]
    use super::*;

    #[test]
    fn the_region_merge_reports_order_before_raising_the_strict_cursor_error() {
        let scratch = pbfhogg_test_scratch::scratch();
        let multi = scratch.path().join("multi.opl");
        let sequential = scratch.path().join("sequential.opl");
        let listing = scratch.path().join("region.diff.txt");
        std::fs::write(&multi, "n1 Tname=other\nn3 T\nn2 T\nn4 T\n").unwrap();
        std::fs::write(&sequential, "n1 T\nn3 T\nn4 T\n").unwrap();

        let (walked, _) = opl_compare::merge_judged(&multi, &sequential, &listing, |_| {}).unwrap();
        let [multi_order, seq_order] = walked.scans;
        assert_eq!(
            multi_order.unwrap(),
            opl_compare::Scan {
                ordered: false,
                counts: [4, 0, 0],
            }
        );
        assert!(seq_order.unwrap().ordered);
        let Err(Error::Failed(error)) = walked.merged else {
            panic!("a step-down must fail the strict merge");
        };
        assert_eq!(
            error,
            format!(
                "OPL {} line 3: an object at or below the previous one: the stream is not in \
                 strict kind and ID order",
                multi.display()
            )
        );
        assert_eq!(
            std::fs::read_to_string(listing).unwrap(),
            "-n1 Tname=other\n+n1 T\n"
        );
    }

    #[test]
    fn the_claim_names_the_configs_and_what_unsorted_input_leaves_out() {
        let sorted = claim(true, 2, &[]);
        assert!(sorted.contains("no mixed strip and polygon config is run"));
        assert!(sorted.starts_with("for each of the simple, complete-ways and smart strategies"));
        let polygon = PolygonInput {
            name: "city".into(),
            path: PathBuf::from("/d/city.geojson"),
        };
        let mixed = claim(false, 2, &[polygon]);
        assert!(mixed.contains("strips and polygons city"));
        assert!(mixed.starts_with("on unsorted input"));
        assert!(mixed.contains("holds the same bytes"));
    }

    #[test]
    fn paired_order_is_claimed_only_where_the_walk_establishes_it() {
        let walk = |keys: &[(usize, i64)]| {
            let mut order = PairedOrder::default();
            for &key in keys {
                order.observe(key);
            }
            order
        };
        // Repeated IDs never descend.
        let repeats = walk(&[(0, 1), (0, 1), (0, 2), (1, 1), (1, 1)]);
        assert_eq!(repeats.verdict(true), Some(true));
        // Differing sequences with no paired descent: undetermined.
        assert_eq!(repeats.verdict(false), None);
        // A paired descent is a descent in both streams.
        let descent = walk(&[(0, 3), (0, 2)]);
        assert_eq!(descent.verdict(true), Some(false));
        assert_eq!(descent.verdict(false), Some(false));
        assert_eq!(walk(&[(1, 1), (0, 9)]).verdict(true), Some(false));
    }

    #[test]
    fn the_history_claim_names_its_order_and_header_judgments() {
        let sorted = history_claim(true, true, 2, &[]);
        assert!(sorted.starts_with("on input repeating IDs"));
        assert!(sorted.contains("never descending"));
        assert!(sorted.contains("both outputs declare HistoricalInformation"));
        assert!(sorted.contains("no mixed strip and polygon config is run"));
        let unsorted = history_claim(false, false, 2, &[]);
        assert!(unsorted.contains("neither output claims"));
        assert!(!unsorted.contains("never descending"));
        assert!(!unsorted.contains("HistoricalInformation"));
    }

    #[test]
    fn the_route_needs_the_banner_line() {
        let simple = ExtractStrategy::Simple;
        let single = "[multi-extract] single-pass: 5 regions, simple strategy\n";
        assert!(single_pass_reported(single, simple));
        assert!(!single_pass_reported("", simple));
        assert!(!single_pass_reported(
            "[1/5] Extracting to a.osm.pbf\n",
            simple
        ));
        assert!(!single_pass_reported(
            "[multi-extract] single-pass:  regions, simple strategy\n",
            simple
        ));
    }

    #[test]
    fn the_route_banner_must_name_the_runs_strategy() {
        let simple = "[multi-extract] single-pass: 5 regions, simple strategy\n";
        let complete = "[multi-extract] single-pass: 3 regions, complete_ways strategy\n";
        let smart = "[multi-extract] single-pass: 3 regions, smart strategy\n";
        assert!(!single_pass_reported(simple, ExtractStrategy::Smart));
        assert!(single_pass_reported(complete, ExtractStrategy::Complete));
        assert!(single_pass_reported(smart, ExtractStrategy::Smart));
        assert!(!single_pass_reported(smart, ExtractStrategy::Complete));
    }
}
