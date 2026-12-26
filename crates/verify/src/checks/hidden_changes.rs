//! Verify: hidden-changes - a create or modify with `visible="false"`, which
//! deletes, through `apply-changes`, through `tags-filter --input-kind osc`,
//! and through the second and then the first.
//!
//! The change files looked at so far hold no such change, so the checks on a
//! dataset's OSC cannot be relied on to judge one. The fixtures here are fixed and small. Per change file:
//!
//! 1. `apply-changes` of the file must write what the change model
//!    ([`super::apply_model`]) predicts for a base the verifier reads whole,
//!    and osmium's output is held to the model beside it.
//! 2. The filtered file must be the changes `osmium tags-filter -R` selects
//!    and every deletion, hidden ones included, in input order.
//! 3. `apply-changes` of the filtered file must write what the model
//!    predicts from the changes *expected* of the filter, never from the
//!    file it wrote: a fault of the filter then fails both obligations
//!    instead of becoming the expectation of the second.
//! 4. An object the whole file deletes stays deleted after the filter.
//!
//! The filter can turn a file apply-changes takes into one it refuses, by
//! dropping the later claim that made an earlier one harmless; the second
//! fixture is that, and there the refusal is the expected answer.
//!
//! No fixture test drives this run with fake tools, by design: it judges real
//! runs on real files, and its parts are tested where they live.

use std::path::{Path, PathBuf};

use super::apply_changes;
use super::apply_model::Model;
use super::tags_filter_osc::{self, Kept};
use crate::argv::PbfArgv;
use crate::error::Error;
use crate::harness::{Harness, Verdict};
use crate::opl_compare::{self, Policy, parse_key, rank};
use crate::osc::OscChange;
use crate::pbf_frames;
use crate::reference::{Origin, ToolRun};
use crate::verify_change_listing::{self as listing, ListingReader};

const EXPRESSION: &str = "amenity=cafe";

struct Fixture {
    name: &'static str,
    base: &'static str,
    /// The body of the `<osmChange>`.
    changes: &'static str,
    /// Changes hidden, kept only as deletions and dropped, as the fixture
    /// was drawn: creates, modifies, hidden and deletes expected of the
    /// filter.
    kept: [u64; 4],
    /// Whether apply-changes must refuse the filtered file.
    refused: bool,
}

const FIXTURES: [Fixture; 2] = [
    Fixture {
        name: "deletions",
        base: "\
n1 v1 dV c1 t2020-01-01T00:00:00Z i1 ua Tamenity=cafe x1 y1
n2 v1 dV c1 t2020-01-01T00:00:00Z i1 ua T x2 y2
n3 v1 dV c1 t2020-01-01T00:00:00Z i1 ua T x3 y3
n4 v1 dV c1 t2020-01-01T00:00:00Z i1 ua T x4 y4
n5 v1 dV c1 t2020-01-01T00:00:00Z i1 ua T x5 y5
n6 v1 dV c1 t2020-01-01T00:00:00Z i1 ua T x6 y6
w10 v1 dV c1 t2020-01-01T00:00:00Z i1 ua Thighway=path Nn1,n2
w11 v1 dV c1 t2020-01-01T00:00:00Z i1 ua Thighway=path Nn2,n1
r20 v1 dV c1 t2020-01-01T00:00:00Z i1 ua Ttype=route Mw10@
",
        // n1 hidden and matching, n2 hidden and not; n3 hidden then back
        // and matching, n4 hidden then back and not (so the filter leaves
        // the deletion), n5 changed then hidden; n6 is untouched; n7 never
        // was in the base, n8 and n9 are created hidden, n9 matching; w10 and r20 are the other
        // kinds, w11 a plain delete.
        changes: r#"
<modify>
<node id="1" version="2" timestamp="2020-01-02T00:00:00Z" uid="1" user="a" changeset="2" visible="false" lat="1" lon="1"><tag k="amenity" v="cafe"/></node>
<node id="2" version="2" timestamp="2020-01-02T00:00:00Z" uid="1" user="a" changeset="2" visible="false" lat="2" lon="2"/>
<node id="3" version="2" timestamp="2020-01-02T00:00:00Z" uid="1" user="a" changeset="2" visible="false" lat="3" lon="3"/>
<node id="3" version="3" timestamp="2020-01-03T00:00:00Z" uid="1" user="a" changeset="3" visible="true" lat="3.5" lon="3.5"><tag k="amenity" v="cafe"/></node>
<node id="4" version="2" timestamp="2020-01-02T00:00:00Z" uid="1" user="a" changeset="2" visible="false" lat="4" lon="4"/>
<node id="4" version="3" timestamp="2020-01-03T00:00:00Z" uid="1" user="a" changeset="3" lat="4.5" lon="4.5"><tag k="shop" v="tea"/></node>
<node id="5" version="2" timestamp="2020-01-02T00:00:00Z" uid="1" user="a" changeset="2" lat="5.5" lon="5.5"><tag k="amenity" v="cafe"/></node>
<node id="5" version="3" timestamp="2020-01-03T00:00:00Z" uid="1" user="a" changeset="3" visible="false" lat="5.5" lon="5.5"/>
</modify>
<create>
<node id="7" version="1" timestamp="2020-01-02T00:00:00Z" uid="1" user="a" changeset="2" lat="7" lon="7"><tag k="amenity" v="cafe"/></node>
<node id="8" version="1" timestamp="2020-01-02T00:00:00Z" uid="1" user="a" changeset="2" visible="false" lat="8" lon="8"/>
<node id="9" version="1" timestamp="2020-01-02T00:00:00Z" uid="1" user="a" changeset="2" visible="false" lat="9" lon="9"><tag k="amenity" v="cafe"/></node>
</create>
<modify>
<way id="10" version="2" timestamp="2020-01-02T00:00:00Z" uid="1" user="a" changeset="2" visible="false"><nd ref="1"/><tag k="highway" v="path"/></way>
<relation id="20" version="2" timestamp="2020-01-02T00:00:00Z" uid="1" user="a" changeset="2" visible="false"><tag k="type" v="route"/></relation>
</modify>
<delete>
<way id="11" version="2" timestamp="2020-01-02T00:00:00Z" uid="1" user="a" changeset="2"/>
</delete>
"#,
        kept: [1, 2, 9, 1],
        refused: false,
    },
    Fixture {
        name: "claims",
        base: "n1 v10 dV c1 t2020-01-01T00:00:00Z i1 ua T x1 y1\n",
        // The whole file ends above the base's version. The filter drops
        // the change that does, and the hidden one left claims below it.
        changes: r#"
<modify>
<node id="1" version="9" timestamp="2020-01-02T00:00:00Z" uid="1" user="a" changeset="2" visible="false" lat="1" lon="1"/>
<node id="1" version="11" timestamp="2020-01-03T00:00:00Z" uid="1" user="a" changeset="3" lat="1.5" lon="1.5"/>
</modify>
"#,
        kept: [0, 0, 1, 0],
        refused: true,
    },
];

/// The model of the changes listed at `changes` over the whole base decoded
/// at `base`.
fn model(changes: &Path, base: &str) -> Result<Model, Error> {
    let mut entries = Vec::new();
    let mut lines = Vec::new();
    let mut reader = ListingReader::open(changes)?;
    while let Some((_, change)) = reader.next_record()? {
        entries.push(OscChange {
            action: change.action,
            kind: change.kind,
            id: change.id,
            meta: change.meta,
        });
        lines.push(change.opl.into_bytes());
    }
    let mut model = Model::build(&entries, lines.into_iter().map(Ok))?;
    for line in base.lines() {
        model.add_base(line.as_bytes().to_vec())?;
    }
    Ok(model)
}

/// The base decoded at `base` with `model`'s changes made, in object order.
fn applied(model: &Model, base: &str) -> Result<String, Error> {
    let mut records = Vec::new();
    for line in base.lines() {
        let key = parse_key(line.as_bytes()).map_err(Error::tool)?;
        if !model.touches(key) {
            records.push((key, line.as_bytes().to_vec()));
        }
    }
    for (key, record, _) in model.expectations(false) {
        if let Some(record) = record {
            records.push((key, record.to_vec()));
        }
    }
    records.sort_by_key(|(key, _)| rank(*key));
    let mut out = String::new();
    for (_, record) in records {
        out.push_str(&String::from_utf8(record).map_err(|e| Error::tool(e.to_string()))?);
        out.push('\n');
    }
    Ok(out)
}

/// Objects `model` leaves out, touched ones only.
fn removed(model: &Model) -> Vec<(usize, i64)> {
    model
        .expectations(false)
        .into_iter()
        .filter(|(_, record, _)| record.is_none())
        .map(|(key, ..)| key)
        .collect()
}

struct Files {
    dir: PathBuf,
    base: PathBuf,
    base_opl: String,
    osc: PathBuf,
}

fn files(h: &mut Harness, outdir: &Path, fixture: &Fixture) -> Result<Files, Error> {
    let dir = outdir.join(fixture.name);
    std::fs::create_dir(&dir)?;
    let source = dir.join("base.opl");
    std::fs::write(&source, fixture.base)?;
    let plain = dir.join("base-unindexed.osm.pbf");
    let ended = h.reference(
        &ToolRun::osmium("hidden-changes-base.1")
            .arg("cat")
            .input(&source, Origin::Other)
            .args(&["-f", "pbf", "--output-header=sorting=Type_then_ID", "-o"])
            .output(&plain)
            .arg("--overwrite"),
        &dir.join("base.stdout"),
    )?;
    h.require_success(&ended, "osmium cat (hidden-changes base)")?;
    let base = dir.join("base.osm.pbf");
    let ended = h.pbfhogg_discard(PbfArgv::new("cat").input(&plain).output(&base))?;
    h.require_output(&ended, "pbfhogg cat (hidden-changes base)", &base)?;
    if !pbf_frames::header(&base, Origin::Pbfhogg)?.optional_sorted() {
        return Err(Error::tool("the hidden-changes base claims no order"));
    }
    let base_opl = opl_compare::decoded(
        h,
        (&base, Origin::Pbfhogg),
        Policy::NO_LOCATIONS,
        |_, opl| Ok(std::fs::read_to_string(opl)?),
    )?;
    let osc = dir.join("changes.osc");
    std::fs::write(
        &osc,
        format!(
            "<?xml version='1.0' encoding='UTF-8'?>\n<osmChange version=\"0.6\">{}</osmChange>\n",
            fixture.changes
        ),
    )?;
    Ok(Files {
        dir,
        base,
        base_opl,
        osc,
    })
}

/// Apply `osc` to the base and hold the result to `model`, a refusal
/// included. Returns the output unless it refused.
fn apply(
    h: &mut Harness,
    files: &Files,
    (what, osc): (&str, &Path),
    model: &Model,
    direct_io: bool,
) -> Result<Option<PathBuf>, Error> {
    let stem = what.replace(' ', "-");
    let out = files.dir.join(format!("{stem}.osm.pbf"));
    let argv = crate::argv::apply_changes(&files.base, osc, &out).arg_if(direct_io, "--direct-io");
    if let Some(why) = model.refusal() {
        apply_changes::expect_version_refusal(h, argv, &out, &why)?;
        return Ok(None);
    }
    let ended = h.pbfhogg_discard(argv)?;
    h.require_output(&ended, "pbfhogg apply-changes", &out)?;
    let expected = files.dir.join(format!("{stem}.expected.opl"));
    std::fs::write(&expected, applied(model, &files.base_opl)?)?;
    let listing = files.dir.join(format!("{stem}.diff.txt"));
    let merged = opl_compare::compare_with_opl(
        h,
        (&out, Origin::Pbfhogg),
        &expected,
        &listing,
        Policy::NO_LOCATIONS,
    )?;
    if !merged.identical() {
        h.replay_listing(&listing)?;
    }
    h.msg(&format!(
        "  apply-changes of {what} {}",
        if merged.identical() { "PASS" } else { "FAIL" }
    ));
    h.record(
        &format!("apply-changes of {what}"),
        Verdict::from_pass(merged.identical()),
    );
    Ok(Some(out))
}

fn judge(h: &mut Harness, outdir: &Path, fixture: &Fixture, direct_io: bool) -> Result<(), Error> {
    let name = fixture.name;
    h.msg(&format!("--- hidden changes: {name} ---"));
    let files = files(h, outdir, fixture)?;
    let input = listing::listing(h, (&files.osc, Origin::Other), &files.dir, "input")?;

    // The whole file.
    let whole = model(&input.path, &files.base_opl)?;
    let what = format!("the {name} file");
    let Some(ours) = apply(h, &files, (&what, &files.osc), &whole, direct_io)? else {
        return Err(Error::Tool(format!(
            "the {name} fixture is one apply-changes refuses before any filter"
        )));
    };
    let theirs = files.dir.join("osmium.osm.pbf");
    let ended = h.reference(
        &ToolRun::osmium("apply-changes.1")
            .arg("apply-changes")
            .input(&files.base, Origin::Pbfhogg)
            .input(&files.osc, Origin::Other)
            .arg("-o")
            .output(&theirs)
            .arg("--overwrite"),
        &files.dir.join("osmium.stdout"),
    )?;
    h.require_success(&ended, "osmium apply-changes")?;
    apply_changes::judge_elements(h, &whole, &ours, &theirs, &files.dir, false)?;

    // The filter, as verify tags-filter --input-kind osc judges it.
    let matched = files.dir.join("osmium-matched.opl");
    let ended = h.reference(
        &ToolRun::osmium("tags-filter-osc.1")
            .arg("tags-filter")
            .input(&input.opl, Origin::Other)
            .arg(EXPRESSION)
            .args(&["-R", "-F", "opl", "-f", "opl", "-o"])
            .output(&matched)
            .arg("--overwrite"),
        &files.dir.join("osmium-matched.stdout"),
    )?;
    h.require_success(&ended, "osmium tags-filter -R")?;
    let mut kept = Kept::default();
    tags_filter_osc::expected(&input.path, &matched, &files.dir, &mut kept)?;
    if kept.counts() != fixture.kept {
        return Err(Error::Tool(format!(
            "the {name} fixture leaves {:?} creates, modifies, hidden changes and deletes, where \
             it was drawn to leave {:?}",
            kept.counts(),
            fixture.kept
        )));
    }
    let expected = files.dir.join("expected.changes");
    let filtered = files.dir.join("filtered.osc");
    let ended = h.pbfhogg_discard(
        PbfArgv::new("tags-filter")
            .arg("--input-kind")
            .arg("osc")
            .input(&files.osc)
            .arg(EXPRESSION)
            .output(&filtered),
    )?;
    h.require_output(&ended, "pbfhogg tags-filter --input-kind osc", &filtered)?;
    let actual = listing::listing(h, (&filtered, Origin::Pbfhogg), &files.dir, "filtered")?;
    let cmp = listing::compare(&expected, &actual.path)?;
    let what = format!("tags-filter of the {name} file");
    cmp.report(h, &what);
    h.record(&what, Verdict::from_pass(cmp.is_equal()));

    // The filtered file, by what the filter had to leave.
    let after = model(&expected, &files.base_opl)?;
    if after.refusal().is_some() != fixture.refused {
        return Err(Error::Tool(format!(
            "the model answers {:?} for the filtered {name} fixture, which was drawn {}to be \
             refused",
            after.refusal(),
            if fixture.refused { "" } else { "not " }
        )));
    }
    if !fixture.refused {
        let left = removed(&after);
        if let Some(back) = removed(&whole).iter().find(|key| !left.contains(key)) {
            return Err(Error::Tool(format!(
                "the filter's expected changes bring back {back:?}, which the whole file deletes"
            )));
        }
    }
    let what = format!("the filtered {name} file");
    apply(h, &files, (&what, &filtered), &after, direct_io)?;
    Ok(())
}

pub fn run(h: &mut Harness, direct_io: bool) -> Result<Option<String>, Error> {
    let outdir = h.subdir("hidden-changes")?;
    h.msg("=== verify hidden changes ===");
    for fixture in &FIXTURES {
        judge(h, &outdir, fixture, direct_io)?;
    }
    Ok(Some(
        "on fixed fixtures, creates and modifies with visible=false (matching the filter and \
         not, before and after a visible one, of an object the base lacks, of every kind) delete \
         under apply-changes as the change model says, beside osmium; the OSC tags-filter keeps \
         them all; applying what it wrote gives what the model says of the changes expected of \
         it, the version regression a filter can cause refused"
            .to_owned(),
    ))
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]
    use super::*;
    use crate::osc::{OscAction, OscKind, OscMeta};
    use crate::verify_change_listing::Change;

    #[test]
    fn the_expected_output_replaces_touched_objects_and_keeps_the_rest_in_order() {
        const T: &str = "t2020-01-01T00:00:00Z i1 ua T";
        let dir = pbfhogg_test_scratch::scratch();
        let path = dir.path().join("x.changes");
        let change = |id, visible: &str, opl: String| Change {
            action: OscAction::Modify,
            kind: OscKind::Node,
            id,
            meta: OscMeta {
                version: Some(2),
                visible: Some(visible.into()),
                ..OscMeta::default()
            },
            opl,
        };
        let changes = [
            change(3, "true", format!("n3 v2 dV c1 {T} x9 y9")),
            change(1, "false", format!("n1 v2 dD c1 {T} x y")),
            change(5, "true", format!("n5 v2 dV c1 {T} x5 y5")),
        ];
        std::fs::write(
            &path,
            changes.iter().map(Change::record).collect::<String>(),
        )
        .unwrap();
        let base = format!(
            "n1 v1 dV c1 {T} x1 y1\nn2 v1 dV c1 {T} x2 y2\nn3 v1 dV c1 {T} x3 y3\n\
             w1 v1 dV c1 {T} Nn2\n"
        );
        let model = model(&path, &base).unwrap();
        assert_eq!(model.refusal(), None);
        assert_eq!(removed(&model), [(0, 1)]);
        assert_eq!(
            applied(&model, &base).unwrap(),
            format!(
                "n2 v1 dV c1 {T} x2 y2\nn3 v2 dV c1 {T} x9 y9\nn5 v2 dV c1 {T} x5 y5\n\
                 w1 v1 dV c1 {T} Nn2\n"
            )
        );
    }
}
