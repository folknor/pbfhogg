//! Input order: the header claim pbfhogg's commands branch on, the
//! osmium-sorted copy a check reads beside it, and the refusal a command that
//! rejects claimless input is held to.
//!
//! pbfhogg reads `Sort.Type_then_ID` from the header's optional features
//! (`HeaderBlock::is_sorted`), and so does every check here. On input without
//! it a check takes one of two routes, by what the command it verifies
//! promises for such input:
//!
//! - A command that takes unsorted input (cat, extract, multi-extract,
//!   tags-filter, getid, getparents, add-locations-to-ways with the sparse
//!   index, check --refs) reads it as it is; every osmium run reads an osmium-sorted copy,
//!   and pbfhogg's outputs are compared through osmium-sorted copies
//!   ([`InputOrder`], [`compare_outputs`]).
//! - A command whose documented contract refuses it (apply-changes, diff in
//!   both formats, renumber, add-locations-to-ways with the external index) is
//!   held to that refusal on the input itself ([`expect_unsorted_refusal`]):
//!   exit 2, the advice pbfhogg's CLI gives every `Unsorted` refusal naming
//!   the claimless operand as the argv spelled it, and nothing published. No
//!   reference comparison is made. Which of pbfhogg's order checks raised the
//!   refusal (the header gate, or a later one finding the content out of
//!   order) is not established: the property held is that such input is
//!   refused rather than accepted, which pbfhogg's general apply-changes path
//!   once did, silently dropping creates.
//!
//! A header that claims the flag over disordered content takes the ordinary
//! path in every check, where a refusal of it is an error, except extract and
//! multi-extract: they read the input's order with osmium before any run
//! anyway (`checks::extract_history::probe`) and refuse such a header there.

use std::path::{Path, PathBuf};

use crate::argv::PbfArgv;
use crate::checks::sort;
use crate::error::Error;
use crate::harness::{Harness, Role, Verdict};
use crate::opl_compare::{Operand, Policy, Use};
use crate::pbf_frames::{self, Header, Origin, SORT_TYPE_THEN_ID};

/// The input's header features, read by the verifier itself.
pub(crate) fn input_header(
    harness: &mut Harness,
    pbf: &Path,
    _outdir: &Path,
) -> Result<Header, Error> {
    let header = pbf_frames::header(pbf, Origin::Other)?;
    harness.msg(&format!(
        "  input header: required {:?}, optional {:?}",
        header.required, header.optional
    ));
    Ok(header)
}

/// An osmium-sorted copy of `pbf` in `outdir/osmium-sorted-input/`, by
/// osmium's default simple strategy. Every check taking a copy here runs the
/// same argv, so one cached run of the same input serves them all; verify
/// sort's own `-s multipass` reference is a different cache entry.
pub(crate) fn osmium_sorted_copy(
    harness: &mut Harness,
    pbf: &Path,
    outdir: &Path,
) -> Result<PathBuf, Error> {
    let dir = outdir.join("osmium-sorted-input");
    std::fs::create_dir_all(&dir)?;
    let copy = dir.join(sort::OSMIUM_SORTED);
    sort::osmium_sort(
        harness,
        (pbf, Origin::Other),
        &copy,
        &dir.join("osmium.sink"),
    )?;
    Ok(copy)
}

/// Where the check's osmium runs read the input, and whether pbfhogg reads
/// it as sorted.
pub(crate) struct InputOrder {
    pub sorted: bool,
    /// The input itself when sorted, else an osmium-sorted copy of it.
    pub reference_input: PathBuf,
}

impl InputOrder {
    /// Read the input header's claim (its report in the check's directory)
    /// and, on unsorted input, write the osmium-sorted copy.
    pub(crate) fn of(harness: &mut Harness, pbf: &Path, outdir: &Path) -> Result<Self, Error> {
        let sorted = input_header(harness, pbf, outdir)?.optional_sorted();
        Self::from_claim(harness, pbf, outdir, sorted)
    }

    /// [`of`](Self::of) for a check that has already read the claim, as
    /// one that branches on it before any reference runs.
    pub(crate) fn from_claim(
        harness: &mut Harness,
        pbf: &Path,
        outdir: &Path,
        sorted: bool,
    ) -> Result<Self, Error> {
        if sorted {
            return Ok(Self {
                sorted,
                reference_input: pbf.to_path_buf(),
            });
        }
        harness.msg(&format!(
            "  input header does not declare {SORT_TYPE_THEN_ID} as an optional feature: osmium \
             reads an osmium-sorted copy, pbfhogg the input as it is"
        ));
        Ok(Self {
            sorted,
            reference_input: osmium_sorted_copy(harness, pbf, outdir)?,
        })
    }
}

/// The policy [`compare_outputs`] first decodes the reference output
/// `theirs` under, hinted from its header alone; a check reading the same
/// output before the comparison uses it so the decoding is shared.
pub(crate) fn reference_policy(theirs: &Path) -> Policy {
    match pbf_frames::header(theirs, Origin::Other) {
        Ok(header) if header.optional_feature("LocationsOnWays") => Policy::FULL,
        Ok(_) => Policy::NO_LOCATIONS,
        Err(_) => Policy::CONTENT,
    }
}

/// Compare pbfhogg's output `ours` of `pbfhogg <label>` with osmium's
/// `theirs` of `<osmium_label>`: osmium's must be in strict order or the
/// comparison cannot be made (an error); pbfhogg's must be in strict order
/// on sorted input, and on unsorted input must not claim `Sort.Type_then_ID`
/// and is compared through an osmium-sorted copy whose strict order proves
/// no repeated ID; then the element comparison of osmium's decodings
/// (`crate::opl_compare`: every record, metadata included, inline
/// coordinates when both outputs declare them), and on sorted input the
/// sort feature comparison. `ours` carries whether a later reader in the
/// run needs its records ([`Use`]); osmium's output is always
/// [`Use::Shared`], since a check can read it again (getid's tag projection
/// reads the plain closure's decoding).
pub(crate) fn compare_outputs(
    harness: &mut Harness,
    order: &InputOrder,
    label: &str,
    osmium_label: &str,
    (ours, ours_use): (&Path, Use),
    theirs: &Path,
) -> Result<(), Error> {
    // The reference's order is a precondition settled before anything of
    // pbfhogg's is judged, so its own decode stays: folded into the
    // comparison, a pbfhogg header verdict or copy-sort failure could come
    // first and hide it. Its decode is made under the policy the comparison
    // reads the reference with, so the comparison reuses it instead of
    // decoding osmium's output twice: metadata always, inline coordinates
    // when the reference declares them (`Policy::between` reads them only
    // when both sides do; a pbfhogg side without them costs only the reuse).
    // The hint comes from the reference alone, before anything of pbfhogg's
    // is read; a header the verifier's reader refuses falls back to the
    // content decode. The hint never decides a verdict; a hinted decode that
    // fails (scratch exhausted by the richer OPL) is the run's error before
    // the reference order is reported, where a content decode might have
    // reported it first. The comparison needs that richer decode whenever
    // pbfhogg's side also declares coordinates, so this is accepted.
    let hint = reference_policy(theirs);
    if !harness
        .check_sorted_as(osmium_label, (theirs, Origin::Other), hint)?
        .is_pass()
    {
        return Err(Error::Tool(format!(
            "{osmium_label} output is not in strict order, so it cannot be compared with \
             pbfhogg's by ID"
        )));
    }
    compare_outputs_after_order(harness, order, label, ours, theirs, |h, a, listing| {
        let b = (theirs, Origin::Other);
        let policy = Policy::between(a.0, b)?;
        let (verdict, _) = h.same_elements_judged(
            a,
            (b, Role::Required),
            listing,
            (policy, [ours_use, Use::Shared]),
        )?;
        Ok(verdict)
    })
}

/// Judge the output once the expected side's order is established.
/// The reference header is read for the one-way sort feature verdict on
/// sorted input; the caller supplies the strict record comparison.
pub(crate) fn compare_outputs_after_order(
    harness: &mut Harness,
    order: &InputOrder,
    label: &str,
    ours: &Path,
    reference_header: &Path,
    compare: impl FnOnce(&mut Harness, (Operand<'_>, Role<'_>), &Path) -> Result<Verdict, Error>,
) -> Result<(), Error> {
    let pbfhogg_label = format!("pbfhogg {label}");
    // pbfhogg's order (on unsorted input, the osmium-sorted copy's, which
    // proves no repeated ID) is judged from the comparison's own decoding.
    let (compared, order_label, order_record) = if order.sorted {
        (
            ours.to_path_buf(),
            pbfhogg_label.clone(),
            format!("{pbfhogg_label} output order"),
        )
    } else {
        let claims = harness.has_sort_flag(ours, Origin::Pbfhogg)?;
        harness.msg(&format!(
            "  {pbfhogg_label}: header {} {SORT_TYPE_THEN_ID} on unsorted input {}",
            if claims { "claims" } else { "does not claim" },
            if claims { "FAIL" } else { "PASS" }
        ));
        harness.record(
            &format!("{pbfhogg_label} output claims {SORT_TYPE_THEN_ID} on unsorted input"),
            Verdict::from_pass(!claims),
        );
        let copy = ours.with_extension("sorted.pbf");
        sort::osmium_sort(
            harness,
            (ours, Origin::Pbfhogg),
            &copy,
            &ours.with_extension("sorted.sink"),
        )?;
        (
            copy,
            format!("{pbfhogg_label} (osmium-sorted)"),
            format!("{pbfhogg_label} output repeats an ID"),
        )
    };
    // pbfhogg's own output on sorted input, osmium's copy of it otherwise.
    let compared_origin = if order.sorted {
        Origin::Pbfhogg
    } else {
        Origin::Other
    };
    let diff = compare(
        harness,
        (
            (&compared, compared_origin),
            Role::Judged {
                label: &order_label,
                record: &order_record,
            },
        ),
        &crate::harness::listing_beside(&compared),
    )?;
    if diff.is_pass() {
        harness.msg(&format!("  {label}: PASS (identical)"));
    } else {
        harness.msg(&format!("  {label}: FAIL (differences found)"));
    }
    harness.record(&format!("{label} diff"), diff);
    if order.sorted {
        let feature = harness.compare_sort_feature(ours, reference_header)?;
        harness.record(&format!("{label} sort feature"), feature);
    }
    Ok(())
}

/// The claim part a passing check on unsorted input carries when every
/// pbfhogg output it judges went through [`compare_outputs`].
pub(crate) const CLAIM_UNSORTED: &str = "on unsorted input, against osmium on an osmium-sorted \
                                         copy, pbfhogg's outputs compared through \
                                         osmium-sorted copies";

/// What a passing refusal check establishes: `command` refused the input,
/// `runs` saying how it ran when not once on the input alone. Under
/// `--direct-io` a refusal proves no O_DIRECT read either.
pub(crate) fn refusal_claim(command: &str, runs: &str, direct_io: bool) -> String {
    format!(
        "on input without {SORT_TYPE_THEN_ID} among its optional features, refusal only, \
         nothing compared with osmium: {}",
        refusal_terms(command, runs, direct_io)
    )
}

/// What one held refusal establishes, for a claim that also states other
/// work: [`refusal_claim`] without its opening.
pub(crate) fn refusal_terms(command: &str, runs: &str, direct_io: bool) -> String {
    format!(
        "{command} refused it as Unsorted, naming it, and published nothing{runs}; which of \
         pbfhogg's order checks refused is not established{}",
        if direct_io {
            ", nor that any O_DIRECT read ran"
        } else {
            ""
        }
    )
}

/// The osmium-sorted copy a two-sided diff refusal pairs the input with,
/// required to carry the claim pbfhogg reads (by the verifier's own header
/// reader), or the other side's gate cannot be held.
pub(crate) fn sorted_counterpart(
    harness: &mut Harness,
    pbf: &Path,
    outdir: &Path,
) -> Result<PathBuf, Error> {
    let copy = osmium_sorted_copy(harness, pbf, outdir)?;
    if !pbf_frames::header(&copy, Origin::Other)?.optional_sorted() {
        return Err(Error::Tool(format!(
            "the osmium-sorted copy {} does not declare {SORT_TYPE_THEN_ID} among its optional \
             features, so it cannot stand as the sorted side of a refused diff",
            copy.display()
        )));
    }
    Ok(copy)
}

/// One run expected to refuse its claimless operand.
pub(crate) struct Refusal<'a> {
    /// The run's name in findings, after `pbfhogg `.
    pub label: &'a str,
    /// The operand without the claim. The advice must name it as the argv
    /// spelled it.
    pub operand: &'a Path,
    /// The exits by which the command answers, so accepted the input: 0, and
    /// 1 for a diff that found differences.
    pub answers: &'static [i32],
    /// Where a text diff's sink goes; it must stay empty.
    pub sink: Option<&'a Path>,
}

/// Run `argv` and hold it to pbfhogg's documented refusal of `refusal`'s
/// operand: an answering exit is a failed finding (it accepted input it
/// refuses), and so is an output under any name the argv writes, or a
/// listing on a text diff's sink, whatever the run's ending; exit 2 must
/// carry exactly one `Unsorted` advice, naming the operand (one naming
/// another file is a failed finding). Exit 2 without that advice, any other
/// exit, a signal, or a failed capture is an error: the run failed for
/// another reason. Publication is checked before any such error is raised,
/// so a published output stays on record.
pub(crate) fn expect_unsorted_refusal(
    harness: &mut Harness,
    argv: PbfArgv,
    refusal: &Refusal<'_>,
) -> Result<(), Error> {
    let label = format!("pbfhogg {}", refusal.label);
    let operand = refusal.operand.display();
    let expected = advised(refusal.operand);
    let outputs = argv.writes().to_vec();
    harness.msg(&format!("--- {label} (expected to refuse {operand}) ---"));
    let run = match refusal.sink {
        Some(sink) => harness.pbfhogg(argv, sink),
        None => harness.pbfhogg_discard(argv),
    };
    if matches!(run, Err(Error::Interrupted)) {
        return Err(Error::Interrupted);
    }
    for output in &outputs {
        if exists(output)? {
            harness.msg(&format!("  {label}: published {} FAIL", output.display()));
            harness.fail(format!(
                "{label} published {} on input it refuses",
                output.display()
            ));
        }
    }
    if let Some(sink) = refusal.sink {
        match std::fs::metadata(sink) {
            Ok(meta) if meta.len() > 0 => {
                harness.msg(&format!(
                    "  {label}: wrote a listing to {} FAIL",
                    sink.display()
                ));
                harness.fail(format!("{label} wrote a listing on input it refuses"));
            }
            Ok(_) => {}
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => return Err(e.into()),
        }
    }
    let captured = run?;
    match captured.code() {
        Some(code) if refusal.answers.contains(&code) => {
            harness.msg(&format!("  {label}: exit {code}, accepted the input FAIL"));
            harness.fail(format!(
                "{label} accepted input without {SORT_TYPE_THEN_ID} (exit {code}), which it \
                 refuses by contract"
            ));
            Ok(())
        }
        Some(2) => {
            let stderr = String::from_utf8_lossy(&captured.stderr);
            match advice_operands(&stderr).as_slice() {
                [named] if *named == expected => {
                    harness.msg(&format!("  {label}: refused as Unsorted, naming it PASS"));
                    Ok(())
                }
                [named] => {
                    let named = String::from_utf8_lossy(named);
                    harness.msg(&format!(
                        "  {label}: refused as Unsorted naming {named}, not {operand} FAIL"
                    ));
                    harness.fail(format!(
                        "{label} refused naming {named}, not the input without the claim, \
                         {operand}"
                    ));
                    Ok(())
                }
                [] => Err(Error::Failed(format!(
                    "{label} exited 2 without the advice pbfhogg gives every Unsorted refusal, \
                     so it failed for another reason: {stderr}"
                ))),
                _ => Err(Error::Failed(format!(
                    "{label} exited 2 with several Unsorted advice commands, naming no one \
                     operand: {stderr}"
                ))),
            }
        }
        _ => match harness.require_success(&captured, &label) {
            Err(e) => Err(e),
            Ok(()) => Err(Error::Failed(format!(
                "{label} exited 0, which {} does not count as an answer",
                refusal.label
            ))),
        },
    }
}

/// Whether anything, a dangling link included, is at `path`. Only
/// `NotFound` proves absence.
fn exists(path: &Path) -> Result<bool, Error> {
    match path.symlink_metadata() {
        Ok(_) => Ok(true),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(false),
        Err(e) => Err(e.into()),
    }
}

/// The bytes of `operand` as the advice names it: a name that starts with a dash
/// gets `./` before it, and nothing else changes.
fn advised(operand: &Path) -> Vec<u8> {
    let bytes = operand.as_os_str().as_encoded_bytes();
    if bytes.starts_with(b"-") {
        [b"./", bytes].concat()
    } else {
        bytes.to_vec()
    }
}

/// The advice pbfhogg's CLI appends to every `Unsorted` refusal, around the
/// refused input as a shell word. The end of the sentence before the command is
/// part of it: other advice names the same command.
const ADVICE_HEAD: &str = "the blobs' indexdata:\n\n  pbfhogg sort --distrust-metadata ";
const ADVICE_TAIL: &str = " -o sorted.osm.pbf";

/// The operand of every `Unsorted` advice in `stderr`, decoded.
///
/// An occurrence that does not parse to the whole command, up to the end of its
/// line, is not advice. A message that shows a file name with newlines could
/// hold one that does; the operands here are paths of the verifier's own making,
/// which have none.
fn advice_operands(stderr: &str) -> Vec<Vec<u8>> {
    let mut found = Vec::new();
    let mut rest = stderr;
    while let Some(at) = rest.find(ADVICE_HEAD) {
        rest = &rest[at + ADVICE_HEAD.len()..];
        if let Some((word, after)) = shell_word(rest)
            && let Some(after) = after.strip_prefix(ADVICE_TAIL)
            && (after.is_empty() || after.starts_with('\n'))
        {
            found.push(word);
            rest = after;
        }
    }
    found
}

/// Whether pbfhogg writes `c` as it is in a word without quotes.
fn plain(c: char) -> bool {
    c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-' | '/' | '+' | ':')
}

/// Decode one shell word as pbfhogg writes it, returning it and what follows:
/// plain characters alone; text in single quotes with each `'` as `'\''`; or, for
/// a name that is not UTF-8 or has a control character, `$'...'` with plain
/// characters and spaces, and every other byte as three octal digits. Which form a
/// name gets is not checked, only that it is one of these.
fn shell_word(text: &str) -> Option<(Vec<u8>, &str)> {
    if let Some(spelt) = text.strip_prefix("$'") {
        return spelt_word(spelt);
    }
    let Some(mut quoted) = text.strip_prefix('\'') else {
        let end = text.find(|c| !plain(c)).unwrap_or(text.len());
        return (end > 0).then(|| (text.as_bytes()[..end].to_vec(), &text[end..]));
    };
    let mut word = Vec::new();
    loop {
        let close = quoted.find(|c: char| c == '\'' || c.is_control())?;
        word.extend_from_slice(&quoted.as_bytes()[..close]);
        let after = quoted[close..].strip_prefix('\'')?;
        match after.strip_prefix("\\''") {
            Some(next) => {
                word.push(b'\'');
                quoted = next;
            }
            None => return Some((word, after)),
        }
    }
}

/// The rest of a `$'...'` word, behind its opening quote.
fn spelt_word(mut rest: &str) -> Option<(Vec<u8>, &str)> {
    let mut word = Vec::new();
    loop {
        let c = rest.chars().next()?;
        rest = &rest[c.len_utf8()..];
        match c {
            '\'' => return Some((word, rest)),
            '\\' => {
                let digits = rest.get(..3)?;
                if !digits.bytes().all(|b| matches!(b, b'0'..=b'7')) {
                    return None;
                }
                let byte = u8::from_str_radix(digits, 8).ok().filter(|&b| b != 0)?;
                word.push(byte);
                rest = &rest[3..];
            }
            c if plain(c) || c == ' ' => word.push(u8::try_from(c).ok()?),
            _ => return None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{advice_operands, advised, refusal_claim};

    fn advice(word: &str) -> String {
        format!(
            "Error: applying changes requires a sorted base PBF (Sort.Type_then_ID). (in x)\n\nSort \
             the input first, decoding every blob rather than believing the header's sort claim \
             and the blobs' indexdata:\n\n  pbfhogg sort --distrust-metadata {word} -o \
             sorted.osm.pbf\n"
        )
    }

    #[test]
    fn a_plain_operand_is_read_whole() {
        assert_eq!(
            advice_operands(&advice("/data/denmark-unsorted.osm.pbf")),
            [b"/data/denmark-unsorted.osm.pbf"]
        );
    }

    #[test]
    fn a_quoted_operand_is_decoded() {
        for (word, name) in [
            ("'a b.pbf'", &b"a b.pbf"[..]),
            (r"'it'\''s.pbf'", b"it's.pbf"),
            (r"$'two\012 \377\0477.pbf'", b"two\n \xff'7.pbf"),
        ] {
            assert_eq!(advice_operands(&advice(word)), [name], "{word}");
        }
    }

    #[test]
    fn only_a_name_that_starts_with_a_dash_is_changed() {
        for (name, word) in [("-", "./-"), ("-a.pbf", "./-a.pbf"), ("a-b", "a-b")] {
            assert_eq!(advised(std::path::Path::new(name)), word.as_bytes());
        }
    }

    #[test]
    fn text_that_is_not_the_whole_command_is_not_advice() {
        assert!(advice_operands("Error: unreadable input\n").is_empty());
        // Other advice that names the command.
        assert!(
            advice_operands("  pbfhogg sort --distrust-metadata a.pbf -o sorted.osm.pbf\n")
                .is_empty()
        );
        assert!(advice_operands(&advice("x.pbf -o other.pbf")).is_empty());
        assert!(advice_operands(&advice("x.pbf").replace("sorted.osm", "sorted.osm.x")).is_empty());
        for word in [
            "",
            "'open",
            "'two\nlines'",
            "$'open",
            r"$'\47'",
            r"$'\400'",
            r"$'\000'",
            r"$'\n'",
            "$'a\"b'",
        ] {
            assert!(advice_operands(&advice(word)).is_empty(), "{word}");
        }
    }

    #[test]
    fn every_advice_is_returned() {
        let twice = format!("{}{}", advice("a.pbf"), advice("b.pbf"));
        assert_eq!(advice_operands(&twice), [b"a.pbf", b"b.pbf"]);
    }

    #[test]
    fn the_claim_names_what_direct_io_does_not_prove() {
        assert!(!refusal_claim("pbfhogg x", "", false).contains("O_DIRECT"));
        assert!(refusal_claim("pbfhogg x", "", true).contains("O_DIRECT"));
        assert!(refusal_claim("pbfhogg x", ", twice", false).contains(
            "pbfhogg x refused it as Unsorted, naming it, and published nothing, twice;"
        ));
    }
}
