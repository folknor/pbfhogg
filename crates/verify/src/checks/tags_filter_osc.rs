//! Verify: tags-filter --input-kind osc - pbfhogg's change-file filter
//! against `osmium tags-filter -R` on osmium's reading of the same file.
//! The pbfhogg runs read the original OSC so both job modes exercise the
//! filter's own input handling.
//!
//! osmium's tags-filter takes no change file (it writes actions from
//! versions, and without `-R` follows references), but with `-R` it is a
//! pure predicate on each object's own tags, in input order, and its manual
//! admits it on a file of several versions per object under `-R`, which is
//! what osmium's OPL of a change file is. So the reference runs on that OPL
//! (the content side of the input's change listing,
//! [`crate::verify_change_listing`]) with the expressions, and the expected
//! output is built from the input listing in lockstep with osmium's: a
//! create or modify is kept exactly when it is osmium's next line (identical
//! lines get identical decisions, so taking the first match is exact),
//! every deletion is kept (a delete, and a create or modify that says
//! `visible="false"`, which an apply takes for one), and osmium's output must be
//! used up. pbfhogg's
//! output must then be those changes in input order, each with its input
//! action, compared record for record with a delete held to its input body,
//! as pbfhogg and osmium write it. Order is the claim: an apply lets the
//! later of two equal-version changes win, so a regrouped stream can change
//! an object's final state. The
//! cases are the given change file's, so how many bodied deletes are
//! checked depends on it. A
//! `--jobs 1` run must write the same content as the automatic one, which
//! pbfhogg promises at any `-j`.

use std::fs::File;
use std::io::{BufRead, BufReader, BufWriter, Write};
use std::path::Path;

use crate::argv::PbfArgv;
use crate::error::Error;
use crate::harness::{Harness, Verdict};
use crate::osc::OscAction;
use crate::reference::{Origin, ToolRun};
use crate::verify_change_listing::{self as listing, ListingReader};

/// Each case's directory name and its expressions.
const CASES: &[(&str, &[&str])] = &[
    ("highway-primary", &["highway=primary"]),
    ("amenity-restaurant", &["amenity=restaurant"]),
    ("w-highway-primary", &["w/highway=primary"]),
    ("n-amenity-r-route", &["n/amenity", "r/type=route"]),
];

/// What the expected outputs held, over every case.
#[derive(Default)]
pub(super) struct Kept {
    creates: u64,
    modifies: u64,
    /// Creates and modifies kept as deletions, not in the two counts above.
    hidden: u64,
    deletes: u64,
    /// Deletes osmium's filter matched too (a delete carrying its old tags).
    matched_deletes: u64,
    deletes_with_body: u64,
}

impl Kept {
    /// Creates, modifies, hidden creates and modifies, and deletes.
    pub(super) fn counts(&self) -> [u64; 4] {
        [self.creates, self.modifies, self.hidden, self.deletes]
    }
}

/// Build the expected listing of one case at `dir/expected.changes`.
pub(super) fn expected(
    input: &Path,
    osmium: &Path,
    dir: &Path,
    kept: &mut Kept,
) -> Result<(), Error> {
    let mut writer = BufWriter::new(File::create(dir.join("expected.changes"))?);
    let mut reader = ListingReader::open(input)?;
    let mut matches = BufReader::new(File::open(osmium)?);
    let mut next = String::new();
    let mut read_next = |next: &mut String| -> Result<(), Error> {
        next.clear();
        matches.read_line(next)?;
        if !next.is_empty() && !next.ends_with('\n') {
            return Err(Error::Failed(format!(
                "{} ends inside a line",
                osmium.display()
            )));
        }
        Ok(())
    };
    read_next(&mut next)?;
    while let Some((_, change)) = reader.next_record()? {
        let matched = next.strip_suffix('\n') == Some(change.opl.as_str());
        if matched {
            read_next(&mut next)?;
        }
        // Decided only now: a hidden record that osmium keeps too has used up
        // its line above.
        let hidden = change.meta.visible.as_deref() == Some("false");
        let keep = match change.action {
            OscAction::Delete => {
                kept.deletes += 1;
                kept.matched_deletes += u64::from(matched);
                kept.deletes_with_body += u64::from(change.has_body());
                true
            }
            OscAction::Create | OscAction::Modify if hidden => {
                kept.hidden += 1;
                true
            }
            OscAction::Create => {
                kept.creates += u64::from(matched);
                matched
            }
            OscAction::Modify => {
                kept.modifies += u64::from(matched);
                matched
            }
        };
        if keep {
            writer.write_all(change.record().as_bytes())?;
        }
    }
    if !next.is_empty() {
        return Err(Error::Failed(format!(
            "osmium tags-filter kept {:?}, which is no change of the input past where the \
             lockstep reached",
            next.trim_end()
        )));
    }
    writer.flush()?;
    Ok(())
}

/// Cross-validate `pbfhogg tags-filter --input-kind osc` on the change file
/// `osc`.
pub fn run(harness: &mut Harness, osc: &Path) -> Result<Option<String>, Error> {
    let outdir = harness.subdir("tags-filter-osc")?;
    harness.msg("=== verify tags-filter --input-kind osc ===");
    harness.msg(&format!("  input: {}", osc.display()));
    let input = listing::listing(harness, (osc, Origin::Other), &outdir, "input")?;
    let mut kept = Kept::default();

    // Reusing the untyped highway matches only saves the typed case's
    // input scan. Germany daily replay on bygg at 1462b002 took about
    // 18-20 ms per expression. Each case
    // replays the original listing to judge action order and all deletes.
    for (name, expressions) in CASES {
        let what = format!("tags-filter --input-kind osc {}", expressions.join(" "));
        harness.msg(&format!("--- {what} ---"));
        let dir = outdir.join(name);
        std::fs::create_dir(&dir)?;

        let osmium_out = dir.join("osmium.opl");
        let captured = harness.reference(
            &ToolRun::osmium("tags-filter-osc.1")
                .arg("tags-filter")
                .input(&input.opl, Origin::Other)
                .args(expressions)
                .args(&["-R", "-F", "opl", "-f", "opl", "-o"])
                .output(&osmium_out)
                .arg("--overwrite"),
            &dir.join("osmium.stdout"),
        )?;
        harness.require_success(&captured, "osmium tags-filter -R")?;
        expected(&input.path, &osmium_out, &dir, &mut kept)?;

        let argv = |out: &Path, jobs: bool| -> Result<PbfArgv, Error> {
            Ok(PbfArgv::new("tags-filter")
                .arg("--input-kind")
                .arg("osc")
                .input(osc)
                .args_from(expressions.iter().copied())
                .output(out)
                .arg_if(jobs, "--jobs")
                .arg_if(jobs, "1"))
        };
        let out = dir.join("pbfhogg.osc.gz");
        let captured = harness.pbfhogg_discard(argv(&out, false)?)?;
        harness.require_success(&captured, "pbfhogg tags-filter --input-kind osc")?;
        let actual = listing::listing(harness, (&out, Origin::Pbfhogg), &dir, "pbfhogg")?;
        let cmp = listing::compare(&dir.join("expected.changes"), &actual.path)?;
        cmp.report(
            harness,
            &format!("{what} as osmium's selection, deletions kept"),
        );
        harness.record(&what, Verdict::from_pass(cmp.is_equal()));

        let serial = dir.join("pbfhogg-j1.osc");
        let captured = harness.pbfhogg_discard(argv(&serial, true)?)?;
        harness.require_success(&captured, "pbfhogg tags-filter --input-kind osc --jobs 1")?;
        match listing::same_content(&out, &serial)? {
            None => harness.msg(&format!("  {what} --jobs 1: same content PASS")),
            Some(why) => {
                harness.msg(&format!("  {what} --jobs 1: {why} FAIL"));
                harness.fail(format!("{what} --jobs 1 content differs: {why}"));
            }
        }
    }

    let cases = CASES
        .iter()
        .map(|(_, e)| e.join(" "))
        .collect::<Vec<_>>()
        .join(", ");
    Ok(Some(format!(
        "for {cases}: every delete and every create or modify with visible=false kept, and \
         each other create and modify kept exactly when osmium tags-filter -R keeps it from osmium's reading of the change file, every kept change \
         in input order, comparing action \
         labels, metadata attributes (an empty visible held to be omitted, any other empty \
         one kept) and osmium's decoding \
         record for record, a delete held to its input body, section boundaries not compared, \
         --jobs 1 as the automatic workers; over the cases {} creates, {} modifies, {} \
         hidden creates or modifies and {} deletes kept, {} of the deletes matched by osmium's filter and {} bodied deletes \
         checked",
        kept.creates,
        kept.modifies,
        kept.hidden,
        kept.deletes,
        kept.matched_deletes,
        kept.deletes_with_body
    )))
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]
    use super::*;
    use crate::osc::OscAction::{Create, Delete, Modify};
    use crate::osc::{OscKind, OscMeta};
    use crate::verify_change_listing::Change;

    #[test]
    fn osc_filter_expected_keeps_deletes_and_selected_changes_in_input_order() {
        let scratch = pbfhogg_test_scratch::scratch();
        let dir = scratch.path();
        let change = |action, kind, id, visible: Option<&str>, opl: &str| Change {
            action,
            kind,
            id,
            meta: OscMeta {
                visible: visible.map(String::from),
                ..OscMeta::default()
            },
            opl: opl.into(),
        };
        let (node, way) = (OscKind::Node, OscKind::Way);
        let (hidden, visible) = (Some("false"), Some("true"));
        let changes = [
            change(Modify, way, 2, None, "w2 v0 N1 T"),
            change(Delete, node, 3, None, "n3 v0 x y T"),
            change(Create, node, 1, None, "n1 v0 x1 y2 Tamenity=restaurant"),
            change(Modify, node, 4, None, "n4 v0 x1 y2 T"),
            change(Delete, way, 5, None, "w5 v0 N1 Thighway=primary"),
            // Hidden, one that osmium keeps too and one that it does not.
            change(Modify, node, 6, hidden, "n6 v0 dD x y Tamenity=restaurant"),
            change(Create, node, 7, hidden, "n7 v0 dD x y T"),
            change(Modify, node, 8, visible, "n8 v0 dV x1 y2 T"),
            change(Create, node, 9, None, "n9 v0 x1 y2 Tamenity=restaurant"),
        ];
        let input = dir.join("input.changes");
        std::fs::write(
            &input,
            changes.iter().map(Change::record).collect::<String>(),
        )
        .unwrap();
        let matches = dir.join("matched.opl");
        std::fs::write(
            &matches,
            format!(
                "{}\n{}\n{}\n{}\n{}\n",
                changes[0].opl, changes[2].opl, changes[4].opl, changes[5].opl, changes[8].opl
            ),
        )
        .unwrap();
        let mut kept = Kept::default();
        expected(&input, &matches, dir, &mut kept).unwrap();
        let actual = std::fs::read_to_string(dir.join("expected.changes")).unwrap();
        assert_eq!(
            actual,
            [0, 1, 2, 4, 5, 6, 8]
                .iter()
                .map(|i| changes[*i].record())
                .collect::<String>()
        );
        assert_eq!(
            (
                kept.creates,
                kept.modifies,
                kept.hidden,
                kept.deletes,
                kept.matched_deletes,
                kept.deletes_with_body
            ),
            (2, 1, 2, 2, 1, 1)
        );
        std::fs::write(&matches, "n99 v0 T\n").unwrap();
        crate::test_support::refused(
            expected(&input, &matches, dir, &mut Kept::default()),
            "which is no change of the input",
        );
        std::fs::write(&matches, "n99 v0 T").unwrap();
        crate::test_support::refused(
            expected(&input, &matches, dir, &mut Kept::default()),
            "matched.opl ends inside a line",
        );
    }
}
