//! A strict reader for pbfhogg's diff summary counts, and the fallback note
//! both diff formats print on stderr.

/// The worker count every judged diff and `diff --format osc` run passes.
/// pbfhogg prints its sequential-fallback note only when more than one
/// worker was asked for, and an automatic count resolves to one on a
/// one-core host, so a fixed count above one makes the note's presence or
/// absence mean the same on every host. The engine is chosen by indexdata
/// alone, never by the worker count, so no engine goes unexercised.
pub(crate) const JOBS: &str = "2";

/// The line pbfhogg prints, at `-j` above one, when an input lacking
/// indexdata sends a diff or derive to its sequential element stream
/// (`crates/lib/src/commands/diff/mod.rs` `compare`, `derive.rs`
/// `derive_changes_to`). Both formats print the same line.
const FALLBACK_NOTE: &str = "Note: Using sequential comparison: missing indexdata";

/// Whether a run's stderr carries the sequential-fallback note, as a whole
/// line. This confirms the indexdata predicate that selects the engine, not
/// entry into the engine itself. A reworded note fails a run that must carry
/// it rather than passing; a path holding a newline could only add a line.
pub(crate) fn fallback_note(stderr: &str) -> bool {
    stderr.lines().any(|l| l == FALLBACK_NOTE)
}

/// Record whether a run's fallback note is as its inputs predict: present
/// on a pair stripped of indexdata, absent on an indexed pair. Output
/// parity between the two pairs holds whichever engine ran, so it cannot
/// show the stripped run took the fallback or the indexed run did not.
pub(crate) fn record_fallback_note(
    harness: &mut crate::harness::Harness,
    label: &str,
    stripped: bool,
    note: bool,
) {
    let ok = note == stripped;
    let say = |present: bool| if present { "present" } else { "absent" };
    harness.msg(&format!(
        "  {label}: fallback note {} (expected {}) {}",
        say(note),
        say(stripped),
        if ok { "PASS" } else { "FAIL" }
    ));
    harness.record(
        &format!(
            "{label} fallback note {} where its inputs predict it {}",
            say(note),
            say(stripped)
        ),
        crate::harness::Verdict::from_pass(ok),
    );
}

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Counts {
    pub created: u64,
    pub modified: u64,
    pub deleted: u64,
    pub common: u64,
}

/// What a summary says: what pbfhogg counted, and apart from it the common
/// elements that it took from the indexdata of blobs it skipped, where the
/// summary has a line for them.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Summary {
    pub counted: Counts,
    pub skipped: Option<u64>,
}

impl Summary {
    /// Whether the summary gives the expected counts. The two kinds of common
    /// elements together are the expected ones, and a run on files without
    /// indexdata (`stripped`) has nothing to skip a blob by.
    pub(crate) fn agrees(&self, expected: &Counts, stripped: bool) -> bool {
        let counted = Counts {
            common: expected.common,
            ..self.counted
        };
        counted == *expected
            && !(stripped && self.skipped.is_some())
            && expected.common.checked_sub(self.counted.common) == Some(self.skipped.unwrap_or(0))
    }
}

/// The one summary in `text`. `None` if there is none or a second one, or if
/// the line for skipped blobs is malformed or anywhere but right after it.
pub(crate) fn parse_pbfhogg_summary(text: &str) -> Option<Summary> {
    let mut found: Option<Summary> = None;
    let mut after_summary = false;
    for line in text.lines() {
        if line.starts_with(SKIPPED_START) {
            let summary = found.as_mut().filter(|_| after_summary)?;
            summary.skipped = Some(parse_skipped_line(line)?);
            after_summary = false;
            continue;
        }
        after_summary = false;
        if let Some(counted) = parse_summary_line(line) {
            if found.is_some() {
                return None;
            }
            found = Some(Summary {
                counted,
                skipped: None,
            });
            after_summary = true;
        }
    }
    found
}

/// How the line for skipped blobs starts, and nothing else on stderr.
const SKIPPED_START: &str = "  plus ";

/// pbfhogg leaves the line out where it has no number for it.
fn parse_skipped_line(line: &str) -> Option<u64> {
    number(line.strip_prefix(SKIPPED_START)?.strip_suffix(
        " common elements in blob pairs skipped without decoding, per their indexdata \
         (unverified)",
    )?)
    .filter(|&n| n > 0)
}

fn number(text: &str) -> Option<u64> {
    (!text.is_empty() && text.bytes().all(|b| b.is_ascii_digit()))
        .then(|| text.parse().ok())
        .flatten()
}

fn parse_summary_line(line: &str) -> Option<Counts> {
    if let Some(rest) = line.strip_prefix("No differences in what was compared (") {
        let common = number(rest.strip_suffix(" common elements counted)")?)?;
        return Some(Counts {
            common,
            ..Counts::default()
        });
    }
    let (total, rest) = line.split_once(" differences: ")?;
    let (created, rest) = rest.split_once(" created, ")?;
    let (modified, rest) = rest.split_once(" modified, ")?;
    let (deleted, rest) = rest.split_once(" deleted (")?;
    let counts = Counts {
        created: number(created)?,
        modified: number(modified)?,
        deleted: number(deleted)?,
        common: number(rest.strip_suffix(" common elements counted)")?)?,
    };
    let total = number(total)?;
    (total > 0
        && Some(total)
            == counts
                .created
                .checked_add(counts.modified)?
                .checked_add(counts.deleted))
    .then_some(counts)
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]
    use super::*;

    #[test]
    fn pbfhogg_summaries_parse_strictly() {
        const NONE: &str = "No differences in what was compared (1 common elements counted)";
        let plus = |n: &str| {
            format!(
                "  plus {n} common elements in blob pairs skipped without decoding, per their \
                 indexdata (unverified)"
            )
        };
        let counted = Counts {
            created: 5589,
            modified: 3489,
            deleted: 1243,
            common: 7550,
        };
        let some = "note: something\n10321 differences: 5589 created, 3489 modified, 1243 deleted \
                    (7550 common elements counted)\n";
        assert_eq!(
            parse_pbfhogg_summary(some),
            Some(Summary {
                counted,
                skipped: None
            })
        );
        assert_eq!(
            parse_pbfhogg_summary(&format!("{some}{}\nnote: more\n", plus("59140000"))),
            Some(Summary {
                counted,
                skipped: Some(59_140_000)
            })
        );
        assert_eq!(
            parse_pbfhogg_summary(NONE),
            Some(Summary {
                counted: Counts {
                    common: 1,
                    ..Counts::default()
                },
                skipped: None
            })
        );
        let line = plus("3");
        for text in [
            "10 differences: 5 created, 3 modified, 1 deleted (5 common elements counted)",
            "0 differences: 0 created, 0 modified, 0 deleted (5 common elements counted)",
            "Files are identical (1 common elements)",
            "",
            &format!("{NONE}\n{NONE}"),
            // The line alone, before its summary, apart from it, and twice.
            &line,
            &format!("{line}\n{NONE}"),
            &format!("{NONE}\nnote\n{line}"),
            &format!("{NONE}\n{line}\n{line}"),
            &format!("{NONE}\n{line} or so"),
            &format!("{NONE}\n{}", plus("0")),
            &format!("{NONE}\n{}", plus("x")),
            &format!("{NONE}\n{}", plus("99999999999999999999")),
        ] {
            assert_eq!(parse_pbfhogg_summary(text), None, "{text}");
        }
    }

    #[test]
    fn a_summary_agrees_in_every_count() {
        let expected = Counts {
            created: 1,
            modified: 2,
            deleted: 3,
            common: 10,
        };
        let summary = |common, skipped| Summary {
            counted: Counts { common, ..expected },
            skipped,
        };
        for (summary, indexed, stripped) in [
            (summary(10, None), true, true),
            (summary(4, Some(6)), true, false),
            (summary(4, None), false, false),
            (summary(4, Some(5)), false, false),
            (summary(11, None), false, false),
            (summary(10, Some(u64::MAX)), false, false),
        ] {
            assert_eq!(summary.agrees(&expected, false), indexed, "{summary:?}");
            assert_eq!(summary.agrees(&expected, true), stripped, "{summary:?}");
        }
        let mut other = summary(10, None);
        other.counted.modified += 1;
        assert!(!other.agrees(&expected, false));
    }

    #[test]
    fn the_fallback_note_is_one_exact_line() {
        assert!(fallback_note(&format!(
            "{FALLBACK_NOTE}\n1 differences: x\n"
        )));
        assert!(fallback_note(&format!("a\n{FALLBACK_NOTE}")));
        for text in [
            "",
            "Note: Using sequential comparison",
            "Note: Using sequential comparison: missing indexdata (old)",
            " Note: Using sequential comparison: missing indexdata",
            "Using sequential comparison: missing indexdata",
        ] {
            assert!(!fallback_note(text), "{text}");
        }
    }
}
