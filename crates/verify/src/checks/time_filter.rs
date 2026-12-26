//! Verify: time-filter - `pbfhogg time-filter` held to the verifier's own
//! model of the documented rule, with osmium's time-filter held to the same
//! model beside it.
//!
//! The model reads osmium's decoding of the input: per object, the last
//! record whose timestamp is at or before the cutoff, and nothing where that
//! record is deleted. osmium's rule reads each record against the next one's
//! timestamp instead. The two pick the same records while an object's
//! timestamps do not descend, so there osmium departing from the model is a
//! verifier error, and where they do descend (DEVIATIONS.md, "time-filter")
//! osmium is not run. Both outputs are decoded with inline way coordinates
//! asked for whatever their headers say, and every way must come back without
//! one, so a coordinate that outlives its declaration fails.
//!
//! Domain, a precondition no reading here establishes: timestamps from 1 to
//! `u32::MAX - 1` seconds, since libosmium cuts others to that range before
//! any record is seen. Within it an input is judged only when every record has a
//! timestamp and pbfhogg's documented input rules hold: records in object
//! order, a snapshot holding each object once, a history's versions positive
//! and strictly ascending where an object has several. Real input outside
//! that is a named gap.
//!
//! Real data gives a snapshot. The check makes a history of it with `osmium
//! apply-changes --with-history` where an OSC is configured; the claim is
//! about that generated file. The fixture holds what neither has: deletion at
//! the cutoff and re-creation, records of one second, an object newer than
//! every cutoff, a located way whose node moves later, one object's versions
//! on both sides of a blob boundary, descending timestamps, and a replication
//! state before, at and after the cutoff.

use std::fmt::Write as _;
use std::fs::File;
use std::io::{BufWriter, Write as _};
use std::path::{Path, PathBuf};

use crate::argv::PbfArgv;
use crate::error::Error;
use crate::harness::{Harness, Verdict, WayLocations};
use crate::opl_compare::{self, Policy, Stream, rank};
use crate::pbf_frames::{self, Origin, ReplicationState};
use crate::reference::ToolRun;
use crate::verify_change_listing::iso_seconds;
use crate::verify_input_order::{self, Refusal};
use crate::verify_opl_row::Row;

const HISTORY: &str = "HistoricalInformation";

/// The timestamps an input or change file holds.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Span {
    first: i64,
    last: i64,
}

impl Span {
    fn middle(self) -> i64 {
        self.first + (self.last - self.first) / 2
    }

    fn take(span: &mut Option<Self>, timestamp: i64) {
        let seen = span.get_or_insert(Self {
            first: timestamp,
            last: timestamp,
        });
        seen.first = seen.first.min(timestamp);
        seen.last = seen.last.max(timestamp);
    }
}

/// One whole reading of a file's decoding against the input rules.
#[derive(Debug, Default, PartialEq, Eq)]
struct Reading {
    span: Option<Span>,
    /// Why the input is outside the domain.
    unfit: Option<String>,
    /// An object's timestamp is below its previous record's.
    descends: bool,
    /// Objects holding more than one record.
    versioned: u64,
}

/// The previous record's part of a walk over one object's records.
struct Previous {
    key: (usize, i64),
    version: i64,
    timestamp: i64,
    repeated: bool,
}

fn read(opl: &Path, history: bool) -> Result<Reading, Error> {
    let mut stream = Stream::open(opl)?;
    let mut reading = Reading::default();
    let mut previous: Option<Previous> = None;
    while let Some(key) = stream.read_record()? {
        let row = Row::parse(stream.line()).map_err(Error::Tool)?;
        let name = || format!("{}{}", ["n", "w", "r"][key.0], key.1);
        let Some(timestamp) = row.timestamp else {
            reading.unfit = Some(format!("{} has no timestamp", name()));
            break;
        };
        Span::take(&mut reading.span, timestamp);
        let mut repeated = false;
        if let Some(p) = &previous {
            if rank(key) < rank(p.key) {
                reading.unfit = Some(format!("{} is out of object order", name()));
                break;
            }
            if key == p.key {
                if !history {
                    reading.unfit = Some(format!("the snapshot repeats {}", name()));
                    break;
                }
                if p.version < 1 || row.version <= p.version {
                    reading.unfit = Some(format!(
                        "{} has version {} after version {}",
                        name(),
                        row.version,
                        p.version
                    ));
                    break;
                }
                reading.descends |= timestamp < p.timestamp;
                reading.versioned += u64::from(!p.repeated);
                repeated = true;
            }
        }
        previous = Some(Previous {
            key,
            version: row.version,
            timestamp,
            repeated,
        });
    }
    Ok(reading)
}

/// Write to `out` what the filter must leave of `opl` at `cutoff`, as osmium
/// decodes it with inline coordinates asked for and none stored: each ref
/// followed by `xy`. Returns the records written.
fn expect(opl: &Path, cutoff: i64, out: &Path) -> Result<u64, Error> {
    let mut stream = Stream::open(opl)?;
    let mut writer = BufWriter::new(File::create(out)?);
    let mut written = 0;
    // The object being read and its last record at or before the cutoff.
    let mut key = None;
    let mut winner: Vec<u8> = Vec::new();
    let mut emit = |winner: &mut Vec<u8>| -> Result<(), Error> {
        if winner.is_empty() {
            return Ok(());
        }
        let line = &**winner;
        let row = Row::parse(line).map_err(Error::Tool)?;
        if row.visible {
            writer.write_all(&unlocated(line, &row))?;
            writer.write_all(b"\n")?;
            written += 1;
        }
        winner.clear();
        Ok(())
    };
    while let Some(next) = stream.read_record()? {
        if key != Some(next) {
            emit(&mut winner)?;
            key = Some(next);
        }
        let row = Row::parse(stream.line()).map_err(Error::Tool)?;
        if row.timestamp.is_some_and(|t| t <= cutoff) {
            winner.clear();
            winner.extend_from_slice(stream.line());
        }
    }
    emit(&mut winner)?;
    writer.flush()?;
    Ok(written)
}

/// `line` as osmium spells it when asked for way locations the way lacks.
fn unlocated(line: &[u8], row: &Row<'_>) -> Vec<u8> {
    let mut out = line.to_vec();
    if row.kind == 1 && !row.list.is_empty() {
        out.truncate(line.len() - row.list.len());
        for (i, node) in row.list.split(|&b| b == b',').enumerate() {
            if i > 0 {
                out.push(b',');
            }
            out.extend_from_slice(node);
            out.extend_from_slice(b"xy");
        }
    }
    out
}

/// What the output's header must say of the replication state `input` at
/// `cutoff` (docs/cli/commands.md, "time-filter").
fn expected_replication(input: ReplicationState, cutoff: i64) -> ReplicationState {
    match input.timestamp {
        Some(t) if t <= cutoff => input,
        Some(_) => ReplicationState {
            timestamp: Some(cutoff),
            sequence: None,
        },
        None => ReplicationState {
            timestamp: None,
            sequence: None,
        },
    }
}

/// One file to filter.
struct Case<'a> {
    label: &'a str,
    path: &'a Path,
    /// Whether osmium's rule and the model pick the same records.
    osmium: bool,
}

/// Filter `case` at `cutoff` with both tools and judge pbfhogg's output.
/// Returns how many records the model leaves.
fn arm(
    h: &mut Harness,
    outdir: &Path,
    case: &Case<'_>,
    cutoff: i64,
    direct_io: bool,
) -> Result<u64, Error> {
    let what = format!("{} at {}", case.label, iso_seconds(cutoff));
    let stem = format!("{}-{cutoff}", case.label.replace(' ', "-"));
    h.msg(&format!("--- time-filter: {what} ---"));
    let expected = outdir.join(format!("{stem}.expected.opl"));
    let left = opl_compare::decoded(
        h,
        (case.path, Origin::Other),
        Policy::NO_LOCATIONS,
        |h, opl| h.timed("time-filter model", || expect(opl, cutoff, &expected)),
    )?;

    if case.osmium {
        let out = outdir.join(format!("{stem}.osmium.osm.pbf"));
        let ended = h.reference(
            &ToolRun::osmium("time-filter.1")
                .arg("time-filter")
                .input(case.path, Origin::Other)
                .arg(iso_seconds(cutoff))
                .args(&["-f", "pbf", "-o"])
                .output(&out)
                .arg("--overwrite"),
            &outdir.join(format!("{stem}.osmium.stdout")),
        )?;
        h.require_success(&ended, "osmium time-filter")?;
        let listing = outdir.join(format!("{stem}.osmium.diff.txt"));
        let merged = opl_compare::compare_with_opl(
            h,
            (&out, Origin::Other),
            &expected,
            &listing,
            Policy::FULL,
        )?;
        if !merged.identical() {
            h.replay_listing(&listing)?;
            return Err(Error::Tool(format!(
                "osmium time-filter departs from the verifier's model on {what}, so the model \
                 cannot judge pbfhogg there; see {}",
                listing.display()
            )));
        }
    }

    let out = outdir.join(format!("{stem}.pbfhogg.osm.pbf"));
    let ended = h.pbfhogg_discard(
        PbfArgv::new("time-filter")
            .input(case.path)
            .arg(cutoff.to_string())
            .output(&out)
            .arg_if(direct_io, "--direct-io"),
    )?;
    h.require_output(&ended, "pbfhogg time-filter", &out)?;
    let listing = outdir.join(format!("{stem}.pbfhogg.diff.txt"));
    let merged = opl_compare::compare_with_opl(
        h,
        (&out, Origin::Pbfhogg),
        &expected,
        &listing,
        Policy::FULL,
    )?;
    let verdict = Verdict::from_pass(merged.identical());
    if !verdict.is_pass() {
        h.replay_listing(&listing)?;
    }
    h.msg(&format!(
        "  {what}: {left} records expected {}",
        if verdict.is_pass() { "PASS" } else { "FAIL" }
    ));
    h.record(&format!("time-filter {what} records"), verdict);

    let label = format!("time-filter {what}");
    let header = pbf_frames::header(&out, Origin::Pbfhogg)?;
    let single = !header.required.iter().any(|f| f == HISTORY);
    let replication = pbf_frames::replication_state(&out, Origin::Pbfhogg)?;
    let wanted = expected_replication(
        pbf_frames::replication_state(case.path, Origin::Other)?,
        cutoff,
    );
    h.msg(&format!(
        "  {what}: header {:?} {:?}, {replication:?} (expected {wanted:?})",
        header.required, header.optional
    ));
    h.record(
        &format!("{label} output does not declare {HISTORY}"),
        Verdict::from_pass(single),
    );
    h.record(
        &format!("{label} output declares its order"),
        Verdict::from_pass(header.optional_sorted()),
    );
    h.record(
        &format!("{label} replication state"),
        Verdict::from_pass(replication == wanted),
    );
    h.judge_way_locations(&label, &[case.path], &out, &ended, WayLocations::Dropped)?;
    Ok(left)
}

/// The fixture's clock: `s` seconds into 2020.
const EPOCH: i64 = 1_577_836_800;

fn at(s: i64) -> String {
    iso_seconds(EPOCH + s)
}

/// Versions of the node that crosses the fixture's blob boundary: more than
/// osmium puts in one blob.
const SEAM_VERSIONS: i64 = 8_100;
/// The first seam version's second.
const SEAM_START: i64 = 1_000;
const SEAM_NODE: i64 = 5;

fn fixture_opl() -> String {
    let mut o = String::new();
    let mut line = |id: &str, version: i64, second: i64, visible: bool, rest: &str| {
        let flag = if visible { 'V' } else { 'D' };
        let _written = writeln!(
            o,
            "{id} v{version} d{flag} c{version} t{} i7 umapper {rest}",
            at(second)
        );
    };
    // Deleted at 200, back at 300.
    line("n1", 1, 100, true, "Tname=one x1 y1");
    line("n1", 2, 200, false, "T x y");
    line("n1", 3, 300, true, "Tname=back x1.5 y1.5");
    // Two records of one second, then one a second later.
    line("n2", 1, 200, true, "Tn=1 x2 y2");
    line("n2", 2, 200, true, "Tn=2 x2.1 y2.1");
    line("n2", 3, 201, true, "Tn=3 x2.2 y2.2");
    // Newer than every cutoff but the last.
    line("n3", 1, 900, true, "T x3 y3");
    for v in 1..=SEAM_VERSIONS {
        line(
            &format!("n{SEAM_NODE}"),
            v,
            SEAM_START + v,
            true,
            &format!("Tv={v} x5 y5"),
        );
    }
    // Located where its nodes stood last: n1 has moved since 100.
    line("w10", 1, 100, true, "Thighway=path Nn1x1.5y1.5,n2x2.2y2.2");
    line("w10", 2, 300, true, "Thighway=road Nn2x2.2y2.2,n1x1.5y1.5");
    line("w11", 1, 200, true, "T N");
    line("r20", 1, 150, true, "Ttype=route Mw10@a,n1@");
    line("r20", 2, 250, false, "T M");
    o
}

/// Timestamps that descend with rising versions.
fn descending_opl() -> String {
    let mut o = String::new();
    for (v, second) in [(1, 100), (2, 300), (3, 200)] {
        let _written = writeln!(o, "n1 v{v} dV c{v} t{} i7 umapper Tv={v} x1 y1", at(second));
    }
    o
}

/// `opl` as a sorted history PBF with the header fields `header`.
fn history_file(
    h: &mut Harness,
    outdir: &Path,
    stem: &str,
    opl: &str,
    header: &[(&str, &str)],
) -> Result<PathBuf, Error> {
    let source = outdir.join(format!("{stem}.osh.opl"));
    std::fs::write(&source, opl)?;
    let out = outdir.join(format!("{stem}.osh.pbf"));
    let mut run = ToolRun::osmium("time-filter-fixture.1")
        .arg("cat")
        .input(&source, Origin::Other)
        .args(&["-f", "pbf,locations_on_ways=true,history=true"])
        .arg("--output-header=sorting=Type_then_ID");
    for (key, value) in header {
        run = run.arg(format!("--output-header={key}={value}"));
    }
    let ended = h.reference(
        &run.arg("-o").output(&out).arg("--overwrite"),
        &outdir.join(format!("{stem}.stdout")),
    )?;
    h.require_success(&ended, "osmium cat (history fixture)")?;
    let found = pbf_frames::header(&out, Origin::Other)?;
    if !(found.required.iter().any(|f| f == HISTORY)
        && found.optional_sorted()
        && found.optional_feature("LocationsOnWays"))
    {
        return Err(Error::Tool(format!(
            "the fixture {} is not a sorted, located history: {found:?}",
            out.display()
        )));
    }
    Ok(out)
}

/// The last version of the seam node in the first blob holding it, with the
/// node shown to go on in the next.
fn seam_version(path: &Path) -> Result<i64, Error> {
    let mut claims = pbf_frames::Claims::open(path, Origin::Other)?;
    let mut per_blob = Vec::new();
    while let Some(blob) = claims.next_blob()? {
        let ids = pbf_frames::blob_ids(path, Origin::Other, blob.payload_offset, blob.datasize)?;
        let held = ids.iter().filter(|&&id| id == (0, SEAM_NODE)).count();
        if held > 0 {
            per_blob.push(i64::try_from(held).map_err(|e| Error::tool(e.to_string()))?);
        }
    }
    match per_blob.as_slice() {
        [first, _, ..] => Ok(*first),
        _ => Err(Error::Tool(format!(
            "the fixture's node {SEAM_NODE} does not cross a blob boundary in {}",
            path.display()
        ))),
    }
}

/// Read a file the verifier made, which must be in the domain.
fn fit(h: &mut Harness, path: &Path) -> Result<Reading, Error> {
    let reading =
        opl_compare::decoded(h, (path, Origin::Other), Policy::NO_LOCATIONS, |h, opl| {
            h.timed("time-filter reading", || read(opl, true))
        })?;
    match &reading.unfit {
        Some(why) => Err(Error::Tool(format!("fixture {}: {why}", path.display()))),
        None => Ok(reading),
    }
}

/// The fixture arms, each cutoff with how many records the fixture was drawn
/// to leave there.
fn fixtures(h: &mut Harness, outdir: &Path, direct_io: bool) -> Result<(), Error> {
    let opl = fixture_opl();
    let known = [
        ("osmosis_replication_timestamp", at(200)),
        ("osmosis_replication_sequence_number", "42".to_owned()),
    ];
    let [timestamp, sequence] = &known;
    let path = history_file(
        h,
        outdir,
        "fixture",
        &opl,
        &[(timestamp.0, &timestamp.1), (sequence.0, &sequence.1)],
    )?;
    let state = pbf_frames::replication_state(&path, Origin::Other)?;
    if (state.timestamp, state.sequence) != (Some(EPOCH + 200), Some(42)) {
        return Err(Error::Tool(format!(
            "the fixture's replication state is {state:?}"
        )));
    }
    if fit(h, &path)?.descends {
        return Err(Error::tool("the fixture's timestamps descend"));
    }
    // The stale coordinate the output must not carry has to be there.
    let located = opl_compare::decoded(h, (&path, Origin::Other), Policy::FULL, |_, opl| {
        Ok(memchr::memmem::find(&std::fs::read(opl)?, b"Nn1x1.5y1.5,n2x2.2y2.2").is_some())
    })?;
    if !located {
        return Err(Error::tool("the fixture's way w10 carries no location"));
    }
    let seam = seam_version(&path)?;
    let case = Case {
        label: "fixture",
        path: &path,
        osmium: true,
    };
    for (second, records) in [
        (50, 0),
        // n1 and w10.
        (100, 2),
        // n2 v2, w10, w11 and r20; n1 is deleted.
        (200, 4),
        // n1 back, n2 v3, w10 v2 and w11; r20 is deleted.
        (300, 4),
        // The seam node's record is the last of one blob, then the first of
        // the next; n3 and the four above are there too.
        (SEAM_START + seam, 6),
        (SEAM_START + seam + 1, 6),
    ] {
        let left = arm(h, outdir, &case, EPOCH + second, direct_io)?;
        if left != records {
            return Err(Error::Tool(format!(
                "the model leaves {left} records of the fixture at second {second}, where it \
                 was drawn to leave {records}"
            )));
        }
    }

    let path = history_file(
        h,
        outdir,
        "sequence-only",
        "n1 v1 dV c1 t2020-01-01T00:00:01Z i7 umapper T x1 y1\n",
        &[(sequence.0, &sequence.1)],
    )?;
    let state = pbf_frames::replication_state(&path, Origin::Other)?;
    if (state.timestamp, state.sequence) != (None, Some(42)) {
        return Err(Error::Tool(format!(
            "the sequence-only fixture's replication state is {state:?}"
        )));
    }
    let case = Case {
        label: "sequence only",
        path: &path,
        osmium: true,
    };
    arm(h, outdir, &case, EPOCH + 100, direct_io)?;

    let path = history_file(h, outdir, "descending", &descending_opl(), &[])?;
    if !fit(h, &path)?.descends {
        return Err(Error::tool("the descending fixture's timestamps do not"));
    }
    let case = Case {
        label: "descending timestamps",
        path: &path,
        osmium: false,
    };
    // At 250 osmium would keep v1 beside v3; at 300 the record with the
    // latest timestamp is v2 and the last one is still v3.
    for second in [250, 300] {
        arm(h, outdir, &case, EPOCH + second, direct_io)?;
    }
    Ok(())
}

/// The timestamps of the change file decoded at `opl`, `None` where it holds
/// no change or one without. osmium sorts changes by version and then
/// timestamp, which it leaves out where either has none: with one absent beside
/// two that differ that is no order, and its answer is undefined.
fn change_span(opl: &Path) -> Result<Option<Span>, Error> {
    let mut stream = Stream::open(opl)?;
    let mut span = None;
    while stream.read_record()?.is_some() {
        let Some(t) = Row::parse(stream.line()).map_err(Error::Tool)?.timestamp else {
            return Ok(None);
        };
        Span::take(&mut span, t);
    }
    Ok(span)
}

/// The history `osmium apply-changes --with-history` makes of `pbf`, which
/// must be in the domain ([`read`]), and `osc`, with the change file's
/// timestamps. `None` where [`change_span`] is.
fn generated_history(
    h: &mut Harness,
    pbf: &Path,
    osc: &Path,
    outdir: &Path,
) -> Result<Option<(PathBuf, Span)>, Error> {
    let span = opl_compare::decoded(h, (osc, Origin::Other), Policy::NO_LOCATIONS, |_, opl| {
        change_span(opl)
    })?;
    let Some(span) = span else { return Ok(None) };
    let out = outdir.join("generated.osh.pbf");
    let ended = h.reference(
        &ToolRun::osmium("time-filter-history.1")
            .args(&["apply-changes", "--with-history"])
            .input(pbf, Origin::Other)
            .input(osc, Origin::Other)
            .arg("--output-header=sorting=Type_then_ID")
            .arg("-o")
            .output(&out)
            .arg("--overwrite"),
        &outdir.join("generated.stdout"),
    )?;
    h.require_success(&ended, "osmium apply-changes --with-history")?;
    Ok(Some((out, span)))
}

/// Cross-validate `pbfhogg time-filter` on `pbf`, on the history `osc` makes
/// of it, and on the fixtures (module doc).
///
/// No fixture test drives this run with fake tools, by design: its logic is
/// proven by its real-data runs, and its fixtures are real files
/// (`reference/verify.md`, "Decoding summaries").
pub fn run(
    h: &mut Harness,
    pbf: &Path,
    osc: Option<&Path>,
    direct_io: bool,
) -> Result<Option<String>, Error> {
    let outdir = h.subdir("time-filter")?;
    h.msg("=== verify time-filter ===");
    let header = verify_input_order::input_header(h, pbf, &outdir)?;
    let mut parts = Vec::new();
    if header.optional_sorted() {
        let history = header.required.iter().any(|f| f == HISTORY);
        let (said, fit) = real_input(h, pbf, history, &outdir, direct_io)?;
        parts.push(said);
        parts.push(match osc {
            // osmium merges the base as it finds it.
            Some(_) if !fit => "nor was a history generated from it".to_owned(),
            Some(osc) if !history => real_history(h, pbf, osc, &outdir, direct_io)?,
            Some(_) => "no history was generated from an input that is one".to_owned(),
            None => "no OSC configured to generate a history from".to_owned(),
        });
    } else {
        let out = outdir.join("refused.osm.pbf");
        verify_input_order::expect_unsorted_refusal(
            h,
            PbfArgv::new("time-filter")
                .input(pbf)
                .arg("1577836800")
                .output(&out)
                .arg_if(direct_io, "--direct-io"),
            &Refusal {
                label: "time-filter",
                operand: pbf,
                answers: &[0],
                sink: None,
            },
        )?;
        parts.push(verify_input_order::refusal_claim(
            "pbfhogg time-filter",
            "",
            direct_io,
        ));
    }
    fixtures(h, &outdir, direct_io)?;
    parts.push(
        "the fixtures (deletion and re-creation, records of one second, a located way, versions \
         across a blob boundary, descending timestamps, replication state around the cutoff) as \
         the model"
            .to_owned(),
    );
    parts.push(
        "per object the last record at or before the cutoff, compared as osmium decodes it, no \
         inline way coordinate observable, header order, history and replication state as \
         documented; timestamps assumed within 1..u32::MAX seconds"
            .to_owned(),
    );
    Ok(Some(parts.join("; ")))
}

/// What is said of filtering the input, and whether it is in the domain.
fn real_input(
    h: &mut Harness,
    pbf: &Path,
    history: bool,
    outdir: &Path,
    direct_io: bool,
) -> Result<(String, bool), Error> {
    let reading = opl_compare::decoded(h, (pbf, Origin::Other), Policy::NO_LOCATIONS, |h, opl| {
        h.timed("time-filter reading", || read(opl, history))
    })?;
    let Some(span) = reading.span.filter(|_| reading.unfit.is_none()) else {
        let why = reading
            .unfit
            .unwrap_or_else(|| "it holds no object".to_owned());
        return Ok((format!("the input was not filtered: {why}"), false));
    };
    let case = Case {
        label: "input",
        path: pbf,
        osmium: !reading.descends,
    };
    // One cutoff: whole passes over a real file are what this check costs,
    // and the fixture holds the cutoffs at and before a file's first second.
    let left = arm(h, outdir, &case, span.middle(), direct_io)?;
    let said = format!(
        "the input midway through its timestamps as the model and {} ({left} records left)",
        if case.osmium {
            "osmium time-filter"
        } else {
            "without osmium, whose rule differs where timestamps descend"
        }
    );
    Ok((said, true))
}

fn real_history(
    h: &mut Harness,
    pbf: &Path,
    osc: &Path,
    outdir: &Path,
    direct_io: bool,
) -> Result<String, Error> {
    let Some((path, span)) = generated_history(h, pbf, osc, outdir)? else {
        return Ok(
            "no history was generated from the OSC, which has no change or one without a timestamp"
                .to_owned(),
        );
    };
    let reading =
        opl_compare::decoded(h, (&path, Origin::Other), Policy::NO_LOCATIONS, |h, opl| {
            h.timed("time-filter reading", || read(opl, true))
        })?;
    if let Some(why) = reading.unfit {
        return Ok(format!(
            "the history generated from the OSC was not filtered: {why}"
        ));
    }
    let case = Case {
        label: "generated history",
        path: &path,
        osmium: !reading.descends,
    };
    let left = arm(h, outdir, &case, span.middle(), direct_io)?;
    Ok(format!(
        "the history osmium apply-changes generates, {} objects of it in several versions, \
         midway through the OSC ({left} records left)",
        reading.versioned
    ))
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]
    use super::*;

    fn on(opl: &str, act: impl FnOnce(&Path, &Path)) {
        let dir = pbfhogg_test_scratch::scratch();
        let path = dir.path().join("input.opl");
        std::fs::write(&path, opl).unwrap();
        act(&path, &dir.path().join("expected.opl"));
    }

    fn versions(opl: &str, second: i64) -> Vec<String> {
        let mut kept = Vec::new();
        on(opl, |input, out| {
            expect(input, EPOCH + second, out).unwrap();
            kept = std::fs::read_to_string(out)
                .unwrap()
                .lines()
                .map(|l| l.split(" d").next().unwrap().to_owned())
                .collect();
        });
        kept
    }

    #[test]
    fn the_last_record_at_the_cutoff_wins_and_a_deleted_one_leaves_nothing() {
        // The seam node's 8100 lines add nothing to the rule.
        let opl: String = fixture_opl()
            .lines()
            .filter(|l| !l.starts_with("n5 "))
            .map(|l| format!("{l}\n"))
            .collect();
        assert_eq!(versions(&opl, 50), Vec::<String>::new());
        assert_eq!(versions(&opl, 100), ["n1 v1", "w10 v1"]);
        assert_eq!(versions(&opl, 200), ["n2 v2", "w10 v1", "w11 v1", "r20 v1"]);
        assert_eq!(versions(&opl, 300), ["n1 v3", "n2 v3", "w10 v2", "w11 v1"]);
        assert_eq!(versions(&descending_opl(), 250), ["n1 v3"]);
        assert_eq!(versions(&descending_opl(), 300), ["n1 v3"]);
        assert_eq!(versions(&descending_opl(), 199), ["n1 v1"]);
    }

    #[test]
    fn a_change_without_a_timestamp_generates_no_history() {
        let change = |second: Option<i64>| {
            let t = second.map(at).unwrap_or_default();
            format!("n1 v2 dV c0 t{t} i0 u T x1 y1\n")
        };
        let span = |seconds: &[Option<i64>]| {
            let mut found = None;
            let opl: String = seconds.iter().copied().map(change).collect();
            on(&opl, |path, _| found = change_span(path).unwrap());
            found
        };
        assert_eq!(
            span(&[Some(200), Some(100)]),
            Some(Span {
                first: EPOCH + 100,
                last: EPOCH + 200
            })
        );
        assert_eq!(span(&[Some(100), None, Some(200)]), None);
        assert_eq!(span(&[]), None);
    }

    #[test]
    fn a_way_is_expected_without_a_coordinate_on_any_ref() {
        let line = b"w1 v1 dV c0 t2020-01-01T00:00:00Z i0 u T Nn1,n-2";
        let row = Row::parse(line).unwrap();
        assert!(unlocated(line, &row).ends_with(b" Nn1xy,n-2xy"));
        let line = b"w1 v1 dV c0 t2020-01-01T00:00:00Z i0 u T N";
        let row = Row::parse(line).unwrap();
        assert_eq!(unlocated(line, &row), line);
    }

    #[test]
    fn the_domain_is_read_from_the_records() {
        let record = |id: &str, v: i64, second: i64| {
            format!("{id} v{v} dV c0 t{} i0 u T x1 y1\n", at(second))
        };
        let reading = |lines: &[String], history| {
            let mut out = None;
            on(&lines.concat(), |input, _| {
                out = Some(read(input, history).unwrap());
            });
            out.unwrap()
        };
        let good = [record("n1", 1, 5), record("n1", 2, 9), record("n2", 0, 7)];
        let found = reading(&good, true);
        assert_eq!(found.unfit, None);
        assert_eq!((found.descends, found.versioned), (false, 1));
        assert_eq!(
            found.span,
            Some(Span {
                first: EPOCH + 5,
                last: EPOCH + 9
            })
        );
        assert!(reading(&[record("n1", 1, 9), record("n1", 2, 5)], true).descends);
        for (lines, history, why) in [
            (good.to_vec(), false, "repeats n1"),
            (
                vec![record("n1", 0, 1), record("n1", 1, 2)],
                true,
                "version 1 after version 0",
            ),
            (
                vec![record("n1", 2, 1), record("n1", 2, 2)],
                true,
                "version 2 after version 2",
            ),
            (
                vec![record("n2", 1, 1), record("n1", 1, 1)],
                true,
                "object order",
            ),
            (
                vec!["n1 v1 dV c0 t i0 u T x1 y1\n".to_owned()],
                true,
                "no timestamp",
            ),
        ] {
            let unfit = reading(&lines, history).unfit.unwrap();
            assert!(unfit.contains(why), "{unfit}");
        }
    }

    #[test]
    fn the_sequence_number_outlives_only_a_state_at_or_before_the_cutoff() {
        let state = |timestamp, sequence| ReplicationState {
            timestamp,
            sequence,
        };
        let known = state(Some(200), Some(42));
        assert_eq!(expected_replication(known, 100), state(Some(100), None));
        assert_eq!(expected_replication(known, 200), known);
        assert_eq!(expected_replication(known, 300), known);
        assert_eq!(
            expected_replication(state(None, Some(42)), 100),
            state(None, None)
        );
    }
}
