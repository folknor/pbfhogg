//! Verify: diff --format osc - roundtrip validation via pbfhogg and osmium.

use std::path::Path;

use crate::argv::PbfArgv;
use crate::diff_summary;
use crate::error::Error;
use crate::harness::{Harness, Role, Verdict};
use crate::opl_compare::{self, DeriveRoundtrips, Policy};
use crate::osc;
use crate::pbf_frames::{self, Framing};
use crate::process::Ended;
use crate::reference::{Origin, ToolRun};
use crate::verify_input_order;

/// `pbfhogg diff --format osc OLD NEW -o OUT`, which writes run scratch on
/// every path, kept in the check's own directory. pbfhogg takes
/// `--direct-io` on indexed and unindexed inputs alike. A fixed worker count
/// makes the fallback note mean the same on every host
/// ([`diff_summary::JOBS`]).
fn osc_diff(old: &Path, new: &Path, out: &Path, direct_io: bool) -> PbfArgv {
    PbfArgv::new("diff")
        .arg("--format")
        .arg("osc")
        .arg("--jobs")
        .arg(diff_summary::JOBS)
        .input(old)
        .input(new)
        .output(out)
        .scratch()
        .arg_if(direct_io, "--direct-io")
}

/// Cross-validate `pbfhogg diff --format osc` against `osmium derive-changes`.
///
/// Creates a "new" PBF by applying changes with osmium (pbfhogg derives from
/// an indexed `cat` copy of it), derives changes from old->new with both
/// tools, then roundtrips each derived OSC back through apply-changes and
/// compares. Finally derives again from the pair stripped of indexdata and
/// requires the indexed OSC's content.
///
/// `direct_io` reaches both derives, the command under test. The pbfhogg
/// cat and apply-changes runs build the indexed operand and a roundtrip, so
/// they run buffered: an O_DIRECT fault in the roundtrip would fail the
/// derive for a fault that is not its own. `verify merge`
/// holds apply-changes under `--direct-io` to osmium instead.
///
/// Input without the sorted claim takes [`refused`] instead.
#[allow(clippy::too_many_lines)]
pub fn run(
    harness: &mut Harness,
    pbf: &Path,
    osc: &Path,
    direct_io: bool,
) -> Result<Option<String>, Error> {
    let outdir = harness.subdir("derive-changes")?;

    harness.msg("=== verify diff --format osc ===");
    harness.msg(&format!("  old: {}", pbf.display()));
    harness.msg(&format!(
        "  osc: {} (used to create 'new' via apply-changes)",
        osc.display()
    ));

    if !verify_input_order::input_header(harness, pbf, &outdir)?.optional_sorted() {
        return refused(harness, &outdir, pbf, direct_io);
    }

    // The indexed derive's fallback-note claim and pbfhogg's own roundtrip
    // apply both need indexdata on the base, so an unindexed base is outside
    // this check's domain (a base mixing the two is refused by the framing
    // reader itself).
    if pbf_frames::framing(pbf, Origin::Other)? == Framing::Unindexed {
        return Err(Error::Tool(format!(
            "{} carries no indexdata; the diff --format osc check needs an indexed base for \
             its indexed derive and pbfhogg's roundtrip apply",
            pbf.display()
        )));
    }

    // Step 1: Create "new" by applying the OSC with osmium, so new is a
    // snapshot osmium's own apply precedence chose (highest version, then
    // later valid timestamp; the base kept only where it strictly beats the
    // change). A derived upsert carries new's record, which the base then
    // never strictly beats, so osmium's application of pbfhogg's OSC keeps
    // it; built by pbfhogg's apply-changes (last change by position), new
    // could hold an equal-version, earlier-timestamp or claimless change that
    // osmium's roundtrip drops, a failure blamed on pbfhogg. It also makes
    // osmium's first read of the base a run reading no pbfhogg output. The
    // base's uniqueness stays a precondition: osmium collapses a repeated
    // base ID that pbfhogg's apply would carry, and pbfhogg's derive then
    // refuses the pair, which `outside_domain` turns into a verifier error
    // once the base is shown out of strict order.
    let new_osm = outdir.join("new.osm.pbf");
    harness.msg("--- creating 'new' PBF via osmium apply-changes ---");
    let captured = harness.reference(
        &ToolRun::osmium("derive-changes-new.1")
            .arg("apply-changes")
            .input(pbf, Origin::Other)
            .input(osc, Origin::Other)
            .args(&["--output-header", "sorting=Type_then_ID", "-o"])
            .output(&new_osm)
            .arg("--overwrite"),
        &outdir.join("osmium-new.stdout"),
    )?;
    harness.require_success(&captured, "osmium apply-changes (new)")?;
    // pbfhogg reads new through its header claim, so the claim and the body
    // order are settled before pbfhogg runs: either failing is the
    // reference's, not a pbfhogg verdict.
    if !pbf_frames::header(&new_osm, Origin::Other)?.optional_sorted() {
        return Err(Error::Tool(format!(
            "osmium apply-changes was asked for --output-header sorting=Type_then_ID, but {} \
             does not declare {}",
            new_osm.display(),
            pbf_frames::SORT_TYPE_THEN_ID
        )));
    }
    let (ordered, _) = opl_compare::order_as(harness, (&new_osm, Origin::Other), Policy::CONTENT)?;
    if !ordered {
        return Err(Error::Tool(format!(
            "osmium apply-changes wrote {} out of strict kind and ID order, so it cannot be the \
             derive's NEW",
            new_osm.display()
        )));
    }

    // osmium writes no indexdata; pbfhogg cat indexes every blob of an
    // unindexed input, giving the indexed derive its indexed pair. The copy
    // is a pbfhogg artifact read only by pbfhogg; every comparison and every
    // osmium run reads osmium's new.
    let new_pbf = outdir.join("new-indexed.osm.pbf");
    harness.msg("--- indexing 'new' with pbfhogg cat ---");
    let captured = harness.pbfhogg_discard(
        PbfArgv::new("cat")
            .input(&new_osm)
            .output(&new_pbf)
            .memoized_output(),
    )?;
    harness.require_output(&captured, "pbfhogg cat (indexing new)", &new_pbf)?;

    // Step 2: Derive changes with both tools. The two pbfhogg derives, the
    // indexed one and its rerun on the pair stripped of indexdata, take
    // about the same time and read only settled files, so they run as one
    // launch group after the strips, a group of their own. Only the indexed
    // derive is judged here. The strips' outcome and the unindexed derive's
    // exit are held to the parity point at the end, where they were judged
    // when they ran last, so their failure cannot suppress the roundtrip
    // findings; with a failed strip the unindexed derive is not launched. A
    // group abort (a failed start, an overflow, an adoption, a moved input)
    // still ends the check where it happens.
    let pbfhogg_osc = outdir.join("pbfhogg.osc.gz");
    let old_raw = outdir.join("old-unindexed.osm.pbf");
    let new_raw = outdir.join("new-unindexed.osm.pbf");
    let raw_osc = outdir.join("pbfhogg-unindexed.osc.gz");

    harness.msg("--- stripping indexdata from old and new ---");
    let mut ended = harness
        .pbfhogg_group(vec![
            (
                crate::argv::strip_indexdata(pbf, &old_raw),
                outdir.join("old-unindexed.stdout"),
            ),
            (
                crate::argv::strip_indexdata(&new_pbf, &new_raw),
                outdir.join("new-unindexed.stdout"),
            ),
        ])?
        .into_iter();
    let mut next = || {
        ended
            .next()
            .ok_or_else(|| Error::tool("a pbfhogg launch group ended short"))
    };
    let strip_old = next()?;
    let strip_new = next()?;
    // Old before new, the order they once ran in.
    let strips = harness
        .require_output(&strip_old, "pbfhogg degrade --strip-indexdata", &old_raw)
        .and_then(|()| {
            harness.require_output(&strip_new, "pbfhogg degrade --strip-indexdata", &new_raw)
        });

    harness.msg("--- pbfhogg diff --format osc, indexed and unindexed inputs ---");
    let mut launches = vec![(
        osc_diff(pbf, &new_pbf, &pbfhogg_osc, direct_io),
        outdir.join("pbfhogg-osc.stdout"),
    )];
    if strips.is_ok() {
        launches.push((
            osc_diff(&old_raw, &new_raw, &raw_osc, direct_io),
            outdir.join("pbfhogg-unindexed-osc.stdout"),
        ));
    }
    let mut ended = harness.pbfhogg_group(launches)?.into_iter();
    let captured = ended
        .next()
        .ok_or_else(|| Error::tool("a pbfhogg launch group ended short"))?;
    let raw_derive = strips.map(|()| ended.next());
    // Like a text diff, it exits 1 when the inputs differ - the normal case
    // here - and still writes its OSC; 2 and above are real failures, except
    // where the base itself is outside the domain.
    if let Err(failed) = harness.require_codes(&captured, "pbfhogg diff --format osc", &[0, 1]) {
        return Err(outside_domain(harness, &captured, pbf, &pbfhogg_osc)?.unwrap_or(failed));
    }
    // The unindexed rerun matches this OSC whichever engine either run
    // took, so each run's route is judged from its own diagnostics.
    diff_summary::record_fallback_note(
        harness,
        "indexed derive",
        false,
        diff_summary::fallback_note(&captured.stderr_text()),
    );

    let osmium_osc = outdir.join("osmium.osc.gz");

    harness.msg("--- osmium derive-changes ---");
    let captured = harness.reference(
        &ToolRun::osmium("derive-changes.1")
            .arg("derive-changes")
            .input(pbf, Origin::Other)
            .input(&new_osm, Origin::Other)
            .arg("-o")
            .output(&osmium_osc)
            .arg("--overwrite"),
        &outdir.join("osmium-derive-changes.stdout"),
    )?;
    harness.require_success(&captured, "osmium derive-changes")?;

    // Step 3: Report OSC file sizes.
    harness.msg("=== OSC file sizes ===");
    if let Ok(meta) = std::fs::metadata(&pbfhogg_osc) {
        harness.msg(&format!("  pbfhogg: {} bytes", meta.len()));
    }
    if let Ok(meta) = std::fs::metadata(&osmium_osc) {
        harness.msg(&format!("  osmium:  {} bytes", meta.len()));
    }

    // Step 4: Roundtrip - apply each derived OSC back to old.
    let rt_pbfhogg = outdir.join("roundtrip-pbfhogg.osm.pbf");

    harness.msg("--- roundtrip: apply pbfhogg OSC ---");
    let captured = harness.pbfhogg_discard(
        PbfArgv::new("apply-changes")
            .input(pbf)
            .input(&pbfhogg_osc)
            .output(&rt_pbfhogg),
    )?;
    harness.require_success(&captured, "pbfhogg apply-changes (roundtrip)")?;

    let rt_osmium = outdir.join("roundtrip-osmium.osm.pbf");

    harness.msg("--- roundtrip: apply osmium OSC ---");
    let captured = harness.reference(
        &ToolRun::osmium("derive-changes-roundtrip.1")
            .arg("apply-changes")
            .input(pbf, Origin::Other)
            .input(&osmium_osc, Origin::Other)
            .arg("-o")
            .output(&rt_osmium)
            .arg("--overwrite"),
        &outdir.join("osmium-roundtrip.stdout"),
    )?;
    harness.require_success(&captured, "osmium apply-changes (roundtrip)")?;

    // What pbfhogg's OSC means is decided by osmium too: applied by osmium,
    // it must give new's content. pbfhogg's own application of it above is
    // kept as an interoperability comparison, but on its own a writer bug
    // and an apply bug that cancel would pass.
    let rt_cross = outdir.join("roundtrip-pbfhogg-osc-by-osmium.osm.pbf");
    harness.msg("--- roundtrip: apply pbfhogg OSC with osmium ---");
    let captured = harness.reference(
        &ToolRun::osmium("derive-changes-cross.1")
            .arg("apply-changes")
            .input(pbf, Origin::Other)
            .input(&pbfhogg_osc, Origin::Pbfhogg)
            .arg("-o")
            .output(&rt_cross)
            .arg("--overwrite"),
        &outdir.join("osmium-cross-roundtrip.stdout"),
    )?;
    harness.require_success(&captured, "osmium apply-changes (pbfhogg OSC)")?;

    // Content only: pbfhogg's OSC is content-based by design (metadata and
    // inline way coordinates are not content), so an object whose version
    // moved without a content change is not in it.
    // The first comparison, pbfhogg's roundtrip against new, also judges the
    // order of both from its decodings; a separate order decode after these
    // strict comparisons could only pass.
    let operands = [
        (rt_pbfhogg.as_path(), Origin::Pbfhogg),
        (new_osm.as_path(), Origin::Other),
        (rt_cross.as_path(), Origin::Other),
        (rt_osmium.as_path(), Origin::Other),
    ];
    let pairs = [
        ("pbfhogg roundtrip vs new", "pbfhogg-vs-new", [0, 1]),
        (
            "pbfhogg OSC applied by osmium vs new",
            "pbfhogg-osc-by-osmium-vs-new",
            [2, 1],
        ),
        ("osmium roundtrip vs new", "osmium-vs-new", [3, 1]),
        (
            "pbfhogg roundtrip vs osmium roundtrip",
            "pbfhogg-vs-osmium",
            [0, 3],
        ),
    ];
    // Keep the first comparison heading ahead of its decode diagnostics.
    harness.msg(&format!("=== diff: {} ===", pairs[0].0));
    let mut shared = DeriveRoundtrips::prepare(harness, operands)?;
    let mut verdicts = Vec::with_capacity(pairs.len());
    for (index, (label, listing, sides)) in pairs.into_iter().enumerate() {
        if index != 0 {
            harness.msg(&format!("=== diff: {label} ==="));
        }
        let (role_a, role_b) = if index == 0 {
            (
                Role::Judged {
                    label: "roundtrip-pbfhogg",
                    record: "roundtrip-pbfhogg order",
                },
                Role::Reference { label: "new" },
            )
        } else {
            (Role::Required, Role::Required)
        };
        let [a, b] = sides.map(|i| operands[i]);
        let listing = outdir.join(format!("roundtrip-{listing}.diff.txt"));
        let diff = if let Some(walked) = shared.comparison(harness, index, [a, b], &listing)? {
            let (merged, _) = harness.judge_walk([(a.0, role_a), (b.0, role_b)], walked)?;
            Verdict::from_pass(merged.identical())
        } else {
            // The pairs share operands (`new` is in three), and the omission
            // model can read `new` and osmium's roundtrip after them.
            harness
                .same_elements_judged(
                    (a, role_a),
                    (b, role_b),
                    &listing,
                    (Policy::CONTENT, [opl_compare::Use::Shared; 2]),
                )?
                .0
        };
        if diff.is_pass() {
            harness.msg("  PASS (identical)");
        } else {
            harness.msg("  FAIL (differences found)");
        }
        verdicts.push((label, diff));
    }
    // The two comparisons with osmium's own roundtrip judge osmium's derive
    // too, which omits some deletes (`opl_compare::osmium_derive_roundtrip`).
    // Only when osmium's roundtrip differs from new, it is held instead to
    // new plus exactly the old records that omission retains, unchanged;
    // pbfhogg's roundtrip against it then passes only where pbfhogg's equals
    // new. An osmium roundtrip equal to new is never re-judged.
    // Held to the model, the comparison of the two roundtrips no longer
    // claims their equality: it is derived from the other two (pbfhogg's
    // equals new, osmium's is the model), and its label says so.
    if !verdicts[2].1.is_pass() {
        let pbfhogg_ok = verdicts[0].1.is_pass();
        if let Some(osmium_ok) =
            osmium_omission_explains(harness, &outdir, pbf, &new_osm, &rt_osmium)?
        {
            verdicts[2] = (
                "osmium roundtrip vs new, held to osmium's derive model",
                Verdict::from_pass(osmium_ok),
            );
            verdicts[3] = (
                "pbfhogg roundtrip vs osmium roundtrip, differing only by osmium's derive model",
                Verdict::from_pass(osmium_ok && pbfhogg_ok),
            );
        }
    }
    for (label, verdict) in verdicts {
        harness.record(&format!("diff {label}"), verdict);
    }

    let raw_derive =
        raw_derive?.ok_or_else(|| Error::tool("a pbfhogg launch group ended short"))?;
    let parity = unindexed_osc_matches(harness, &raw_derive, &raw_osc, &pbfhogg_osc)?;
    harness.record("unindexed OSC vs indexed OSC", parity);

    Ok(Some("element-content roundtrips against new and osmium, pbfhogg's OSC applied by both tools; indexed/unindexed OSC decompressed bytes identical; the fallback note confirms which engine the indexdata predicate selects, not engine entry; metadata, visibility and inline coordinates not judged".into()))
}

/// Whether osmium's roundtrip is new with the old records its derive leaves
/// in place, each unchanged: an old-only record whose delete it skips by
/// comparing IDs without kinds, and old's record where new changed content
/// under a tying version and timestamp (`opl_compare::osmium_derive_roundtrip`);
/// `None` when that model retains nothing, so the failure stands as found. A pass is reported as a
/// residue consistent with the omission: the snapshots alone cannot tell an
/// omitted delete from an ignored one. This model runs only on a
/// discrepancy in osmium's roundtrip and is outside normal passing-pair
/// timing. Keep the independent merge for this fallback proof.
fn osmium_omission_explains(
    harness: &mut Harness,
    outdir: &Path,
    old: &Path,
    new: &Path,
    rt_osmium: &Path,
) -> Result<Option<bool>, Error> {
    harness.msg("=== osmium derive-changes model: same-ID omission and version ties ===");
    let expected = outdir.join("osmium-derive-model.opl");
    let retained = opl_compare::osmium_derive_roundtrip(
        harness,
        (old, Origin::Other),
        (new, Origin::Other),
        &expected,
    )?;
    if retained == 0 {
        harness.msg("  the model retains no old object: the failures stand");
        std::fs::remove_file(&expected)?;
        return Ok(None);
    }
    let merged = opl_compare::compare_with_opl(
        harness,
        (rt_osmium, Origin::Other),
        &expected,
        &outdir.join("roundtrip-osmium-vs-model.diff.txt"),
        Policy::CONTENT,
    )?;
    std::fs::remove_file(&expected)?;
    let ok = merged.identical();
    if ok {
        harness.msg(&format!(
            "  osmium roundtrip is new with {retained} old record(s) kept unchanged, each one \
             osmium's derive writes nothing for (an old-only object whose ID the next new object \
             holds under a later kind, or a content change whose record ties old's version and \
             timestamp; DEVIATIONS.md derive-changes): attributed to osmium"
        ));
    } else {
        harness.msg("  FAIL: osmium roundtrip is not new with the retained old records");
        harness.replay_listing(&outdir.join("roundtrip-osmium-vs-model.diff.txt"))?;
    }
    Ok(Some(ok))
}

/// The verifier error that replaces a failed indexed derive when the base is
/// outside this check's domain, `None` when it is not. The domain holds each
/// base object once, in strict order: osmium collapses a repeated base ID
/// while building new, and pbfhogg's derive must then refuse the pair
/// (exit 2, nothing published), the refusal the CLI contract requires. The
/// base's order is not proven on every run, which would cost a full decode
/// of the input: only this outcome, a clean exit 2 with no OSC published,
/// asks for it. The error says only what is established, that the base is
/// not in strict object order, and carries the derive's own diagnostic, not
/// a claim that the order caused it. A signal, another exit, or an OSC
/// published on a refusal stays pbfhogg's failure.
fn outside_domain(
    harness: &mut Harness,
    captured: &Ended,
    pbf: &Path,
    published: &Path,
) -> Result<Option<Error>, Error> {
    if captured.code() != Some(2) || published.exists() {
        return Ok(None);
    }
    harness.msg("--- the derive exited 2: checking the base's strict order ---");
    let (ordered, _) = opl_compare::order_as(harness, (pbf, Origin::Other), Policy::CONTENT)?;
    if ordered {
        return Ok(None);
    }
    Ok(Some(Error::Tool(format!(
        "{} is not in strict object order (it repeats or descends), outside the diff --format \
         osc check's domain of a base holding each object once; pbfhogg diff --format osc \
         exited 2: {}",
        pbf.display(),
        captured.stderr_text().trim()
    ))))
}

/// The check on input whose header lacks `Sort.Type_then_ID` among its
/// optional features, which `diff --format osc` refuses on either side by
/// contract (and the apply-changes that builds "new" refuses too): the derive
/// runs twice, the input as OLD and then as NEW against an osmium-sorted copy
/// of it, each held to the refusal naming the input, each with an output of
/// its own (`verify_input_order`). A mixed indexed pair, so no comparison
/// engine is exercised; both runs are made whatever the first one shows.
fn refused(
    harness: &mut Harness,
    outdir: &Path,
    pbf: &Path,
    direct_io: bool,
) -> Result<Option<String>, Error> {
    let copy = verify_input_order::sorted_counterpart(harness, pbf, outdir)?;
    let claim = Some(verify_input_order::refusal_claim(
        "pbfhogg diff --format osc",
        ", as OLD and as NEW, the other side an osmium-sorted copy of it",
        direct_io,
    ));
    for (side, old, new) in [("old", pbf, copy.as_path()), ("new", copy.as_path(), pbf)] {
        let out = outdir.join(format!("refused-as-{side}.osc.gz"));
        let label = format!("diff --format osc (input as {})", side.to_uppercase());
        verify_input_order::expect_unsorted_refusal(
            harness,
            osc_diff(old, new, &out, direct_io),
            &verify_input_order::Refusal {
                label: &label,
                operand: pbf,
                answers: &[0, 1],
                sink: None,
            },
        )?;
    }
    Ok(claim)
}

/// Judge the derive rerun on the same pair stripped of indexdata, requiring
/// the indexed run's OSC exactly.
///
/// pbfhogg diff has a separate code path for inputs without indexdata, meant
/// to write the same OSC, full metadata included. The check refuses an
/// unindexed base, so a raw variant cannot drive it; stripping both
/// sides of the pair verified above can. The indexed OSC is cross-checked
/// against osmium by the roundtrips, so matching it holds the unindexed path
/// to osmium too.
fn unindexed_osc_matches(
    harness: &mut Harness,
    captured: &Ended,
    raw_osc: &Path,
    indexed_osc: &Path,
) -> Result<Verdict, Error> {
    harness.require_codes(
        captured,
        "pbfhogg diff --format osc (unindexed inputs)",
        &[0, 1],
    )?;
    diff_summary::record_fallback_note(
        harness,
        "unindexed derive",
        true,
        diff_summary::fallback_note(&captured.stderr_text()),
    );

    harness.msg("=== diff: unindexed OSC vs indexed OSC ===");
    match osc::first_content_difference(raw_osc, indexed_osc)? {
        None => {
            harness.msg("  PASS (identical content)");
            Ok(Verdict::Pass)
        }
        Some(offset) => {
            harness.msg(&format!(
                "  FAIL (decompressed content first differs at byte {offset})"
            ));
            Ok(Verdict::Fail)
        }
    }
}
