//! Verify: extract on input that repeats object IDs - a history file, or
//! any file holding more than one record of an ID ([`probe`] decides, for
//! both extract checks). Only input osmium reads in type-then-ID order is
//! compared here; repeating input in any other order is refused.
//!
//! osmium's non-history strategies refuse a repeated ID, and pbfhogg's
//! contract on such input (its DEVIATIONS.md, "extract: per-strategy
//! membership against osmium", paragraph "Repeated way IDs") is that
//! complete-ways and smart write every record of a selected ID and select
//! the nodes every record of a matched way ID references. Three things are
//! judged instead of the strict per-ID comparison of [`super::extract`]:
//!
//! - **complete-ways** against `osmium extract -H -s complete_ways`, record
//!   for record ([`crate::opl_compare::compare_sequence`], metadata on, so
//!   version, visibility and order are compared too). osmium's history
//!   strategy unions a way's refs only over a run of adjacent records of
//!   its ID, which is every record exactly when the objects are in
//!   type-then-ID order; an input osmium does not read as ordered is
//!   refused before any run.
//! - **smart**, which osmium refuses on history, against a verifier-owned
//!   model of smart's membership, materialized by `osmium getid -H` over the
//!   input, record for record. The model ([`Model::select`]) is computed
//!   from osmium's decoding of the input and osmium's own location test:
//!   the spatial set is the node IDs of `osmium extract -H -s complete_ways`
//!   run on a nodes-only copy of the input. Its complete-ways selection is
//!   certified against osmium's complete-ways output before the smart
//!   comparison is made; a disagreement is the verifier's error.
//! - **simple** is not run: osmium has no history simple, and no model of
//!   simple's per-blob node rule is kept here.
//!
//! The dataset's regions rarely put a repeated way across their edge, so a
//! probe region is derived from the input as well: a box one
//! decimicrodegree either side of a node that one record of a repeated way
//! references and another record of it does not. Every region reports its
//! witness, the nodes the every-record rule selects that the earlier
//! per-record rule did not ([`Selection::witness`]), counted only where
//! osmium wrote them; a region with none says the rule was not exercised.
//!
//! Sign domain as in [`super::extract`]: an input holding a negative ID,
//! way ref or relation member is refused before any run.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};

use crate::error::Error;
use crate::extract_config::{ExtractStrategy, PbfhoggCommand, PolygonInput, Region};
use crate::harness::Harness;
use crate::opl_compare::{self, Policy};
use crate::osc::OscKind;
use crate::pbf_frames::Origin;
use crate::reference::ToolRun;
use crate::verify_fileinfo::FileInfo;
use crate::verify_opl::{self, Order};
use pbfhogg_devkit::Bbox;

/// The header feature a history file declares.
pub(crate) const HISTORY: &str = "HistoricalInformation";

/// How many repeated-way candidates the probe search tries.
const PROBE_CANDIDATES: usize = 32;

/// The claim a passing check carries, before its regions.
const CLAIM: &str = "on input repeating IDs: complete_ways record for record as osmium -H \
                     complete_ways; smart record for record as the verifier's model of smart \
                     materialized by osmium getid -H; simple not judged (osmium has no history \
                     simple)";

/// What the extract check hands this route.
pub(crate) struct Input<'a> {
    pub pbf: &'a Path,
    /// osmium's reading of the input itself.
    pub info: FileInfo,
    pub declared: bool,
    pub bbox: Option<&'a Bbox>,
    pub polygons: &'a [PolygonInput],
    pub unindexed: bool,
    pub direct_io: bool,
    pub outdir: PathBuf,
}

/// What the extract and multi-extract checks know about their input before
/// any run: its header's two claims, osmium's reading of the input itself,
/// and, where that reading cannot say whether IDs repeat, an osmium-sorted
/// copy that can.
pub(crate) struct InputReading {
    /// The header requires `HistoricalInformation`.
    pub declared: bool,
    /// osmium fileinfo of the input as it is; ordered wherever the header
    /// claims `Sort.Type_then_ID` (a false claim is refused by [`probe`]).
    pub original: FileInfo,
    /// The osmium-sorted copy of the input, when [`probe`] needed one. A
    /// check that reads the copy takes this one: making it again would
    /// publish a second reference to the same destination.
    pub copy: Option<PathBuf>,
    /// Whether the input takes the repeated-ID route.
    pub repeats: bool,
}

/// Whether the input takes the repeated-ID route: its header declares
/// history, or osmium reads an ID repeated in it (in the input itself when
/// that is ordered, else in its sorted copy).
pub(crate) fn applies(declared: bool, info: &FileInfo) -> bool {
    declared || info.multiple_versions == Some(true)
}

/// Read the input once for both extract checks.
///
/// - osmium fileinfo of the input itself, whatever its header claims. Its
///   ID ranges also serve the sign domain: sorting keeps every ID.
/// - A header claiming `Sort.Type_then_ID` over content osmium reads out of
///   order is refused before any run. pbfhogg branches on the claim, so its
///   outputs keep the input's disorder where the comparisons assume order:
///   osmium's extract stops at its own order check, and a multi-extract
///   order verdict would charge pbfhogg with the input's disorder. Neither
///   check can judge such input.
/// - osmium says whether IDs repeat only on an ordered file. On input it
///   reads out of order that declares no history, one osmium-sorted copy is
///   made and read instead; a repeat in the input is adjacent there. A copy
///   osmium does not read as ordered is the verifier's error.
pub(crate) fn probe(
    harness: &mut Harness,
    pbf: &Path,
    header: &crate::pbf_frames::Header,
    outdir: &Path,
) -> Result<InputReading, Error> {
    let declared = header.required.iter().any(|f| f == HISTORY);
    let sorted_claim = header.optional_sorted();
    let original = crate::verify_fileinfo::fileinfo(
        harness,
        (pbf, Origin::Other),
        &outdir.join("input.fileinfo.txt"),
    )?;
    if sorted_claim && !original.ordered {
        return Err(Error::Tool(format!(
            "{} claims {} but osmium reads its objects out of type-then-ID order; pbfhogg \
             branches on the claim, so extract cannot be compared on it",
            pbf.display(),
            crate::pbf_frames::SORT_TYPE_THEN_ID
        )));
    }
    let mut copy = None;
    let repeats = if declared || original.ordered {
        applies(declared, &original)
    } else {
        let (sorted, info) = sorted_copy(harness, pbf, outdir)?;
        copy = Some(sorted);
        applies(false, &info)
    };
    Ok(InputReading {
        declared,
        original,
        copy,
        repeats,
    })
}

/// The osmium-sorted copy of `pbf` the extract checks read, with osmium's
/// reading of it. Made once per check: [`probe`] makes it where it must
/// read repeats there, and extract's standard route where it was not made
/// yet. A copy osmium does not read as ordered is the verifier's error.
pub(crate) fn sorted_copy(
    harness: &mut Harness,
    pbf: &Path,
    outdir: &Path,
) -> Result<(PathBuf, FileInfo), Error> {
    let sorted = crate::verify_input_order::osmium_sorted_copy(harness, pbf, outdir)?;
    let info = crate::verify_fileinfo::fileinfo(
        harness,
        (sorted.as_path(), Origin::Other),
        &outdir.join("input-sorted.fileinfo.txt"),
    )?;
    if !info.ordered {
        return Err(Error::Tool(format!(
            "osmium sort wrote {}, which osmium fileinfo reads out of order",
            sorted.display()
        )));
    }
    Ok((sorted, info))
}

/// The history comparison on every region and the probe.
pub(crate) fn run(harness: &mut Harness, input: &Input<'_>) -> Result<Option<String>, Error> {
    // pbfhogg keeps such input's record order and osmium's history extract
    // needs it sorted; a sorted copy is no stand-in, since osmium's sort
    // orders the records of one ID by version and timestamp, not as stored.
    if !input.info.ordered {
        return Err(Error::Tool(format!(
            "{} repeats IDs but osmium does not read its objects in type-then-ID order; \
             osmium's history extract unions a way's records only within a run of adjacent \
             records, so extract cannot be compared on it",
            input.pbf.display()
        )));
    }
    if let Some((kind, id)) = input.info.negative_id() {
        return Err(Error::Tool(format!(
            "{} holds {} ID {id}; osmium extract matches an ID by its absolute value and pbfhogg \
             does not, so extract cannot be compared on it",
            input.pbf.display(),
            ["node", "way", "relation"][kind]
        )));
    }
    let model = Model::load(harness, input.pbf, &input.outdir)?;
    let nodes = nodes_only(harness, input.pbf, &input.outdir)?;
    let ctx = Context {
        input,
        model: &model,
        nodes: &nodes,
    };

    let mut regions = Vec::new();
    if let Some(bbox) = input.bbox {
        regions.push((
            Region::Bbox(bbox.clone()),
            input.outdir.clone(),
            String::new(),
        ));
    }
    for polygon in input.polygons {
        let dir = input.outdir.join(format!("polygon-{}", polygon.name));
        std::fs::create_dir_all(&dir)?;
        regions.push((
            Region::Polygon(polygon.clone()),
            dir,
            format!(" on polygon {}", polygon.name),
        ));
    }
    let probe = find_probe(harness, &ctx)?;
    let mut claim = String::from(CLAIM);
    match &probe {
        Some(probe) => {
            claim.push_str(&format!(
                "; probe box {} around node {} of way {}",
                probe.bbox.as_str(),
                probe.node,
                probe.way
            ));
            regions.push((
                Region::Bbox(probe.bbox.clone()),
                probe.dir.clone(),
                format!(" on probe box {}", probe.bbox.as_str()),
            ));
        }
        None => claim.push_str(&format!(
            "; no probe region: none of the first {PROBE_CANDIDATES} repeated-way candidates \
             selects a node only the every-record rule selects"
        )),
    }
    for (region, dir, suffix) in &regions {
        let witness = run_region(harness, &ctx, region, dir, suffix)?;
        let name = if suffix.is_empty() {
            "bbox"
        } else {
            suffix.trim()
        };
        claim.push_str(&match witness {
            [0, _] => format!("; {name}: every-record rule not exercised"),
            [complete, smart] => format!(
                "; {name}: every-record rule exercised on {complete} nodes for complete_ways, \
                 {smart} for smart"
            ),
        });
    }
    Ok(Some(claim))
}

/// What every region pass reads.
struct Context<'a> {
    input: &'a Input<'a>,
    model: &'a Model,
    /// The nodes-only copy of the input.
    nodes: &'a Path,
}

/// Both strategies on one region; returns the witness counts, complete-ways
/// then smart.
fn run_region(
    harness: &mut Harness,
    ctx: &Context<'_>,
    region: &Region,
    dir: &Path,
    suffix: &str,
) -> Result<[usize; 2], Error> {
    harness.msg(&format!("=== verify extract (repeated IDs){suffix} ==="));
    let spatial = spatial_set(harness, ctx.nodes, region, dir)?;
    let selection = ctx.model.select(&spatial);
    let osmium_complete = complete_arm(harness, ctx, region, dir, suffix)?;
    let written = written_ids(harness, &osmium_complete, dir)?;
    certify(harness, ctx, &selection, &written, dir, suffix)?;
    let witness = selection.witness(&written[0]);
    harness.msg(&format!(
        "  every-record rule{suffix}: {} nodes for complete_ways, {} for smart, that the \
         per-record rule would not select",
        witness[0], witness[1]
    ));
    smart_arm(harness, ctx, region, &selection, dir, suffix)?;
    Ok(witness)
}

/// pbfhogg's extract of `strategy` on `region`, into `dir`.
fn pbfhogg_extract(
    harness: &mut Harness,
    ctx: &Context<'_>,
    strategy: ExtractStrategy,
    region: &Region,
    dir: &Path,
) -> Result<PathBuf, Error> {
    let out = dir.join(format!("pbfhogg-{}.osm.pbf", strategy.name()));
    let command = PbfhoggCommand::Extract {
        strategy,
        unindexed: ctx.input.unindexed,
    };
    let args = command
        .extract_args_for(ctx.input.pbf, region, &out)?
        .arg_if(ctx.input.direct_io, "--direct-io");
    let ended = harness.pbfhogg_discard(args)?;
    harness.require_success(&ended, "pbfhogg extract")?;
    harness.judge_way_locations(
        &format!("pbfhogg extract --{}", strategy.name()),
        &[ctx.input.pbf],
        &out,
        &ended,
        crate::harness::WayLocations::Kept,
    )?;
    if ctx.input.declared {
        let keeps = crate::pbf_frames::header(&out, Origin::Pbfhogg)?
            .required
            .iter()
            .any(|f| f == HISTORY);
        let label = format!(
            "pbfhogg extract --{} output declares {HISTORY}",
            strategy.name()
        );
        harness.msg(&format!(
            "  {label}: {}",
            if keeps { "PASS" } else { "FAIL" }
        ));
        harness.record(&label, crate::harness::Verdict::from_pass(keeps));
    }
    Ok(out)
}

/// The region's arguments to an osmium extract.
fn osmium_region(tool: ToolRun, region: &Region) -> Result<ToolRun, Error> {
    Ok(match region {
        Region::Bbox(bbox) => {
            let text = super::extract::osmium_bbox(bbox)?;
            tool.args(&["-b", text.as_str()])
        }
        Region::Polygon(polygon) => tool.arg("-p").input(&polygon.path, Origin::Other),
    })
}

/// complete-ways against `osmium extract -H -s complete_ways`, record for
/// record; returns osmium's output.
fn complete_arm(
    harness: &mut Harness,
    ctx: &Context<'_>,
    region: &Region,
    dir: &Path,
    suffix: &str,
) -> Result<PathBuf, Error> {
    let ours = pbfhogg_extract(harness, ctx, ExtractStrategy::Complete, region, dir)?;
    let theirs = dir.join("osmium-complete-history.osm.pbf");
    let tool = ToolRun::osmium("extract-history.1")
        .arg("extract")
        .input(ctx.input.pbf, Origin::Other);
    let tool = osmium_region(tool, region)?;
    let (tool, declares) = super::sort::ask_declared_locations(tool, ctx.input.pbf)?;
    let captured = harness.reference(
        &tool
            .args(&["-H", "-s", "complete_ways", "-o"])
            .output(&theirs)
            .arg("--overwrite"),
        &dir.join("osmium-complete-history.stdout"),
    )?;
    harness.require_success(&captured, "osmium extract -H")?;
    if declares {
        super::sort::require_declared_locations(&theirs, "osmium extract -H")?;
    }
    let policy = Policy::between((&ours, Origin::Pbfhogg), (&theirs, Origin::Other))?;
    let merged = opl_compare::compare_sequence(
        harness,
        (&ours, Origin::Pbfhogg),
        (&theirs, Origin::Other),
        &dir.join("pbfhogg-vs-osmium-complete-history.diff.txt"),
        policy,
        |_| {},
    )?;
    judge_sequence(
        harness,
        &format!("pbfhogg extract --complete{suffix}"),
        ["pbfhogg's output", "osmium -H complete_ways"],
        &merged,
    );
    Ok(theirs)
}

/// smart against the model's selection, materialized by `osmium getid -H`
/// over the input, record for record.
fn smart_arm(
    harness: &mut Harness,
    ctx: &Context<'_>,
    region: &Region,
    selection: &Selection,
    dir: &Path,
    suffix: &str,
) -> Result<(), Error> {
    let ours = pbfhogg_extract(harness, ctx, ExtractStrategy::Smart, region, dir)?;
    let policy = Policy::between((&ours, Origin::Pbfhogg), (ctx.input.pbf, Origin::Other))?;
    let expected = dir.join("model-smart.opl");
    let ids = [
        &selection.smart_nodes,
        &selection.smart_ways,
        &selection.relations,
    ];
    if ids.iter().all(|set| set.is_empty()) {
        std::fs::write(&expected, b"")?;
    } else {
        let id_file = dir.join("model-smart.ids");
        std::fs::write(&id_file, id_list(ids))?;
        let captured = harness.reference(
            &ToolRun::osmium("getid-history.1")
                .uncached()
                .args(&["getid", "-H", "-i"])
                .input(&id_file, Origin::Other)
                .args(&["-f", policy.format().as_str()])
                .input(ctx.input.pbf, Origin::Other)
                .arg("-o")
                .output(&expected)
                .arg("--overwrite"),
            &dir.join("model-smart.stdout"),
        )?;
        harness.require_success(&captured, "osmium getid -H")?;
    }
    let merged = opl_compare::compare_sequence_with_opl(
        harness,
        &expected,
        None,
        (&ours, Origin::Pbfhogg),
        &dir.join("model-vs-pbfhogg-smart-history.diff.txt"),
        policy,
        None,
        |_| Ok(None),
    )?;
    judge_sequence(
        harness,
        &format!("pbfhogg extract --smart{suffix}"),
        ["the smart model", "pbfhogg's output"],
        &merged,
    );
    Ok(())
}

/// How a sequence verdict names pbfhogg's operand.
const PBFHOGG_SIDE: &str = "pbfhogg's output";

/// One sequence verdict: equal record for record, or a failure naming the
/// differences. `sides` names the merge's first and second operand.
fn judge_sequence(
    harness: &mut Harness,
    label: &str,
    sides: [&str; 2],
    merged: &opl_compare::Merged,
) {
    let reference = if sides[0] == PBFHOGG_SIDE {
        sides[1]
    } else {
        sides[0]
    };
    if merged.identical() {
        harness.msg(&format!(
            "  {label}: {} records, the same sequence as {reference}: PASS",
            merged.same
        ));
        return;
    }
    let account = format!(
        "{} same, {} differ, {} only in {}, {} only in {}",
        merged.same, merged.differs, merged.first_only, sides[0], merged.second_only, sides[1]
    );
    harness.msg(&format!("  {label}: {account}: FAIL"));
    harness.fail(format!(
        "{label} records differ from {reference}: {account}"
    ));
}

/// The typed ID file `osmium getid -i` reads: nodes, ways, relations.
fn id_list(sets: [&HashSet<i64>; 3]) -> String {
    let mut text = String::new();
    for (prefix, set) in ["n", "w", "r"].iter().zip(sets) {
        let mut ids: Vec<i64> = set.iter().copied().collect();
        ids.sort_unstable();
        for id in ids {
            text.push_str(&format!("{prefix}{id}\n"));
        }
    }
    text
}

/// The nodes-only copy of the input the spatial sets are read from, written
/// as a history file so osmium keeps every record's visibility.
fn nodes_only(harness: &mut Harness, pbf: &Path, outdir: &Path) -> Result<PathBuf, Error> {
    let nodes = outdir.join("input-nodes.osm.pbf");
    let captured = harness.reference(
        &ToolRun::osmium("history-nodes.1")
            .uncached()
            .arg("cat")
            .input(pbf, Origin::Other)
            .args(&["-t", "node", "-f", "pbf,history=true", "-o"])
            .output(&nodes)
            .arg("--overwrite"),
        &outdir.join("input-nodes.stdout"),
    )?;
    harness.require_success(&captured, "osmium cat -t node")?;
    Ok(nodes)
}

/// The IDs of the nodes osmium's history extract finds in `region`: every
/// ID with a record whose decoded location the region contains.
fn spatial_set(
    harness: &mut Harness,
    nodes: &Path,
    region: &Region,
    dir: &Path,
) -> Result<HashSet<i64>, Error> {
    let out = dir.join("spatial-nodes.opl");
    let tool = ToolRun::osmium("history-spatial.1")
        .arg("extract")
        .input(nodes, Origin::Other);
    let tool = osmium_region(tool, region)?;
    let captured = harness.reference(
        &tool
            .args(&[
                "-H",
                "-s",
                "complete_ways",
                "-f",
                "opl,add_metadata=false",
                "-o",
            ])
            .output(&out)
            .arg("--overwrite"),
        &dir.join("spatial-nodes.stdout"),
    )?;
    harness.require_success(&captured, "osmium extract -H on the nodes-only copy")?;
    let mut ids = HashSet::new();
    verify_opl::scan_records(&out, Order::Repeating, |object, _| {
        ids.insert(object.id);
    })?;
    Ok(ids)
}

/// The distinct IDs per kind of osmium's complete-ways output.
fn written_ids(
    harness: &mut Harness,
    osmium: &Path,
    dir: &Path,
) -> Result<[HashSet<i64>; 3], Error> {
    let opl = dir.join("osmium-complete-history.ids.opl");
    let captured = harness.reference(
        &ToolRun::osmium("history-ids.1")
            .uncached()
            .arg("cat")
            .input(osmium, Origin::Other)
            .args(&["-f", "opl,add_metadata=false", "-o"])
            .output(&opl)
            .arg("--overwrite"),
        &dir.join("osmium-complete-history.ids.stdout"),
    )?;
    harness.require_success(&captured, "osmium cat")?;
    let mut ids: [HashSet<i64>; 3] = Default::default();
    verify_opl::scan_records(&opl, Order::Repeating, |object, _| {
        ids[object.kind.index()].insert(object.id);
    })?;
    Ok(ids)
}

/// Hold the model's complete-ways selection to osmium's output: the same
/// ways and relations, and the same nodes but for selected IDs the input
/// does not hold (looked up in the nodes-only copy). Anything else means
/// the model does not describe osmium's selection, and nothing judged
/// against it would mean anything: the verifier's error.
fn certify(
    harness: &mut Harness,
    ctx: &Context<'_>,
    selection: &Selection,
    written: &[HashSet<i64>; 3],
    dir: &Path,
    suffix: &str,
) -> Result<(), Error> {
    let disagree = |what: &str, ours: usize, theirs: usize| {
        Error::Tool(format!(
            "the history extract model{suffix} disagrees with osmium -H complete_ways on its \
             {what}: model {ours}, osmium {theirs}"
        ))
    };
    if selection.matched_ways != written[1] {
        return Err(disagree(
            "ways",
            selection.matched_ways.len(),
            written[1].len(),
        ));
    }
    if selection.relations != written[2] {
        return Err(disagree(
            "relations",
            selection.relations.len(),
            written[2].len(),
        ));
    }
    if !written[0].is_subset(&selection.complete_nodes) {
        return Err(disagree(
            "nodes",
            selection.complete_nodes.len(),
            written[0].len(),
        ));
    }
    let unwritten: HashSet<i64> = selection
        .complete_nodes
        .difference(&written[0])
        .copied()
        .collect();
    if !unwritten.is_empty() {
        let id_file = dir.join("model-unwritten-nodes.ids");
        let found = dir.join("model-unwritten-nodes.opl");
        std::fs::write(
            &id_file,
            id_list([&unwritten, &HashSet::new(), &HashSet::new()]),
        )?;
        let captured = harness.reference(
            &ToolRun::osmium("getid-history.1")
                .uncached()
                .args(&["getid", "-H", "-i"])
                .input(&id_file, Origin::Other)
                .args(&["-f", "opl,add_metadata=false"])
                .input(ctx.nodes, Origin::Other)
                .arg("-o")
                .output(&found)
                .arg("--overwrite"),
            &dir.join("model-unwritten-nodes.stdout"),
        )?;
        harness.require_success(&captured, "osmium getid -H")?;
        let present = verify_opl::scan_records(&found, Order::Repeating, |_, _| {})?;
        if present > 0 {
            return Err(disagree(
                "nodes (selected IDs the input holds but osmium did not write)",
                selection.complete_nodes.len(),
                written[0].len(),
            ));
        }
    }
    harness.msg(&format!(
        "  history model{suffix}: complete_ways selection agrees with osmium ({} nodes, {} ways, \
         {} relations; {} selected node IDs absent from the input)",
        written[0].len(),
        written[1].len(),
        written[2].len(),
        unwritten.len()
    ));
    Ok(())
}

/// A box around one node a repeated way's records disagree on, chosen so
/// the every-record rule selects a node there the per-record rule did not.
struct Probe {
    bbox: Bbox,
    way: i64,
    node: i64,
    dir: PathBuf,
}

/// Try the first repeated-way candidates in file order; keep the first
/// whose box exercises the rule under smart, else the first that does
/// under complete-ways.
fn find_probe(harness: &mut Harness, ctx: &Context<'_>) -> Result<Option<Probe>, Error> {
    let mut fallback = None;
    for (way, node) in ctx.model.candidates(PROBE_CANDIDATES) {
        let dir = ctx.input.outdir.join(format!("probe-w{way}-n{node}"));
        std::fs::create_dir_all(&dir)?;
        let Some(bbox) = node_box(harness, ctx.nodes, node, &dir)? else {
            continue;
        };
        let region = Region::Bbox(bbox.clone());
        let spatial = spatial_set(harness, ctx.nodes, &region, &dir)?;
        let selection = ctx.model.select(&spatial);
        let present = osmium_complete_nodes(harness, ctx, &region, &dir)?;
        let [complete, smart] = selection.witness(&present);
        // The region pass gets its own directory: the search's files stay.
        let dir = dir.join("region");
        std::fs::create_dir_all(&dir)?;
        let probe = Probe {
            bbox,
            way,
            node,
            dir,
        };
        if smart > 0 {
            return Ok(Some(probe));
        }
        if complete > 0 && fallback.is_none() {
            fallback = Some(probe);
        }
    }
    Ok(fallback)
}

/// The node IDs osmium's history complete-ways writes on `region`.
fn osmium_complete_nodes(
    harness: &mut Harness,
    ctx: &Context<'_>,
    region: &Region,
    dir: &Path,
) -> Result<HashSet<i64>, Error> {
    let out = dir.join("osmium-complete-history.nodes.opl");
    let tool = ToolRun::osmium("history-probe.1")
        .arg("extract")
        .input(ctx.input.pbf, Origin::Other);
    let tool = osmium_region(tool, region)?;
    let captured = harness.reference(
        &tool
            .args(&[
                "-H",
                "-s",
                "complete_ways",
                "-f",
                "opl,add_metadata=false",
                "-o",
            ])
            .output(&out)
            .arg("--overwrite"),
        &dir.join("osmium-complete-history.nodes.stdout"),
    )?;
    harness.require_success(&captured, "osmium extract -H")?;
    let mut ids = HashSet::new();
    verify_opl::scan_records(&out, Order::Repeating, |object, _| {
        if object.kind == OscKind::Node {
            ids.insert(object.id);
        }
    })?;
    Ok(ids)
}

/// A box one decimicrodegree either side of the first located record of
/// `node`; `None` when no record of it has a location.
fn node_box(
    harness: &mut Harness,
    nodes: &Path,
    node: i64,
    dir: &Path,
) -> Result<Option<Bbox>, Error> {
    let out = dir.join("probe-node.opl");
    let captured = harness.reference(
        &ToolRun::osmium("getid-history.1")
            .args(&["getid", "-H", "-f", "opl,add_metadata=false"])
            .input(nodes, Origin::Other)
            .arg(format!("n{node}"))
            .arg("-o")
            .output(&out)
            .arg("--overwrite"),
        &dir.join("probe-node.stdout"),
    )?;
    harness.require_success(&captured, "osmium getid -H")?;
    let text = std::fs::read(&out)?;
    let located = text
        .split(|&b| b == b'\n')
        .find_map(|line| Some((field(line, b'x')?, field(line, b'y')?)));
    let Some((x, y)) = located else {
        return Ok(None);
    };
    let (Some(x), Some(y)) = (decimicro(x), decimicro(y)) else {
        return Err(Error::Failed(format!(
            "osmium wrote a location of node {node} that is not a decimal coordinate"
        )));
    };
    let text = [x - 1, y - 1, x + 1, y + 1]
        .iter()
        .map(|&v| degrees(v))
        .collect::<Vec<_>>()
        .join(",");
    let bbox = Bbox::parse(&text)
        .map_err(|e| Error::Tool(format!("probe box {text} does not parse: {e}")))?;
    super::extract::osmium_bbox(&bbox)?;
    crate::extract_config::pbfhogg_box(&bbox)?;
    Ok(Some(bbox))
}

/// The non-empty value of the OPL field `letter` on `line`.
fn field(line: &[u8], letter: u8) -> Option<&[u8]> {
    line.split(|&b| b == b' ')
        .find_map(|f| f.strip_prefix(&[letter]))
        .filter(|v| !v.is_empty())
}

/// A coordinate as osmium's OPL writes it, in decimicrodegrees.
fn decimicro(text: &[u8]) -> Option<i64> {
    let text = std::str::from_utf8(text).ok()?;
    let (negative, digits) = match text.strip_prefix('-') {
        Some(rest) => (true, rest),
        None => (false, text),
    };
    let (whole, fraction) = digits.split_once('.').unwrap_or((digits, ""));
    if whole.is_empty()
        || fraction.len() > 7
        || !whole
            .bytes()
            .chain(fraction.bytes())
            .all(|b| b.is_ascii_digit())
    {
        return None;
    }
    let scaled = format!("{whole}{fraction:0<7}").parse::<i64>().ok()?;
    Some(if negative { -scaled } else { scaled })
}

/// Decimicrodegrees as decimal degrees with seven fraction digits.
fn degrees(value: i64) -> String {
    let sign = if value < 0 { "-" } else { "" };
    let magnitude = value.unsigned_abs();
    format!(
        "{sign}{}.{:07}",
        magnitude / 10_000_000,
        magnitude % 10_000_000
    )
}

/// The input's ways and relations as the model reads them.
struct Model {
    /// Every way record in file order: its ID and the range of its refs.
    ways: Vec<(i64, std::ops::Range<usize>)>,
    refs: Vec<i64>,
    relations: Vec<RelationRecord>,
}

/// One relation record.
struct RelationRecord {
    id: i64,
    /// Its first `type` tag is `multipolygon` or `boundary`.
    smart: bool,
    members: Vec<(OscKind, i64)>,
}

/// One region's selections under the model.
#[derive(Debug, Default)]
struct Selection {
    matched_ways: HashSet<i64>,
    complete_nodes: HashSet<i64>,
    /// The nodes complete-ways selected under the per-record rule: the refs
    /// of only the records that matched.
    old_complete_nodes: HashSet<i64>,
    relations: HashSet<i64>,
    smart_ways: HashSet<i64>,
    smart_nodes: HashSet<i64>,
    /// smart's nodes under the per-record rule, whose relation-pulled ways
    /// excluded the ways already matched.
    old_smart_nodes: HashSet<i64>,
}

impl Selection {
    /// How many nodes osmium wrote (`present`) that the every-record rule
    /// selects and the per-record rule did not: complete-ways, then smart.
    fn witness(&self, present: &HashSet<i64>) -> [usize; 2] {
        let count = |new: &HashSet<i64>, old: &HashSet<i64>| {
            new.difference(old)
                .filter(|id| present.contains(id))
                .count()
        };
        [
            count(&self.complete_nodes, &self.old_complete_nodes),
            count(&self.smart_nodes, &self.old_smart_nodes),
        ]
    }
}

impl Model {
    /// Read the input's ways and relations through osmium's decoding; a
    /// negative way ref or relation member is refused.
    fn load(harness: &mut Harness, pbf: &Path, outdir: &Path) -> Result<Self, Error> {
        let mut model = Self {
            ways: Vec::new(),
            refs: Vec::new(),
            relations: Vec::new(),
        };
        let mut negative = None;
        let ways = decode_kind(harness, pbf, outdir, "way")?;
        verify_opl::scan_records(&ways, Order::Repeating, |object, _| {
            if let Some(&r) = object.nodes.iter().find(|&&r| r < 0) {
                negative.get_or_insert((object.id, OscKind::Node, r));
            }
            let start = model.refs.len();
            model.refs.extend_from_slice(&object.nodes);
            model.ways.push((object.id, start..model.refs.len()));
        })?;
        std::fs::remove_file(&ways)?;
        let relations = decode_kind(harness, pbf, outdir, "relation")?;
        verify_opl::scan_records(&relations, Order::Repeating, |object, line| {
            if let Some(&(kind, r)) = object.members.iter().find(|(_, r)| *r < 0) {
                negative.get_or_insert((object.id, kind, r));
            }
            model.relations.push(RelationRecord {
                id: object.id,
                smart: matches!(
                    verify_opl::first_tag(line, b"type"),
                    Some(b"multipolygon" | b"boundary")
                ),
                members: object.members.clone(),
            });
        })?;
        if let Some((id, kind, r)) = negative {
            return Err(Error::Tool(format!(
                "{} references {} {r} from object {id}; osmium extract matches a reference by \
                 its absolute value and pbfhogg does not, so extract cannot be compared on it",
                pbf.display(),
                ["node", "way", "relation"][kind.index()]
            )));
        }
        Ok(model)
    }

    /// The way records grouped by ID: each run of adjacent records of one
    /// ID, as index ranges into `ways`.
    fn way_groups(&self) -> impl Iterator<Item = std::ops::Range<usize>> + '_ {
        let mut start = 0;
        std::iter::from_fn(move || {
            let (id, _) = self.ways.get(start)?;
            let end = self.ways[start..]
                .iter()
                .position(|(other, _)| other != id)
                .map_or(self.ways.len(), |n| start + n);
            let group = start..end;
            start = end;
            Some(group)
        })
    }

    fn record_refs(&self, record: usize) -> &[i64] {
        &self.refs[self.ways[record].1.clone()]
    }

    /// The probe candidates: up to `limit` (way, node) pairs, each a node
    /// one record of a repeated way references and another record of it
    /// does not, in file order, one per way.
    fn candidates(&self, limit: usize) -> Vec<(i64, i64)> {
        let mut found = Vec::new();
        for group in self.way_groups() {
            if found.len() == limit {
                break;
            }
            if group.len() < 2 {
                continue;
            }
            let sets: Vec<HashSet<i64>> = group
                .clone()
                .map(|r| self.record_refs(r).iter().copied().collect())
                .collect();
            let pick = sets.iter().find_map(|set| {
                let mut only: Vec<i64> = set
                    .iter()
                    .copied()
                    .filter(|id| sets.iter().any(|other| !other.contains(id)))
                    .collect();
                only.sort_unstable();
                only.first().copied()
            });
            if let Some(node) = pick {
                found.push((self.ways[group.start].0, node));
            }
        }
        found
    }

    /// The selections of both strategies, new and per-record, on the
    /// spatial node set `spatial`. Mirrors pbfhogg's documented rules: a
    /// way ID matches when any record references a spatial node, and every
    /// record's refs are selected; a relation matches when any record has a
    /// spatial node member or a matched way member, and every relation
    /// holding an included relation is included, recursively; smart
    /// completes the node and way members of each directly matched record
    /// whose own first `type` tag is multipolygon or boundary, selecting the
    /// refs of every record of each such way.
    fn select(&self, spatial: &HashSet<i64>) -> Selection {
        let mut s = Selection {
            complete_nodes: spatial.clone(),
            old_complete_nodes: spatial.clone(),
            ..Selection::default()
        };
        for group in self.way_groups() {
            let matching: Vec<usize> = group
                .clone()
                .filter(|&r| self.record_refs(r).iter().any(|n| spatial.contains(n)))
                .collect();
            if matching.is_empty() {
                continue;
            }
            s.matched_ways.insert(self.ways[group.start].0);
            for r in group {
                s.complete_nodes.extend(self.record_refs(r));
            }
            for r in matching {
                s.old_complete_nodes.extend(self.record_refs(r));
            }
        }
        let (mut member_nodes, mut member_ways) = (HashSet::new(), HashSet::new());
        let mut parents: HashMap<i64, Vec<i64>> = HashMap::new();
        for record in &self.relations {
            let direct = record.members.iter().any(|&(kind, id)| match kind {
                OscKind::Node => spatial.contains(&id),
                OscKind::Way => s.matched_ways.contains(&id),
                OscKind::Relation => false,
            });
            for &(kind, id) in &record.members {
                if kind == OscKind::Relation {
                    parents.entry(id).or_default().push(record.id);
                }
                if direct && record.smart {
                    match kind {
                        OscKind::Node => {
                            member_nodes.insert(id);
                        }
                        OscKind::Way => {
                            member_ways.insert(id);
                        }
                        OscKind::Relation => {}
                    }
                }
            }
            if direct {
                s.relations.insert(record.id);
            }
        }
        let mut work: Vec<i64> = s.relations.iter().copied().collect();
        while let Some(child) = work.pop() {
            for &parent in parents.get(&child).into_iter().flatten() {
                if s.relations.insert(parent) {
                    work.push(parent);
                }
            }
        }
        s.smart_ways = s.matched_ways.union(&member_ways).copied().collect();
        s.smart_nodes = s.complete_nodes.union(&member_nodes).copied().collect();
        s.old_smart_nodes = s.old_complete_nodes.union(&member_nodes).copied().collect();
        for group in self.way_groups() {
            let id = self.ways[group.start].0;
            if !member_ways.contains(&id) {
                continue;
            }
            let earlier_pass = !s.matched_ways.contains(&id);
            for r in group {
                s.smart_nodes.extend(self.record_refs(r));
                if earlier_pass {
                    s.old_smart_nodes.extend(self.record_refs(r));
                }
            }
        }
        s
    }
}

/// One kind of the input as OPL without metadata, read once and removed.
fn decode_kind(
    harness: &mut Harness,
    pbf: &Path,
    outdir: &Path,
    kind: &str,
) -> Result<PathBuf, Error> {
    let opl = outdir.join(format!("input-{kind}s.opl"));
    let captured = harness.reference(
        &ToolRun::osmium("history-model.1")
            .uncached()
            .arg("cat")
            .input(pbf, Origin::Other)
            .args(&["-t", kind, "-f", "opl,add_metadata=false", "-o"])
            .output(&opl)
            .arg("--overwrite"),
        &outdir.join(format!("input-{kind}s.stdout")),
    )?;
    harness.require_success(&captured, "osmium cat")?;
    Ok(opl)
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]
    use super::*;

    fn set(ids: &[i64]) -> HashSet<i64> {
        ids.iter().copied().collect()
    }

    /// Ways as (id, refs) records in file order, relations as records.
    fn model(ways: &[(i64, &[i64])], relations: Vec<RelationRecord>) -> Model {
        let mut m = Model {
            ways: Vec::new(),
            refs: Vec::new(),
            relations,
        };
        for &(id, refs) in ways {
            let start = m.refs.len();
            m.refs.extend_from_slice(refs);
            m.ways.push((id, start..m.refs.len()));
        }
        m
    }

    fn relation(id: i64, smart: bool, members: &[(OscKind, i64)]) -> RelationRecord {
        RelationRecord {
            id,
            smart,
            members: members.to_vec(),
        }
    }

    #[test]
    fn every_record_of_a_matched_way_is_selected_and_witnessed() {
        // Way 20's first record touches spatial node 1; its second record
        // references 8 instead. The per-record rule missed 8.
        let m = model(&[(20, &[1, 2]), (20, &[8, 2]), (30, &[9])], vec![]);
        let s = m.select(&set(&[1]));
        assert_eq!(s.matched_ways, set(&[20]));
        assert_eq!(s.complete_nodes, set(&[1, 2, 8]));
        assert_eq!(s.old_complete_nodes, set(&[1, 2]));
        assert_eq!(s.witness(&set(&[1, 2, 8])), [1, 1]);
        // A selected node the input does not hold witnesses nothing.
        assert_eq!(s.witness(&set(&[1, 2])), [0, 0]);
    }

    #[test]
    fn smart_completes_directly_matched_smart_records_only() {
        let m = model(
            &[(20, &[1]), (40, &[5, 6]), (40, &[7]), (50, &[11])],
            vec![
                // Directly matched (way 20), multipolygon: pulls way 40 and node 3.
                relation(
                    100,
                    true,
                    &[(OscKind::Way, 20), (OscKind::Way, 40), (OscKind::Node, 3)],
                ),
                // A later record of 100 that is not a smart type changes nothing.
                relation(100, false, &[(OscKind::Way, 50)]),
                // Not directly matched: only its parent link to 100 matters.
                relation(200, true, &[(OscKind::Relation, 100), (OscKind::Way, 50)]),
                relation(300, false, &[(OscKind::Way, 50)]),
            ],
        );
        let s = m.select(&set(&[1]));
        assert_eq!(s.relations, set(&[100, 200]));
        assert_eq!(s.smart_ways, set(&[20, 40]));
        assert_eq!(s.smart_nodes, set(&[1, 3, 5, 6, 7]));
        // Way 40 was never matched, so the earlier pass took all its records.
        assert_eq!(s.old_smart_nodes, s.smart_nodes);
    }

    #[test]
    fn a_matched_way_pulled_by_a_relation_witnesses_under_smart_too() {
        // Way 20 is matched by record one and also a member of a matched
        // multipolygon: the per-record rule's relation pass skipped it, so
        // node 8 of its second record is a smart witness as well.
        let m = model(
            &[(20, &[1]), (20, &[8])],
            vec![relation(100, true, &[(OscKind::Way, 20)])],
        );
        let s = m.select(&set(&[1]));
        assert_eq!(s.witness(&set(&[1, 8])), [1, 1]);
    }

    #[test]
    fn candidates_name_a_node_one_record_lacks() {
        let m = model(
            &[
                (10, &[1]),
                (20, &[1, 2]),
                (20, &[1, 3]),
                (30, &[4]),
                (30, &[4]),
            ],
            vec![],
        );
        assert_eq!(m.candidates(8), vec![(20, 2)]);
        assert!(m.candidates(0).is_empty());
    }

    #[test]
    fn coordinates_round_trip_in_decimicrodegrees() {
        assert_eq!(decimicro(b"9.3460031"), Some(93_460_031));
        assert_eq!(decimicro(b"-0.5"), Some(-5_000_000));
        assert_eq!(decimicro(b"12"), Some(120_000_000));
        assert_eq!(decimicro(b"1.12345678"), None);
        assert_eq!(decimicro(b"x"), None);
        assert_eq!(degrees(93_460_030), "9.3460030");
        assert_eq!(degrees(-1), "-0.0000001");
    }

    #[test]
    fn the_route_takes_declared_or_observed_repeats() {
        let info = |repeats| FileInfo {
            ordered: true,
            multiple_versions: Some(repeats),
            counts: [1, 0, 0],
            min_ids: [1, 0, 0],
            max_ids: [1, 0, 0],
        };
        assert!(applies(true, &info(false)));
        assert!(applies(false, &info(true)));
        assert!(!applies(false, &info(false)));
    }
}
