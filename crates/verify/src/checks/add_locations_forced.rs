//! Verify: add-locations-to-ways --force - the route that decodes every blob
//! of unindexed input, against osmium.
//!
//! The `add-locations-to-ways` check runs the two index engines on the input
//! as it is, so on indexed input neither takes this route. Here the input is
//! an unindexed copy (or the input itself where it has no indexdata), shown
//! to be one by the verifier's own framing reader. Without `--force` pbfhogg
//! must refuse it, and with the external index too, each naming the missing
//! indexdata; that question comes before the one about order, so on input
//! that lacks the sort claim as well this is still the refusal.
//!
//! The forced output is held to osmium's as an engine's is, record for
//! record with inline coordinates. No digest is compared: this route
//! re-encodes what the indexed one can pass through, and `digest --form
//! full` sees below what osmium decodes.
//!
//! No fixture test drives this run with fake tools, by design: its logic is
//! proven by its real-data runs (`reference/verify.md`, "Decoding
//! summaries").

use std::path::Path;

use crate::argv::PbfArgv;
use crate::error::Error;
use crate::harness::{Harness, Verdict, listing_beside};
use crate::opl_compare::{self, Policy, Use};
use crate::pbf_frames::{self, Framing, Origin};
use crate::reference::ToolRun;
use crate::verify_input_order::{InputOrder, compare_outputs};

const LABEL: &str = "add-locations-to-ways --index-type sparse --force";

/// The note every forced run on unindexed input prints.
const FORCED_NOTE: &str = "Input contains blobs without indexdata";

fn argv(input: &Path, output: &Path, index: &str, force: bool, direct_io: bool) -> PbfArgv {
    PbfArgv::new("add-locations-to-ways")
        .input(input)
        .output(output)
        .scratch()
        .arg("--index-type")
        .arg(index)
        .arg_if(force, "--force")
        .arg_if(direct_io, "--direct-io")
}

/// Hold an unforced run on unindexed input to its refusal: exit 2, `said` on
/// stderr and nothing published.
fn refused(
    h: &mut Harness,
    input: &Path,
    outdir: &Path,
    (index, said): (&str, &str),
    direct_io: bool,
) -> Result<(), Error> {
    let what = format!("add-locations-to-ways --index-type {index} refuses unindexed input");
    let out = outdir.join(format!("refused-{index}.osm.pbf"));
    let ended = h.pbfhogg_discard(argv(input, &out, index, false, direct_io))?;
    let published = crate::verify_change_listing::exists(&out)?;
    let pass = ended.code() == Some(2) && ended.stderr_text().contains(said) && !published;
    h.msg(&format!(
        "  {what}: exit {:?}, published {published}: {} {}",
        ended.code(),
        ended.stderr_text().trim(),
        if pass { "PASS" } else { "FAIL" }
    ));
    h.record(&what, Verdict::from_pass(pass));
    Ok(())
}

#[allow(clippy::too_many_lines)] // one sequence of runs
pub fn run(h: &mut Harness, pbf: &Path, direct_io: bool) -> Result<Option<String>, Error> {
    let outdir = h.subdir("add-locations-to-ways-forced")?;
    h.msg("=== verify add-locations-to-ways --force ===");
    let indexed = matches!(
        pbf_frames::framing(pbf, Origin::Other)?,
        Framing::Indexed { .. }
    );
    let stripped = outdir.join("unindexed.osm.pbf");
    let input = if indexed {
        if pbf_frames::Claims::open(pbf, Origin::Other)?
            .next_blob()?
            .is_none()
        {
            return Ok(Some(
                "nothing ran: the input has no data blob, and so cannot lack indexdata".to_owned(),
            ));
        }
        h.strip_indexdata(pbf, &stripped)?;
        if pbf_frames::framing(&stripped, Origin::Pbfhogg)? != Framing::Unindexed {
            return Err(Error::Failed(
                "pbfhogg degrade --strip-indexdata left indexdata".to_owned(),
            ));
        }
        if let Err(why) =
            pbf_frames::same_data_payloads((pbf, Origin::Other), (&stripped, Origin::Pbfhogg))?
        {
            return Err(Error::Failed(format!(
                "pbfhogg degrade --strip-indexdata changed the input's payloads: {why}"
            )));
        }
        &*stripped
    } else {
        pbf
    };

    for refusal in [
        ("sparse", "input PBF has no blob-level indexdata"),
        ("external", "external join requires indexdata"),
    ] {
        refused(h, input, &outdir, refusal, direct_io)?;
    }

    // osmium reads the input itself: the copy's records are the same bytes,
    // and the reference run is the one the engines' check caches.
    let order = InputOrder::of(h, pbf, &outdir)?;
    let theirs = outdir.join("osmium.osm.pbf");
    let ended = h.reference(
        &ToolRun::osmium("add-locations-to-ways.1")
            .args(&["add-locations-to-ways", "--keep-member-nodes"])
            .input(&order.reference_input, Origin::Other)
            .arg("-o")
            .output(&theirs)
            .arg("--overwrite"),
        &outdir.join("osmium.stdout"),
    )?;
    h.require_success(&ended, "osmium add-locations-to-ways")?;
    super::sort::require_declared_locations(&theirs, "osmium add-locations-to-ways")?;

    h.msg(&format!("--- pbfhogg {LABEL} ---"));
    let ours = outdir.join("pbfhogg-forced.osm.pbf");
    let ended = h.pbfhogg_discard(argv(input, &ours, "sparse", true, direct_io))?;
    h.require_output(&ended, &format!("pbfhogg {LABEL}"), &ours)?;
    let noted = ended.stderr_text().contains(FORCED_NOTE);
    h.msg(&format!(
        "  {LABEL}: {} that the input lacks indexdata {}",
        if noted { "notes" } else { "does not note" },
        if noted { "PASS" } else { "FAIL" }
    ));
    h.record(
        &format!("{LABEL} notes the missing indexdata"),
        Verdict::from_pass(noted),
    );
    let declares = pbf_frames::header(&ours, Origin::Pbfhogg)?.optional_feature("LocationsOnWays");
    h.record(
        &format!("{LABEL} output declares LocationsOnWays"),
        Verdict::from_pass(declares),
    );
    compare_outputs(
        h,
        &order,
        LABEL,
        "osmium add-locations-to-ways",
        (&ours, Use::Shared),
        &theirs,
    )?;
    let (verdict, _) = h.check_locations(LABEL, &ours, true)?;
    h.record(&format!("{LABEL} inline locations"), verdict);

    let mut claim = "on input shown to carry no indexdata, sparse and external refused without \
                     --force, naming it; with it, sparse's osmium-decoded records and inline \
                     coordinates match osmium's and pass pbfhogg check --locations --agreement"
        .to_owned();
    if !order.sorted {
        claim.push_str(" (compared through osmium-sorted copies)");
        if indexed {
            // The sorted copies hide the order the output came in, which is
            // to be the input's, as the indexed route keeps it.
            let kept = outdir.join("pbfhogg-indexed.osm.pbf");
            let ended = h.pbfhogg_discard(argv(pbf, &kept, "sparse", false, direct_io))?;
            h.require_output(&ended, "pbfhogg add-locations-to-ways", &kept)?;
            let listing = listing_beside(&kept);
            let merged = opl_compare::compare_sequence(
                h,
                (&ours, Origin::Pbfhogg),
                (&kept, Origin::Pbfhogg),
                &listing,
                Policy::FULL,
                |_| {},
            )?;
            if !merged.identical() {
                h.replay_listing(&listing)?;
            }
            h.record(
                &format!("{LABEL} records in the indexed run's order"),
                Verdict::from_pass(merged.identical()),
            );
            claim.push_str("; its records come in the order the indexed route keeps");
        }
    }
    Ok(Some(claim))
}
