//! Verify: digest - whether `pbfhogg digest` tells apart what each of its
//! forms says it covers, and nothing else.
//!
//! No other tool computes these hashes, so what is checked is the equality
//! they stand for. On real input: osmium's re-encoding of the file with
//! nodes unpacked, no metadata and no compression digests alike under
//! `content` (and `content-locations` where the input declares
//! `LocationsOnWays`), the counts are osmium's, and an unindexed copy
//! digests alike under every form, header aside. On a fixture osmium writes:
//! one edit at a time, which kinds' hashes move under each form and that
//! the first line moves with them, or alone for a header edit. That table
//! is written here from the forms' documented definition; `pbfhogg diff`,
//! whose equality the two content forms promise to share, is held to it
//! too, beside the digest and never as its expectation.
//!
//! The edits are the ones OPL can spell. Coordinates below 1e-7 degrees and
//! a metadata field that is absent rather than zero are not, and stay with
//! the CLI tests.
//!
//! Domain: what the command accepts (`Sort.Type_then_ID` claimed and true,
//! one kind to a block, true indexdata), read by the verifier itself first,
//! so a refusal of anything else is a named gap and not a failure. The
//! re-encoding stands for the input only where osmium loses nothing the form
//! covers: a ref without a stored location gets one from osmium, which the
//! verifier sees and names. Text holding a NUL and a coordinate finer than
//! 1e-7 degrees are cut, and of a packed field that occurs twice osmium keeps
//! the last occurrence, empty or not: the verifier sees neither, so that the
//! input has none is a precondition.

use std::path::{Path, PathBuf};

use crate::argv::PbfArgv;
use crate::error::Error;
use crate::harness::{Harness, Verdict};
use crate::opl_compare::{self, Policy, Stream};
use crate::pbf_frames::{self, Framing, Origin};
use crate::reference::ToolRun;
use crate::verify_input_order::{self, Refusal};
use crate::verify_opl_row::Row;

const LOCATIONS_ON_WAYS: &str = "LocationsOnWays";

/// A canonical form and the version number its definition has. The number is
/// pinned here: another one means another definition, which this check's
/// table was not written from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Form {
    Content,
    ContentLocations,
    Full,
}

impl Form {
    const ALL: [Self; 3] = [Self::Content, Self::ContentLocations, Self::Full];

    fn name(self) -> &'static str {
        match self {
            Self::Content => "content",
            Self::ContentLocations => "content-locations",
            Self::Full => "full",
        }
    }

    fn version(self) -> u32 {
        match self {
            Self::Content => 1,
            Self::ContentLocations => 4,
            Self::Full => 5,
        }
    }
}

/// The kinds a digest report carries, in the order it prints them.
const DIGEST_KINDS: [&str; 3] = ["node", "way", "relation"];

/// A parsed `pbfhogg digest` report: `xxh128 v<N> <hash>`, then exactly one
/// `<kind> <count> <hash>` line per kind, in order, and nothing else.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct DigestReport {
    version: u32,
    overall: String,
    /// Count and hash per kind, in [`DIGEST_KINDS`] order.
    kinds: [(u64, String); 3],
}

impl DigestReport {
    fn parse(text: &str) -> Result<Self, String> {
        let mut lines = text.lines();
        let head = lines.next().ok_or("empty report")?;
        let mut head_fields = head.split(' ');
        if head_fields.next() != Some("xxh128") {
            return Err(format!("first line {head:?} does not name xxh128"));
        }
        let version = head_fields
            .next()
            .and_then(|v| v.strip_prefix('v'))
            .and_then(decimal)
            .and_then(|v| u32::try_from(v).ok())
            .ok_or_else(|| format!("first line {head:?} carries no form version"))?;
        let overall = match (head_fields.next(), head_fields.next()) {
            (Some(hash), None) if is_hash(hash) => hash.to_owned(),
            _ => {
                return Err(format!(
                    "first line {head:?} carries no single 128-bit hash"
                ));
            }
        };
        let mut kinds: [(u64, String); 3] = Default::default();
        for (slot, kind) in kinds.iter_mut().zip(DIGEST_KINDS) {
            let line = lines.next().ok_or_else(|| format!("no {kind} line"))?;
            let fields: Vec<&str> = line.split(' ').collect();
            *slot = match fields.as_slice() {
                [k, count, hash] if *k == kind && is_hash(hash) => {
                    decimal(count).map(|n| (n, (*hash).to_owned()))
                }
                _ => None,
            }
            .ok_or_else(|| format!("expected a {kind} line, found {line:?}"))?;
        }
        // `lines()` already absorbs the final newline, so any further line,
        // blank or not, is a deviation.
        if let Some(extra) = lines.next() {
            return Err(format!("unexpected trailing line {extra:?}"));
        }
        Ok(Self {
            version,
            overall,
            kinds,
        })
    }

    /// The kinds whose count or hash differs from `other`'s.
    pub(crate) fn differing_kinds(&self, other: &Self) -> Vec<&'static str> {
        DIGEST_KINDS
            .iter()
            .zip(self.kinds.iter().zip(&other.kinds))
            .filter(|(_, (a, b))| a != b)
            .map(|(kind, _)| *kind)
            .collect()
    }

    pub(crate) fn line(&self, kind: &str) -> String {
        DIGEST_KINDS
            .iter()
            .position(|k| *k == kind)
            .map_or_else(String::new, |i| {
                format!("{} {}", self.kinds[i].0, self.kinds[i].1)
            })
    }

    fn counts(&self) -> [u64; 3] {
        [self.kinds[0].0, self.kinds[1].0, self.kinds[2].0]
    }

    /// Whether `other` moved from this report as `kinds` (which kinds' hashes
    /// must differ) and `header` (whether the first line covers a header
    /// that differs) say, at unchanged counts.
    fn moved_as(&self, other: &Self, kinds: [bool; 3], header: bool) -> Result<(), String> {
        if self.counts() != other.counts() {
            return Err(format!(
                "counts {:?} became {:?}",
                self.counts(),
                other.counts()
            ));
        }
        for (i, wanted) in kinds.into_iter().enumerate() {
            let moved = self.kinds[i].1 != other.kinds[i].1;
            if moved != wanted {
                return Err(format!(
                    "the {} hash {}",
                    DIGEST_KINDS[i],
                    if moved { "moved" } else { "did not move" }
                ));
            }
        }
        let moved = self.overall != other.overall;
        if moved != (header || kinds.contains(&true)) {
            return Err(format!(
                "the first line {}",
                if moved { "moved" } else { "did not move" }
            ));
        }
        Ok(())
    }
}

/// Non-empty ASCII digits only: `str::parse` would also take a leading `+`.
fn decimal(s: &str) -> Option<u64> {
    s.bytes()
        .all(|b| b.is_ascii_digit())
        .then(|| s.parse().ok())
        .flatten()
}

fn is_hash(s: &str) -> bool {
    s.len() == 32 && s.bytes().all(|b| b.is_ascii_hexdigit())
}

fn argv(form: Form, pbf: &Path, direct_io: bool) -> PbfArgv {
    PbfArgv::new("digest")
        .arg("--form")
        .arg(form.name())
        .arg_if(direct_io, "--direct-io")
        .input(pbf)
}

/// `pbf`'s digest under `form`, its report beside the file unless that is
/// not the run's to write to: `beside` names the report's file.
fn digest_to(
    harness: &mut Harness,
    form: Form,
    pbf: &Path,
    direct_io: bool,
    beside: &Path,
) -> Result<DigestReport, Error> {
    let what = format!("pbfhogg digest --form {}", form.name());
    let sink = beside.with_extension(format!("{}.digest.txt", form.name()));
    let captured = harness.pbfhogg(argv(form, pbf, direct_io), &sink)?;
    harness.require_success(&captured, &what)?;
    let report = DigestReport::parse(&crate::stream::read_report(&sink)?).map_err(|why| {
        Error::Failed(format!(
            "{what} printed an unexpected report for {}: {why}",
            pbf.display()
        ))
    })?;
    if report.version != form.version() {
        return Err(Error::Failed(format!(
            "{what} reports form version {}, where the verifier knows the definition of {}",
            report.version,
            form.version()
        )));
    }
    Ok(report)
}

/// [`digest_to`] of a file in a check's own directory.
pub(crate) fn digest(
    harness: &mut Harness,
    form: Form,
    pbf: &Path,
    direct_io: bool,
) -> Result<DigestReport, Error> {
    digest_to(harness, form, pbf, direct_io, pbf)
}

fn judge(h: &mut Harness, what: &str, judged: Result<(), String>) {
    let verdict = Verdict::from_pass(judged.is_ok());
    let said = match judged {
        Ok(()) => "PASS".to_owned(),
        Err(why) => format!("{why} FAIL"),
    };
    h.msg(&format!("  {what}: {said}"));
    h.record(what, verdict);
}

/// Two reports that must be one.
fn same(a: &DigestReport, b: &DigestReport) -> Result<(), String> {
    if a == b {
        Ok(())
    } else {
        Err(format!("{a:?} against {b:?}"))
    }
}

/// Hold `digest --form content-locations` to its refusal of a file that
/// declares no way locations.
fn refuses_undeclared(
    h: &mut Harness,
    pbf: &Path,
    outdir: &Path,
    direct_io: bool,
) -> Result<(), Error> {
    let sink = outdir.join("undeclared.txt");
    let ended = h.pbfhogg(argv(Form::ContentLocations, pbf, direct_io), &sink)?;
    let report = crate::stream::read_report(&sink)?;
    let refused = ended.code() == Some(2)
        && ended.stderr_text().contains(LOCATIONS_ON_WAYS)
        && report.is_empty();
    judge(
        h,
        "digest --form content-locations refuses input without LocationsOnWays",
        if refused {
            Ok(())
        } else {
            Err(format!(
                "exit {:?}, printed {report:?}, said {:?}",
                ended.code(),
                ended.stderr_text().trim()
            ))
        },
    );
    Ok(())
}

/// Why the command may refuse `pbf`, or `None` where it must accept it.
fn ineligible(h: &mut Harness, pbf: &Path) -> Result<Option<String>, Error> {
    if !opl_compare::ordered_plain_pbf(h, (pbf, Origin::Other), Policy::NO_LOCATIONS)? {
        return Ok(Some(
            "osmium reads it out of strict order, or with an object the re-encoding would change"
                .to_owned(),
        ));
    }
    let blocks = h.timed("block walk", || pbf_frames::blocks(pbf, Origin::Other))?;
    if blocks.mixed > 0 {
        return Ok(Some(format!(
            "{} of its blocks hold several kinds",
            blocks.mixed
        )));
    }
    if !blocks.truth.passed() {
        return Ok(Some(format!(
            "its indexdata is false: {}",
            blocks.truth.shown.join(", ")
        )));
    }
    Ok(None)
}

/// Whether osmium decodes a way ref of `pbf` without a location. It writes one
/// for it, so its re-encoding has another number of them than the input may.
fn unlocated_ref(h: &mut Harness, pbf: &Path) -> Result<bool, Error> {
    opl_compare::decoded(h, (pbf, Origin::Other), Policy::FULL, |_, opl| {
        let mut stream = Stream::open(opl)?;
        while let Some((kind, _)) = stream.read_record()? {
            if kind == 1 {
                let row = Row::parse(stream.line()).map_err(Error::Tool)?;
                if lacks_location(row.list) {
                    return Ok(true);
                }
            }
        }
        Ok(false)
    })
}

fn lacks_location(refs: &[u8]) -> bool {
    refs.split(|&b| b == b',').any(|r| r.ends_with(b"xy"))
}

/// Hold the counts of `form` on the input to osmium's.
fn judge_counts(h: &mut Harness, form: Form, ours: &DigestReport, osmium: [u64; 3]) {
    judge(
        h,
        &format!("digest --form {} counts", form.name()),
        if ours.counts() == osmium {
            Ok(())
        } else {
            Err(format!("{:?}, osmium counts {osmium:?}", ours.counts()))
        },
    );
}

/// The arms on real input; `located` says whether it declares way locations.
#[allow(clippy::too_many_lines)] // one sequence of runs
fn real(
    h: &mut Harness,
    pbf: &Path,
    outdir: &Path,
    direct_io: bool,
    located: bool,
) -> Result<String, Error> {
    if let Some(why) = ineligible(h, pbf)? {
        return Ok(format!("the input was not digested: {why}"));
    }
    let (_, counts) = opl_compare::order(h, (pbf, Origin::Other))?;
    let reencoded = outdir.join("reencoded.osm.pbf");
    let format = format!(
        "pbf,pbf_dense_nodes=false,add_metadata=false,pbf_compression=none{}",
        if located {
            ",locations_on_ways=true"
        } else {
            ""
        }
    );
    let ended = h.reference(
        &ToolRun::osmium("digest-reencoded.1")
            .arg("cat")
            .input(pbf, Origin::Other)
            .args(&["-f", &format, "--output-header=sorting=Type_then_ID", "-o"])
            .output(&reencoded)
            .arg("--overwrite"),
        &outdir.join("reencoded.stdout"),
    )?;
    h.require_success(&ended, "osmium cat (re-encoding)")?;
    let mut gaps = String::new();
    if pbf_frames::same_data_payloads((pbf, Origin::Other), (&reencoded, Origin::Other))?.is_ok() {
        gaps.push_str(
            "; osmium's re-encoding has the input's own payloads, so its equal digests show nothing",
        );
    }

    let beside = outdir.join("input");
    let mut equal = "content".to_owned();
    let forms: &[Form] = if located {
        &Form::ALL
    } else {
        refuses_undeclared(h, pbf, outdir, direct_io)?;
        &[Form::Content, Form::Full]
    };
    let mut reports = Vec::new();
    for &form in forms {
        let ours = digest_to(h, form, pbf, direct_io, &beside)?;
        judge_counts(h, form, &ours, counts);
        // Full covers the metadata the re-encoding is without.
        let compared = match form {
            Form::Content => true,
            Form::ContentLocations if unlocated_ref(h, pbf)? => {
                gaps.push_str(
                    "; osmium decodes a way ref of the input without a location, so its \
                     re-encoding was not compared under content-locations",
                );
                false
            }
            Form::ContentLocations => {
                equal.push_str(" and content-locations");
                true
            }
            Form::Full => false,
        };
        if compared {
            let theirs = digest(h, form, &reencoded, direct_io)?;
            judge(
                h,
                &format!("digest --form {} of osmium's re-encoding", form.name()),
                same(&ours, &theirs),
            );
        }
        reports.push((form, ours));
    }

    let mut unindexed = "the input has no indexdata to strip";
    if matches!(
        pbf_frames::framing(pbf, Origin::Other)?,
        Framing::Indexed { .. }
    ) && counts != [0; 3]
    {
        unindexed = "an unindexed copy digests alike in every form, header aside";
        let stripped = outdir.join("stripped.osm.pbf");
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
        for (form, ours) in reports {
            // The private name keeps the report off the memoized artifact.
            let theirs = digest_to(h, form, &stripped, direct_io, &outdir.join("stripped"))?;
            let differing = ours.differing_kinds(&theirs);
            let whole = form == Form::Full || ours.overall == theirs.overall;
            judge(
                h,
                &format!("digest --form {} of an unindexed copy", form.name()),
                if differing.is_empty() && whole {
                    Ok(())
                } else {
                    Err(format!("{ours:?} against {theirs:?}"))
                },
            );
        }
    }
    Ok(format!(
        "the input digests as osmium's unpacked, uncompressed re-encoding without metadata under \
         {equal} (text assumed free of NULs, coordinates no finer than 1e-7 \
         degrees, no packed field stored twice); osmium's \
         counts under every form; {unindexed}{gaps}"
    ))
}

/// The fixture every edit starts from.
const FIXTURE: &str = "\
n-5 v1 dV c3 t2020-01-01T00:00:00Z i7 udan T x0.5 y0.5
n1 v1 dV c3 t2020-01-01T00:00:00Z i7 udan T x1 y1
n2 v2 dV c3 t2020-01-01T00:00:01Z i7 udan Tname=a,ref=1 x2 y2
n3 v1 dV c3 t2020-01-01T00:00:00Z i7 udan T x3 y3
w10 v2 dV c3 t2020-01-01T00:00:02Z i7 udan Thighway=road,name=x Nn1x1y1,n2x2y2
w11 v1 dV c3 t2020-01-01T00:00:00Z i7 udan T Nn1x1y1,n3x3y3
r20 v3 dV c4 t2020-01-01T00:00:03Z i7 udan Ttype=route Mw10@a,n1@b
";

/// One edit of [`FIXTURE`]: the text replaced, and the kinds (node, way,
/// relation) whose hash it must move under each form of [`Form::ALL`].
struct Edit {
    name: &'static str,
    from: &'static str,
    to: &'static str,
    moves: [[bool; 3]; 3],
}

const NONE: [bool; 3] = [false; 3];
const NODE: [bool; 3] = [true, false, false];
const WAY: [bool; 3] = [false, true, false];
const RELATION: [bool; 3] = [false, false, true];

const EDITS: [Edit; 16] = [
    Edit {
        name: "a node's user",
        from: "00:01Z i7 udan",
        to: "00:01Z i7 ueve",
        moves: [NONE, NONE, NODE],
    },
    Edit {
        name: "a node's version",
        from: "n2 v2",
        to: "n2 v3",
        moves: [NONE, NONE, NODE],
    },
    Edit {
        name: "a way's timestamp",
        from: "00:02Z",
        to: "00:09Z",
        moves: [NONE, NONE, WAY],
    },
    Edit {
        name: "a way's uid",
        from: "00:02Z i7",
        to: "00:02Z i8",
        moves: [NONE, NONE, WAY],
    },
    Edit {
        name: "a relation's changeset",
        from: "c4",
        to: "c5",
        moves: [NONE, NONE, RELATION],
    },
    Edit {
        name: "a tag value",
        from: "name=a",
        to: "name=b",
        moves: [NODE; 3],
    },
    Edit {
        name: "tag order",
        from: "highway=road,name=x",
        to: "name=x,highway=road",
        moves: [WAY; 3],
    },
    Edit {
        name: "a node ID",
        from: "n3 v1",
        to: "n4 v1",
        moves: [NODE; 3],
    },
    Edit {
        name: "a node's position by 1e-7 degrees",
        from: "x3 y3\n",
        to: "x3 y3.0000001\n",
        moves: [NODE; 3],
    },
    Edit {
        name: "a way ref",
        from: "n3x3y3",
        to: "n2x3y3",
        moves: [WAY; 3],
    },
    Edit {
        name: "way ref order",
        from: "Nn1x1y1,n2x2y2",
        to: "Nn2x2y2,n1x1y1",
        moves: [WAY; 3],
    },
    Edit {
        name: "a member's role",
        from: "w10@a",
        to: "w10@c",
        moves: [RELATION; 3],
    },
    Edit {
        name: "member order",
        from: "Mw10@a,n1@b",
        to: "Mn1@b,w10@a",
        moves: [RELATION; 3],
    },
    Edit {
        name: "a member's type",
        from: "n1@b",
        to: "w1@b",
        moves: [RELATION; 3],
    },
    Edit {
        name: "a relation ID",
        from: "r20",
        to: "r21",
        moves: [RELATION; 3],
    },
    Edit {
        name: "an inline way coordinate by 1e-7 degrees",
        from: "n2x2y2",
        to: "n2x2y2.0000001",
        moves: [NONE, WAY, WAY],
    },
];

/// `opl` as a sorted PBF declaring its way locations, written by osmium
/// under `generator`.
fn fixture(
    h: &mut Harness,
    outdir: &Path,
    stem: &str,
    opl: &str,
    generator: &str,
) -> Result<PathBuf, Error> {
    let source = outdir.join(format!("{stem}.opl"));
    std::fs::write(&source, opl)?;
    let out = outdir.join(format!("{stem}.osm.pbf"));
    let ended = h.reference(
        &ToolRun::osmium("digest-fixture.1")
            .arg("cat")
            .input(&source, Origin::Other)
            .args(&["-f", "pbf,locations_on_ways=true"])
            .arg("--output-header=sorting=Type_then_ID")
            .arg(format!("--generator={generator}"))
            .arg("-o")
            .output(&out)
            .arg("--overwrite"),
        &outdir.join(format!("{stem}.stdout")),
    )?;
    h.require_success(&ended, "osmium cat (digest fixture)")?;
    let header = pbf_frames::header(&out, Origin::Other)?;
    if !header.optional_sorted() || !header.optional_feature(LOCATIONS_ON_WAYS) {
        return Err(Error::Tool(format!(
            "the fixture {} is not a sorted, located file: {header:?}",
            out.display()
        )));
    }
    Ok(out)
}

/// The edit table, then the header edit.
fn edits(h: &mut Harness, outdir: &Path, direct_io: bool) -> Result<(), Error> {
    h.msg("--- digest: one edit at a time ---");
    let base = fixture(h, outdir, "base", FIXTURE, "verifier")?;
    let mut ours = Vec::new();
    for form in Form::ALL {
        ours.push(digest(h, form, &base, direct_io)?);
    }
    for (i, edit) in EDITS.iter().enumerate() {
        if FIXTURE.matches(edit.from).count() != 1 {
            return Err(Error::Tool(format!(
                "the edit of {} does not name one place in the fixture",
                edit.name
            )));
        }
        let path = fixture(
            h,
            outdir,
            &format!("edit-{i}"),
            &FIXTURE.replace(edit.from, edit.to),
            "verifier",
        )?;
        for ((form, base), moves) in Form::ALL.into_iter().zip(&ours).zip(edit.moves) {
            let report = digest(h, form, &path, direct_io)?;
            judge(
                h,
                &format!(
                    "digest --form {} under an edit of {}",
                    form.name(),
                    edit.name
                ),
                base.moved_as(&report, moves, false),
            );
        }
        for (locations, moves) in [(false, edit.moves[0]), (true, edit.moves[1])] {
            let ended = h.pbfhogg_discard(
                PbfArgv::new("diff")
                    .arg("--suppress-common")
                    .arg_if(locations, "--locations")
                    .arg_if(direct_io, "--direct-io")
                    .input(&base)
                    .input(&path),
            )?;
            h.require_codes(&ended, "pbfhogg diff", &[0, 1])?;
            let wanted = i32::from(moves.contains(&true));
            judge(
                h,
                &format!(
                    "diff{} under an edit of {}",
                    if locations { " --locations" } else { "" },
                    edit.name
                ),
                if ended.code() == Some(wanted) {
                    Ok(())
                } else {
                    Err(format!("exit {:?}, expected {wanted}", ended.code()))
                },
            );
        }
    }
    let path = fixture(h, outdir, "header", FIXTURE, "another")?;
    for (form, base) in Form::ALL.into_iter().zip(&ours) {
        let report = digest(h, form, &path, direct_io)?;
        judge(
            h,
            &format!(
                "digest --form {} under another writing program",
                form.name()
            ),
            base.moved_as(&report, NONE, form == Form::Full),
        );
    }
    Ok(())
}

/// Check `pbfhogg digest` on `pbf` and on the edited fixture (module doc).
///
/// No fixture test drives this run with fake tools, by design: its logic is
/// proven by its real-data runs, and its fixture is a real file
/// (`reference/verify.md`, "Decoding summaries").
pub fn run(h: &mut Harness, pbf: &Path, direct_io: bool) -> Result<Option<String>, Error> {
    let outdir = h.subdir("digest")?;
    h.msg("=== verify digest ===");
    let header = verify_input_order::input_header(h, pbf, &outdir)?;
    let part = if header.optional_sorted() {
        let located = header.optional_feature(LOCATIONS_ON_WAYS);
        real(h, pbf, &outdir, direct_io, located)?
    } else {
        verify_input_order::expect_unsorted_refusal(
            h,
            argv(Form::Full, pbf, direct_io),
            &Refusal {
                label: "digest",
                operand: pbf,
                answers: &[0],
                sink: Some(&outdir.join("refused.txt")),
            },
        )?;
        verify_input_order::refusal_claim("pbfhogg digest", "", direct_io)
    };
    edits(h, &outdir, direct_io)?;
    Ok(Some(format!(
        "{part}; on a fixture, {} single edits and one of the header move the kinds and the \
         first line each form (content v1, content-locations v4, full v5) says it covers, and \
         pbfhogg diff finds a difference exactly where the content forms move; coordinates \
         below 1e-7 degrees, visibility and absent against zero metadata not covered",
        EDITS.len()
    )))
}

/// The arms on real input alone, for a base that declares way locations.
pub fn run_locations(
    h: &mut Harness,
    pbf: &Path,
    direct_io: bool,
) -> Result<Option<String>, Error> {
    let outdir = h.subdir("digest-l")?;
    h.msg("=== verify digest (LocationsOnWays input) ===");
    let header = verify_input_order::input_header(h, pbf, &outdir)?;
    if !header.optional_sorted() || !header.optional_feature(LOCATIONS_ON_WAYS) {
        return Err(Error::Tool(format!(
            "{} does not declare a sorted file with {LOCATIONS_ON_WAYS}",
            pbf.display()
        )));
    }
    real(h, pbf, &outdir, direct_io, true).map(Some)
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]

    use super::*;

    const H: &str = "0123456789abcdef0123456789abcdef";
    const G: &str = "1123456789abcdef0123456789abcdef";

    fn report(version: &str, way: &str) -> String {
        format!("xxh128 {version} {H}\nnode 3 {H}\nway {way} {H}\nrelation 0 {H}\n")
    }

    #[test]
    fn digest_report_parses_and_compares_by_kind() {
        let a = DigestReport::parse(&report("v2", "5")).unwrap();
        let b = DigestReport::parse(&report("v2", "6")).unwrap();
        assert_eq!(a.version, 2);
        assert!(a.differing_kinds(&a).is_empty());
        assert_eq!(a.differing_kinds(&b), vec!["way"]);
        assert_eq!(a.line("way"), format!("5 {H}"));
    }

    #[test]
    fn a_ref_without_a_location_is_seen() {
        assert!(!lacks_location(b""));
        assert!(!lacks_location(b"n1x1y2,n-2x0y0"));
        assert!(lacks_location(b"n1x1y2,n2xy"));
    }

    #[test]
    fn a_move_is_held_kind_by_kind_and_to_the_first_line() {
        let base = DigestReport::parse(&report("v1", "5")).unwrap();
        let with = |overall: &str, way: &str| {
            let mut r = base.clone();
            r.overall = overall.to_owned();
            r.kinds[1].1 = way.to_owned();
            r
        };
        assert_eq!(base.moved_as(&base, NONE, false), Ok(()));
        assert_eq!(base.moved_as(&with(G, G), WAY, false), Ok(()));
        assert_eq!(base.moved_as(&with(G, H), NONE, true), Ok(()));
        for (other, kinds, header, why) in [
            (with(G, H), WAY, false, "the way hash did not move"),
            (with(G, G), NODE, false, "the node hash did not move"),
            (with(G, G), NONE, false, "the way hash moved"),
            (with(H, G), WAY, false, "the first line did not move"),
            (with(G, H), NONE, false, "the first line moved"),
            (base.clone(), NONE, true, "the first line did not move"),
        ] {
            assert_eq!(base.moved_as(&other, kinds, header).unwrap_err(), why);
        }
        let fewer = DigestReport::parse(&report("v1", "4")).unwrap();
        crate::test_support::refused(base.moved_as(&fewer, WAY, false), "counts");
    }

    #[test]
    fn every_edit_names_one_place_and_keeps_the_objects_in_order() {
        for edit in &EDITS {
            assert_eq!(FIXTURE.matches(edit.from).count(), 1, "{}", edit.name);
            let edited = FIXTURE.replace(edit.from, edit.to);
            let keys: Vec<_> = edited
                .lines()
                .map(|l| opl_compare::rank(opl_compare::parse_key(l.as_bytes()).unwrap()))
                .collect();
            assert!(keys.is_sorted_by(|a, b| a < b), "{}", edit.name);
        }
    }

    #[test]
    fn digest_report_refuses_malformed_output() {
        crate::test_support::refused(DigestReport::parse(""), "empty report");
        crate::test_support::refused(
            DigestReport::parse(&report("2", "5")),
            "carries no form version",
        );
        crate::test_support::refused(
            DigestReport::parse(&report("v2", "x")),
            "expected a way line",
        );
        crate::test_support::refused(
            DigestReport::parse(&report("v+2", "5")),
            "carries no form version",
        );
        crate::test_support::refused(
            DigestReport::parse(&report("v2", "+5")),
            "expected a way line",
        );
        // Trailing blank lines.
        crate::test_support::refused(
            DigestReport::parse(&format!("{}\n\n", report("v2", "5"))),
            "unexpected trailing line \"\"",
        );
        // A missing kind line.
        crate::test_support::refused(
            DigestReport::parse(&format!("xxh128 v2 {H}\nnode 3 {H}\nway 5 {H}\n")),
            "no relation line",
        );
        // Kinds out of order.
        crate::test_support::refused(
            DigestReport::parse(&format!(
                "xxh128 v2 {H}\nway 5 {H}\nnode 3 {H}\nrelation 0 {H}\n"
            )),
            "expected a node line",
        );
        // Anything after the relation line.
        crate::test_support::refused(
            DigestReport::parse(&format!("{}node 1 {H}\n", report("v2", "5"))),
            "unexpected trailing line \"node 1",
        );
        // A short hash.
        crate::test_support::refused(
            DigestReport::parse(&format!("xxh128 v2 abc\nnode 3 {H}\n")),
            "carries no single 128-bit hash",
        );
    }
}
