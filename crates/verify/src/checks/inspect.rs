//! Verify: inspect - `pbfhogg inspect`'s report, `--extended`, `--nodes` and
//! `--show` against osmium's decoding of the same file and the verifier's
//! reading of its framing.
//!
//! One pass over osmium's decoding gives the facts: counts, numeric ID
//! ranges, both orders the report names, the node box, the timestamps, the
//! metadata coverage and the records `--show` is asked for. `--extended`
//! decodes, so it is held to the facts. The default report prints what the
//! indexdata claims, so on indexed input it is held to the claims the
//! verifier reads itself, and to the facts on an unindexed copy, where it
//! decodes. `--nodes` and `--show` pass over blobs by their claims, so they
//! are judged only on a file whose claims the verifier finds true (or that
//! has none).
//!
//! osmium cannot tell some things apart, so they are not judged: a field
//! that is absent and one that is zero, empty or `visible` true print
//! alike to it, and it cuts a coordinate at 1e-7 degrees where `--show` prints
//! all of it. So `--show`'s is held to osmium's once cut the same way: what it
//! says past 1e-7 is for pbfhogg's own tests. osmium keeps a coordinate in 32
//! bits, so one that `--show` prints beyond them is no verdict but a verifier
//! error. A node osmium gives no
//! location (a deleted one) may store one, so with any in the file the box
//! and the `--nodes` ranges are named gaps. Timestamps are assumed within
//! `1..u32::MAX` seconds, as libosmium cuts others before any record is seen.

use std::fmt::Write as _;
use std::path::{Path, PathBuf};

use serde_json::Value;

use crate::argv::PbfArgv;
use crate::error::Error;
use crate::harness::{Harness, Verdict};
use crate::opl_compare::{self, Policy, Stream, rank};
use crate::pbf_frames::{self, ClaimedBlob, Framing, Origin};
use crate::verify_change_listing::iso_seconds;
use crate::verify_opl_row::{Row, unescape};

const KINDS: [&str; 3] = ["node", "way", "relation"];
const JSON_KINDS: [&str; 3] = ["nodes", "ways", "relations"];
const METADATA: [&str; 5] = ["version", "timestamp", "changeset", "uid", "user"];

/// One kind's IDs as the report states them.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct IdRange {
    min: i64,
    max: i64,
    /// Strict numeric ascent, `None` where claims cannot say.
    monotonic: Option<bool>,
    count: u64,
}

/// What osmium's decoding says of a file.
#[derive(Debug, Default, PartialEq, Eq)]
struct Facts {
    ids: [Option<IdRange>; 3],
    /// Strict type and canonical ID order over the whole file.
    ordered: bool,
    tagged_nodes: u64,
    /// Longitude and latitude minimums, then maximums, at 1e-7 degrees.
    bounds: Option<[i64; 4]>,
    /// Nodes osmium gives no location.
    unlocated: u64,
    span: Option<(i64, i64)>,
    /// Objects with a value in each field of [`METADATA`].
    covered: [u64; 5],
    /// The records to ask `--show` for, which prints an ID's first: that one
    /// for the first and last object of each kind, the first way with tags and
    /// the first relation with members.
    samples: Vec<Vec<u8>>,
}

impl Facts {
    fn total(&self) -> u64 {
        self.ids.iter().flatten().map(|r| r.count).sum()
    }
}

/// The candidate samples of a walk, each the record that made it one.
#[derive(Default)]
struct Samples {
    first: [Option<Vec<u8>>; 3],
    last: [Option<Vec<u8>>; 3],
    tagged_way: Option<Vec<u8>>,
    member_relation: Option<Vec<u8>>,
}

impl Samples {
    fn offer(&mut self, row: &Row<'_>, line: &[u8]) {
        let keep = |slot: &mut Option<Vec<u8>>| {
            let slot = slot.get_or_insert_default();
            slot.clear();
            slot.extend_from_slice(line);
        };
        if self.first[row.kind].is_none() {
            keep(&mut self.first[row.kind]);
        }
        keep(&mut self.last[row.kind]);
        if row.kind == 1 && !row.tags.is_empty() && self.tagged_way.is_none() {
            keep(&mut self.tagged_way);
        }
        if row.kind == 2 && !row.list.is_empty() && self.member_relation.is_none() {
            keep(&mut self.member_relation);
        }
    }

    /// One record per ID chosen: the candidates themselves where the file is
    /// `ordered` and so holds each ID once, else the first of the ID in `opl`.
    fn finish(self, opl: &Path, ordered: bool) -> Result<Vec<Vec<u8>>, Error> {
        let mut keys = Vec::new();
        let mut lines: Vec<Vec<u8>> = Vec::new();
        for line in self
            .first
            .into_iter()
            .chain(self.last)
            .chain([self.tagged_way, self.member_relation])
            .flatten()
        {
            let key = opl_compare::parse_key(&line).map_err(Error::tool)?;
            if !keys.contains(&key) {
                keys.push(key);
                lines.push(line);
            }
        }
        if !ordered {
            let mut stream = Stream::open(opl)?;
            let mut found = vec![false; keys.len()];
            while found.contains(&false)
                && let Some(key) = stream.read_record()?
            {
                if let Some(i) = keys.iter().position(|k| *k == key)
                    && !found[i]
                {
                    found[i] = true;
                    lines[i] = stream.line().to_vec();
                }
            }
        }
        Ok(lines)
    }
}

fn read(opl: &Path) -> Result<Facts, Error> {
    let mut stream = Stream::open(opl)?;
    let mut facts = Facts {
        ordered: true,
        ..Facts::default()
    };
    let mut samples = Samples::default();
    let mut previous = None;
    let mut last_id = [None; 3];
    while let Some(key) = stream.read_record()? {
        let line = stream.line();
        let row = Row::parse(line).map_err(Error::Tool)?;
        facts.ordered &= previous.is_none_or(|p| rank(p) < rank(key));
        previous = Some(key);
        let ascends = last_id[row.kind].is_none_or(|p| p < row.id);
        last_id[row.kind] = Some(row.id);
        let range = facts.ids[row.kind].get_or_insert(IdRange {
            min: row.id,
            max: row.id,
            monotonic: Some(true),
            count: 0,
        });
        range.min = range.min.min(row.id);
        range.max = range.max.max(row.id);
        range.monotonic = Some(range.monotonic == Some(true) && ascends);
        range.count += 1;
        if row.kind == 0 {
            facts.tagged_nodes += u64::from(!row.tags.is_empty());
            match row.location {
                Some((x, y)) => {
                    let b = facts.bounds.get_or_insert([x, y, x, y]);
                    *b = [b[0].min(x), b[1].min(y), b[2].max(x), b[3].max(y)];
                }
                None => facts.unlocated += 1,
            }
        }
        if let Some(t) = row.timestamp {
            let (first, last) = facts.span.unwrap_or((t, t));
            facts.span = Some((first.min(t), last.max(t)));
        }
        for (count, has) in facts.covered.iter_mut().zip([
            row.version > 0,
            row.timestamp.is_some(),
            row.changeset > 0,
            row.uid > 0,
            !row.user.is_empty(),
        ]) {
            *count += u64::from(has);
        }
        samples.offer(&row, line);
    }
    facts.samples = samples.finish(opl, facts.ordered)?;
    Ok(facts)
}

/// The per-kind ranges the claims of `blobs` establish, by the rule
/// docs/cli/commands.md states for `--id-ranges`.
fn claimed(blobs: &[ClaimedBlob]) -> [Option<IdRange>; 3] {
    let mut out: [Option<IdRange>; 3] = [None; 3];
    let mut previous_max = [None::<i64>; 3];
    for claim in blobs.iter().filter_map(|b| b.claim) {
        let holds = i128::from(claim.max_id) - i128::from(claim.min_id) + 1;
        let disproved = previous_max[claim.kind].is_some_and(|p| claim.min_id <= p)
            || i128::from(claim.count) > holds;
        previous_max[claim.kind] = Some(claim.max_id);
        let own = if disproved {
            Some(false)
        } else if claim.count == 1 {
            Some(true)
        } else {
            None
        };
        out[claim.kind] = Some(match out[claim.kind] {
            None => IdRange {
                min: claim.min_id,
                max: claim.max_id,
                monotonic: own,
                count: claim.count,
            },
            Some(r) => IdRange {
                min: r.min.min(claim.min_id),
                max: r.max.max(claim.max_id),
                monotonic: match (r.monotonic, own) {
                    (Some(false), _) | (_, Some(false)) => Some(false),
                    (Some(true), Some(true)) => Some(true),
                    _ => None,
                },
                count: r.count + claim.count,
            },
        });
    }
    out
}

/// Where the report departs from `ids` in its counts and ID ranges.
fn ids_departures(report: &Value, ids: &[Option<IdRange>; 3]) -> Vec<String> {
    let mut out = Vec::new();
    let mut hold = |what: String, ours: &Value, wanted: Value| {
        if *ours != wanted {
            out.push(format!("{what} is {ours}, expected {wanted}"));
        }
    };
    for (kind, range) in JSON_KINDS.into_iter().zip(ids) {
        let count = range.map_or(0, |r| r.count);
        hold(
            format!("elements.{kind}"),
            &report["elements"][kind],
            count.into(),
        );
        let wanted = range.map_or(Value::Null, |r| {
            serde_json::json!({
                "min": r.min, "max": r.max, "monotonic": r.monotonic, "count": r.count
            })
        });
        hold(
            format!("id_ranges.{kind}"),
            &report["id_ranges"][kind],
            wanted,
        );
    }
    let total: u64 = ids.iter().flatten().map(|r| r.count).sum();
    hold(
        "elements.total".to_owned(),
        &report["elements"]["total"],
        total.into(),
    );
    out
}

/// A coordinate the report prints in degrees, exact to a nanodegree, cut to
/// 1e-7 degrees as libosmium cuts one.
fn cut(degrees: &Value) -> Option<i64> {
    let nano = (degrees.as_f64()? * 1e9).round();
    #[allow(clippy::cast_possible_truncation)] // far inside i64 for any degree
    let nano = nano as i64;
    Some(nano / 100)
}

/// Where `inspect --extended`'s data and metadata sections depart from the
/// facts. The box is held only where every node has a location.
fn extended_departures(report: &Value, facts: &Facts) -> Vec<String> {
    let mut out = Vec::new();
    let data = &report["data"];
    let tagged = &report["elements"]["tagged_nodes"];
    if *tagged != facts.tagged_nodes {
        out.push(format!(
            "elements.tagged_nodes is {tagged}, expected {}",
            facts.tagged_nodes
        ));
    }
    if facts.unlocated == 0 {
        let ours: Option<Vec<i64>> = data["bbox"]
            .as_array()
            .and_then(|b| b.iter().map(cut).collect());
        let wanted = facts.bounds.map(|b| b.to_vec());
        if ours != wanted || data["bbox"].is_null() != wanted.is_none() {
            out.push(format!(
                "data.bbox is {} ({ours:?} at 1e-7 degrees), expected {wanted:?}",
                data["bbox"]
            ));
        }
    }
    for (end, wanted) in [
        ("first", facts.span.map(|s| s.0)),
        ("last", facts.span.map(|s| s.1)),
    ] {
        let ours = data["timestamp"][end].as_str().map(whole_second);
        if ours != wanted.map(iso_seconds) {
            out.push(format!(
                "data.timestamp.{end} is {}, expected {:?}",
                data["timestamp"][end],
                wanted.map(iso_seconds)
            ));
        }
    }
    let negative = facts.ids.iter().flatten().any(|r| r.min < 0);
    for (key, wanted) in [
        ("objects_ordered", facts.ordered),
        ("has_negative_ids", negative),
    ] {
        if data[key] != wanted {
            out.push(format!("data.{key} is {}, expected {wanted}", data[key]));
        }
    }
    let total = facts.total();
    for (field, covered) in METADATA.into_iter().zip(facts.covered) {
        for (group, wanted) in [
            ("all_objects", total > 0 && covered == total),
            ("some_objects", covered > 0),
        ] {
            let ours = &report["metadata"][group][field];
            if *ours != wanted {
                out.push(format!(
                    "metadata.{group}.{field} is {ours}, expected {wanted}"
                ));
            }
        }
    }
    out
}

/// A report timestamp without its milliseconds, which osmium cuts too.
fn whole_second(text: &str) -> String {
    match text.split_once('.') {
        Some((second, rest))
            if rest.strip_suffix('Z').is_some_and(|millis| {
                millis.len() == 3 && millis.bytes().all(|b| b.is_ascii_digit())
            }) =>
        {
            format!("{second}Z")
        }
        _ => text.to_owned(),
    }
}

/// `text` as `--show` quotes it (docs/cli/commands.md, "inspect").
fn quoted(text: &str) -> String {
    let mut out = String::from("\"");
    for c in text.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            '\u{2028}' | '\u{2029}' | '\u{61c}' | '\u{200e}' | '\u{200f}' => {
                let _written = write!(out, "\\u{:04x}", u32::from(c));
            }
            '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}' => {
                let _written = write!(out, "\\u{:04x}", u32::from(c));
            }
            c if c.is_control() => {
                let _written = write!(out, "\\u{:04x}", u32::from(c));
            }
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

/// The lines `--show` must print for `row`, without the ones that would
/// state a zero, an empty user or `visible: true`: osmium does not say
/// whether those are there. A node without a location gets no coordinate
/// lines.
fn shown(row: &Row<'_>) -> Result<Vec<String>, String> {
    let mut out = vec![format!("{}/{}", KINDS[row.kind], row.id)];
    if let Some((x, y)) = row.location {
        out.push(format!("  lat: {}", degrees(y)));
        out.push(format!("  lon: {}", degrees(x)));
    }
    for (name, value) in [
        ("version", row.version),
        ("timestamp", row.timestamp.unwrap_or(0)),
        ("changeset", row.changeset),
        ("uid", row.uid),
    ] {
        if value != 0 {
            out.push(format!("  {name}: {value}"));
        }
    }
    if !row.user.is_empty() {
        out.push(format!("  user: {}", quoted(&unescape(row.user)?)));
    }
    if !row.visible {
        out.push("  visible: false".to_owned());
    }
    if !row.tags.is_empty() {
        out.push("  tags:".to_owned());
        for tag in row.tags.split(|&b| b == b',') {
            let at = tag
                .iter()
                .position(|&b| b == b'=')
                .ok_or("a tag without =")?;
            out.push(format!(
                "    {}={}",
                quoted(&unescape(&tag[..at])?),
                quoted(&unescape(&tag[at + 1..])?)
            ));
        }
    }
    if row.list.is_empty() {
        return Ok(out);
    }
    let items: Vec<&[u8]> = row.list.split(|&b| b == b',').collect();
    if row.kind == 1 {
        out.push(format!("  refs: ({} nodes)", items.len()));
    } else {
        out.push(format!("  members: ({})", items.len()));
    }
    for item in items {
        let text = String::from_utf8_lossy(item);
        if row.kind == 1 {
            let id = text.strip_prefix('n').ok_or("a ref without n")?;
            out.push(format!("    {id}"));
        } else {
            let (member, role) = text.split_once('@').ok_or("a member without @")?;
            let (kind, id) = member.split_at_checked(1).ok_or("a member without ID")?;
            let kind = ["n", "w", "r"]
                .iter()
                .position(|k| *k == kind)
                .ok_or("an unknown member type")?;
            out.push(format!(
                "    {}/{id} {}",
                KINDS[kind],
                quoted(&unescape(role.as_bytes())?)
            ));
        }
    }
    Ok(out)
}

/// A coordinate at 1e-7 degrees as `--show` prints one that is exact at that.
fn degrees(e7: i64) -> String {
    let sign = if e7 < 0 { "-" } else { "" };
    let e7 = e7.unsigned_abs();
    format!("{sign}{}.{:07}", e7 / 10_000_000, e7 % 10_000_000)
}

/// What `--show`'s text says beside the lines expected of it.
#[derive(Debug, PartialEq, Eq)]
enum Shown {
    Same,
    /// A coordinate that osmium has no number for.
    Incomparable(String),
    Differs(String),
}

/// The value, cut to 1e-7 degrees as libosmium cuts one, of a line that is `axis`
/// and a coordinate in the one spelling it has: seven decimals, or nine if the last
/// two are not both zero, no zero before a digit of the degrees, and no minus
/// before nothing. In 128 bits, since a file can hold any number.
fn coordinate(line: &str, axis: &str) -> Option<i128> {
    let text = line.strip_prefix(axis)?;
    let (negative, size) = text
        .strip_prefix('-')
        .map_or((false, text), |size| (true, size));
    let (whole, decimals) = size.split_once('.')?;
    let digits = |s: &str| !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit());
    let exact = match decimals.len() {
        7 => true,
        9 => !decimals.ends_with("00"),
        _ => false,
    };
    let canonical = whole == "0" || !whole.starts_with('0');
    let nothing = size.bytes().all(|b| matches!(b, b'0' | b'.'));
    if !exact || !digits(whole) || !digits(decimals) || !canonical || negative && nothing {
        return None;
    }
    let cut: i128 = format!("{whole}{}", &decimals[..7]).parse().ok()?;
    Some(if negative { -cut } else { cut })
}

fn judge_shown(text: &str, row: &Row<'_>) -> Result<Shown, String> {
    let wanted = shown(row)?;
    let mut ours: Vec<&str> = text.lines().collect();
    // What osmium cannot say: one line of each, where the record allows it.
    for (line, allowed) in [
        ("  version: 0", row.version == 0),
        ("  timestamp: 0", row.timestamp.is_none()),
        ("  changeset: 0", row.changeset == 0),
        ("  uid: 0", row.uid == 0),
        ("  user: \"\"", row.user.is_empty()),
        ("  visible: true", row.visible),
    ] {
        if allowed && let Some(at) = ours.iter().position(|l| *l == line) {
            ours.remove(at);
        }
    }
    // The coordinates it does not give.
    if row.kind == 0 && row.location.is_none() {
        for axis in ["  lat: ", "  lon: "] {
            if !ours.get(1).is_some_and(|l| coordinate(l, axis).is_some()) {
                return Ok(Shown::Differs(format!("no{axis}line after the first")));
            }
            ours.remove(1);
        }
    }
    let mut incomparable = None;
    for i in 0..ours.len().max(wanted.len()) {
        let (o, w) = (ours.get(i).copied(), wanted.get(i).map(String::as_str));
        if o == w {
            continue;
        }
        let why = format!("line {}: {o:?}, expected {w:?}", i + 1);
        let pair = ["  lat: ", "  lon: "]
            .into_iter()
            .find_map(|axis| Some((coordinate(o?, axis)?, coordinate(w?, axis)?)));
        match pair {
            Some((a, b)) if a == b => {}
            Some((a, _)) if i32::try_from(a).is_err() => incomparable = Some(why),
            _ => return Ok(Shown::Differs(why)),
        }
    }
    Ok(incomparable.map_or(Shown::Same, Shown::Incomparable))
}

/// The node count and coordinate ranges `inspect --nodes` prints:
/// `[lat min, lat max, lon min, lon max]`.
fn parse_nodes(text: &str) -> Result<(u64, Option<[i64; 4]>), String> {
    let mut lines = text.lines();
    let count = lines
        .next()
        .and_then(|l| l.strip_prefix("Node count: "))
        .and_then(|n| n.parse().ok())
        .ok_or("no node count on its first line")?;
    if count == 0 {
        return match lines.next() {
            None => Ok((0, None)),
            Some(l) => Err(format!("{l:?} after a node count of 0")),
        };
    }
    if (lines.next(), lines.next()) != (Some(""), Some("Coordinate ranges (e7):")) {
        return Err("no coordinate ranges after the node count".to_owned());
    }
    let mut range = |axis: &str| {
        lines
            .next()
            .and_then(|l| l.strip_prefix(axis))
            .and_then(|l| l.split_once(" .. "))
            .and_then(|(a, b)| Some((a.parse().ok()?, b.parse().ok()?)))
            .ok_or_else(|| format!("no {} range", axis.trim()))
    };
    let (lat, lon): ((i64, i64), (i64, i64)) = (range("  lat: ")?, range("  lon: ")?);
    Ok((count, Some([lat.0, lat.1, lon.0, lon.1])))
}

/// The file under judgment and what is known of it.
struct Case<'a> {
    label: &'a str,
    path: &'a Path,
    origin: Origin,
    facts: &'a Facts,
}

/// The runs of one check.
struct Inspect<'a> {
    h: &'a mut Harness,
    outdir: PathBuf,
    direct_io: bool,
    runs: u32,
}

impl Inspect<'_> {
    fn text(
        &mut self,
        what: &str,
        argv: PbfArgv,
        path: &Path,
    ) -> Result<(crate::process::Ended, String), Error> {
        self.runs += 1;
        let sink = self.outdir.join(format!("report-{}.txt", self.runs));
        let ended = self.h.pbfhogg(
            argv.arg_if(self.direct_io, "--direct-io").input(path),
            &sink,
        )?;
        let text = std::fs::read_to_string(&sink)
            .map_err(|e| Error::Failed(format!("pbfhogg {what}: {}: {e}", sink.display())))?;
        Ok((ended, text))
    }

    fn json(&mut self, what: &str, argv: PbfArgv, path: &Path) -> Result<Value, Error> {
        let (ended, text) = self.text(what, argv.arg("--json"), path)?;
        self.h.require_success(&ended, &format!("pbfhogg {what}"))?;
        serde_json::from_str(&text)
            .map_err(|e| Error::Failed(format!("pbfhogg {what} printed no JSON: {e}")))
    }

    fn verdict(&mut self, what: &str, departures: &[String]) {
        for why in departures {
            self.h.msg(&format!("  {what}: {why}"));
        }
        let pass = departures.is_empty();
        self.h
            .msg(&format!("  {what}: {}", if pass { "PASS" } else { "FAIL" }));
        self.h.record(what, Verdict::from_pass(pass));
    }

    /// Judge every report on `case`; returns the gaps.
    fn judge(&mut self, case: &Case<'_>) -> Result<Vec<String>, Error> {
        let Case {
            label,
            path,
            origin,
            facts,
        } = *case;
        self.h.msg(&format!("--- inspect: {label} ---"));
        let mut gaps = Vec::new();
        let indexed = matches!(pbf_frames::framing(path, origin)?, Framing::Indexed { .. });
        let blocks = self
            .h
            .timed("block walk", || pbf_frames::blocks(path, origin))?;

        let what = format!("inspect {label}");
        let report = self.json(&what, PbfArgv::new("inspect").arg("--id-ranges"), path)?;
        let mut wrong = if indexed {
            ids_departures(&report, &claimed(&blocks.claims))
        } else {
            ids_departures(&report, &facts.ids)
        };
        if report["indexed"] != indexed {
            wrong.push(format!(
                "indexed is {}, the framing says {indexed}",
                report["indexed"]
            ));
        }
        self.verdict(&what, &wrong);

        let what = format!("inspect --extended {label}");
        let report = self.json(
            &what,
            PbfArgv::new("inspect").arg("--extended").arg("--id-ranges"),
            path,
        )?;
        let mut wrong = ids_departures(&report, &facts.ids);
        wrong.extend(extended_departures(&report, facts));
        self.verdict(&what, &wrong);
        if facts.unlocated > 0 {
            gaps.push(format!(
                "{label}: osmium gives {} nodes no location, so the box and the --nodes ranges \
                 were not compared",
                facts.unlocated
            ));
        }

        if !blocks.truth.passed() {
            gaps.push(format!(
                "{label}: its indexdata is false on {} counts, so --nodes and --show, which \
                 believe it, were not compared",
                blocks.truth.violations
            ));
            return Ok(gaps);
        }
        self.nodes(case, indexed)?;
        self.show(case)?;
        Ok(gaps)
    }

    fn nodes(&mut self, case: &Case<'_>, indexed: bool) -> Result<(), Error> {
        let facts = case.facts;
        let what = format!("inspect --nodes {}", case.label);
        let (ended, text) = self.text(
            &what,
            PbfArgv::new("inspect")
                .arg("--nodes")
                .arg_if(!indexed, "--force"),
            case.path,
        )?;
        self.h.require_success(&ended, &format!("pbfhogg {what}"))?;
        let (count, ranges) =
            parse_nodes(&text).map_err(|e| Error::Failed(format!("pbfhogg {what}: {e}")))?;
        let mut wrong = Vec::new();
        let wanted = facts.ids[0].map_or(0, |r| r.count);
        if count != wanted {
            wrong.push(format!("counts {count} nodes, expected {wanted}"));
        }
        let wanted = facts.bounds.map(|b| [b[1], b[3], b[0], b[2]]);
        if facts.unlocated == 0 && ranges != wanted {
            wrong.push(format!("ranges {ranges:?}, expected {wanted:?}"));
        }
        self.verdict(&what, &wrong);
        Ok(())
    }

    fn show(&mut self, case: &Case<'_>) -> Result<(), Error> {
        for line in &case.facts.samples {
            let row = Row::parse(line).map_err(Error::Tool)?;
            // Every sample by its claims, and the ones with tags and members
            // through a decode of every blob before them.
            for distrust in [false, true] {
                if distrust && row.list.is_empty() {
                    continue;
                }
                let asked = format!("{}/{}", KINDS[row.kind], row.id);
                let what = format!(
                    "inspect --show {asked}{} {}",
                    if distrust { " --distrust-metadata" } else { "" },
                    case.label
                );
                let (ended, text) = self.text(
                    &what,
                    PbfArgv::new("inspect")
                        .arg("--show")
                        .arg(&asked)
                        .arg_if(distrust, "--distrust-metadata"),
                    case.path,
                )?;
                let mut wrong = Vec::new();
                if ended.code() == Some(0) {
                    match judge_shown(&text, &row).map_err(Error::Tool)? {
                        Shown::Same => {}
                        Shown::Differs(why) => wrong.push(why),
                        Shown::Incomparable(why) => {
                            return Err(Error::Tool(format!(
                                "{what}: {why}: the coordinate shown is outside the range that \
                                 can be compared with osmium"
                            )));
                        }
                    }
                } else {
                    wrong.push(format!(
                        "exit {:?} for an object osmium decodes: {}",
                        ended.code(),
                        ended.stderr_text().trim()
                    ));
                }
                self.verdict(&what, &wrong);
            }
        }
        for (kind, name) in KINDS.into_iter().enumerate() {
            // Below the lowest where nothing is above the highest. Only a kind
            // that holds both ends of the range has neither.
            let absent = case.facts.ids[kind].map_or(Some(1), |r| {
                r.max.checked_add(1).or_else(|| r.min.checked_sub(1))
            });
            let Some(id) = absent else { continue };
            let what = format!("inspect --show {name}/{id} (absent) {}", case.label);
            let (ended, text) = self.text(
                &what,
                PbfArgv::new("inspect")
                    .arg("--show")
                    .arg(format!("{name}/{id}")),
                case.path,
            )?;
            let mut wrong = Vec::new();
            if ended.code() != Some(1) || !text.is_empty() {
                wrong.push(format!(
                    "exit {:?} with {} bytes of answer, expected exit 1 and none",
                    ended.code(),
                    text.len()
                ));
            }
            self.verdict(&what, &wrong);
        }
        Ok(())
    }
}

/// What real extracts do not hold: disorder, negative IDs, a deleted object
/// and its earlier version, strings that need every kind of quoting, absent
/// metadata and coordinates at the ends of the axes.
const FIXTURE: &str = "\
n5 v2 dV c7 t2021-05-01T00:00:00Z i3 ua%20%b%22%%5c%%a% Tk%9%=v%2028%%202e%%7f%,k%3d%=x%2c% x-180 y-90
n-3 v1 dV c0 t2020-01-01T00:00:00Z i0 u T x180 y90
n4 v0 dV c0 t i0 u T x-0.0000001 y0.0000001
w9 v1 dV c1 t2020-01-01T00:00:01Z i1 uz T N
w8 v3 dV c1 t2020-01-01T00:00:02Z i1 uz Thighway=path,name=%e9% Nn5,n-3,n5
r7 v1 dV c1 t2020-01-01T00:00:03Z i1 uz Ttype=x Mn5@a%20%b,w8@,r-2@%22%
";
const HISTORY_FIXTURE: &str = "\
n1 v1 dV c1 t2020-01-01T00:00:00Z i1 ua Tname=first x1 y1
n1 v2 dD c2 t2020-01-02T00:00:00Z i1 ua T x y
n2 v1 dD c2 t2020-01-02T00:00:00Z i1 ua T x y
w3 v1 dV c1 t2020-01-01T00:00:00Z i1 ua T Nn1
w3 v2 dV c1 t2020-01-02T00:00:00Z i1 ua Tk=v Nn1,n1
";

/// Hold a file made for one route to be on it.
fn require_framing(path: &Path, origin: Origin, indexed: bool) -> Result<(), Error> {
    let found = pbf_frames::framing(path, origin)?;
    if matches!(found, Framing::Indexed { .. }) == indexed {
        return Ok(());
    }
    Err(origin.refuse(format!(
        "{} is {found:?}, where it was made to be {}",
        path.display(),
        if indexed { "indexed" } else { "unindexed" }
    )))
}

/// Cross-validate `pbfhogg inspect` on `pbf` and on fixed fixtures (module
/// doc).
///
/// No fixture test drives this run with fake tools, by design: its logic is
/// proven by its real-data runs (`reference/verify.md`, "Decoding
/// summaries").
#[allow(clippy::too_many_lines)] // the cases, listed once
pub fn run(h: &mut Harness, pbf: &Path, direct_io: bool) -> Result<Option<String>, Error> {
    let outdir = h.subdir("inspect")?;
    h.msg("=== verify inspect ===");
    let facts = |h: &mut Harness, path: &Path, origin| {
        opl_compare::decoded(h, (path, origin), Policy::NO_LOCATIONS, |h, opl| {
            h.timed("inspect facts", || read(opl))
        })
    };
    let input = facts(h, pbf, Origin::Other)?;
    let stripped = outdir.join("stripped.osm.pbf");
    let indexed = matches!(
        pbf_frames::framing(pbf, Origin::Other)?,
        Framing::Indexed { .. }
    );
    // A file without a data blob has nothing to strip and stays indexed.
    if indexed && input.total() > 0 {
        h.strip_indexdata(pbf, &stripped)?;
        // The copy stands for the input's records only while its payloads do.
        if let Err(why) =
            pbf_frames::same_data_payloads((pbf, Origin::Other), (&stripped, Origin::Pbfhogg))?
        {
            return Err(Error::Failed(format!(
                "pbfhogg degrade --strip-indexdata changed the input's payloads: {why}"
            )));
        }
        require_framing(&stripped, Origin::Pbfhogg, false)?;
    }
    let quirks = crate::checks::check_ids::build_fixture(
        h,
        &outdir,
        "quirks",
        FIXTURE,
        "inspect-fixture.1",
    )?;
    require_framing(&quirks.0, Origin::Other, false)?;
    require_framing(&quirks.1, Origin::Pbfhogg, true)?;
    let history = outdir.join("history.osh.pbf");
    let source = outdir.join("history.osh.opl");
    std::fs::write(&source, HISTORY_FIXTURE)?;
    let ended = h.reference(
        &crate::reference::ToolRun::osmium("inspect-history.1")
            .arg("cat")
            .input(&source, Origin::Other)
            .args(&["-f", "pbf,history=true", "-o"])
            .output(&history)
            .arg("--overwrite"),
        &outdir.join("history.stdout"),
    )?;
    h.require_success(&ended, "osmium cat (history fixture)")?;
    let quirk_facts = facts(h, &quirks.0, Origin::Other)?;
    let history_facts = facts(h, &history, Origin::Other)?;
    if quirk_facts.ordered || quirk_facts.unlocated > 0 || history_facts.unlocated != 2 {
        return Err(Error::Tool(format!(
            "the fixtures do not hold what they are for: {quirk_facts:?}, {history_facts:?}"
        )));
    }

    let mut inspect = Inspect {
        h,
        outdir,
        direct_io,
        runs: 0,
    };
    let mut cases = vec![Case {
        label: "input",
        path: pbf,
        origin: Origin::Other,
        facts: &input,
    }];
    if indexed && input.total() > 0 {
        cases.push(Case {
            label: "stripped input",
            path: &stripped,
            origin: Origin::Pbfhogg,
            facts: &input,
        });
    }
    let (unindexed, indexed_quirks) = &quirks;
    cases.push(Case {
        label: "fixture",
        path: unindexed,
        origin: Origin::Other,
        facts: &quirk_facts,
    });
    cases.push(Case {
        label: "indexed fixture",
        path: indexed_quirks,
        origin: Origin::Pbfhogg,
        facts: &quirk_facts,
    });
    cases.push(Case {
        label: "history fixture",
        path: &history,
        origin: Origin::Other,
        facts: &history_facts,
    });
    let mut parts = vec![format!(
        "on {} files (the input, {}fixtures with disorder, negative IDs, quoting and history): \
         the default report as the framing claims, or as osmium decodes an unindexed file; \
         --extended and --nodes as osmium decodes; --show of the first and last object of each \
         kind, the first tagged way and the first relation with members, each by the first record \
         of its ID, and of an absent ID of each kind",
        cases.len(),
        if indexed && input.total() > 0 {
            "its unindexed copy, "
        } else {
            ""
        }
    )];
    parts.push(
        "absent against zero metadata, block sizes, anomalies and bit widths not compared; \
         timestamps assumed within 1..u32::MAX seconds"
            .to_owned(),
    );
    for case in &cases {
        parts.extend(inspect.judge(case)?);
    }
    Ok(Some(parts.join("; ")))
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]
    use super::*;
    use crate::pbf_frames::BlobClaim;

    fn facts(opl: &str) -> Facts {
        let dir = pbfhogg_test_scratch::scratch();
        let path = dir.path().join("input.opl");
        std::fs::write(&path, opl).unwrap();
        read(&path).unwrap()
    }

    #[test]
    fn facts_keep_the_two_orders_and_every_extreme_apart() {
        // Canonical order, which is not numeric ascent with negative IDs.
        let f = facts(
            "n-1 v1 dV c1 t2020-01-01T00:00:05Z i1 ua T x1 y-2\n\
             n-2 v1 dV c1 t2020-01-01T00:00:03Z i1 ua Tk=v x-3 y4\n\
             n1 v1 dV c1 t i0 u T x2 y0\n",
        );
        assert!(f.ordered);
        assert_eq!(
            f.ids[0],
            Some(IdRange {
                min: -2,
                max: 1,
                monotonic: Some(false),
                count: 3
            })
        );
        assert_eq!(
            f.bounds,
            Some([-30_000_000, -20_000_000, 20_000_000, 40_000_000])
        );
        assert_eq!(f.span, Some((1_577_836_803, 1_577_836_805)));
        assert_eq!(f.covered, [3, 2, 3, 2, 2]);
        assert_eq!(f.tagged_nodes, 1);
        assert!(!facts(FIXTURE).ordered);
    }

    #[test]
    fn samples_are_first_occurrences() {
        let f = facts(HISTORY_FIXTURE);
        let shown: Vec<String> = f
            .samples
            .iter()
            .map(|l| {
                String::from_utf8_lossy(l)
                    .split(" d")
                    .next()
                    .unwrap()
                    .to_owned()
            })
            .collect();
        // Not w3 v2, the first tagged way: --show answers w3 with v1.
        assert_eq!(shown, ["n1 v1", "w3 v1", "n2 v1"]);
        assert_eq!(f.unlocated, 2);

        // Out of order too, and by file order: the only tagged way is below
        // the way before it.
        let ids = |opl: &str| -> Vec<String> {
            let text = |l: &Vec<u8>| {
                String::from_utf8_lossy(l)
                    .split(" d")
                    .next()
                    .unwrap()
                    .to_owned()
            };
            facts(opl).samples.iter().map(text).collect()
        };
        assert_eq!(ids(FIXTURE), ["n5 v2", "w9 v1", "r7 v1", "n4 v0", "w8 v3"]);
        let again = format!("{FIXTURE}{}\n", "n5 v3 dV c7 t i3 ua T x1 y1");
        assert_eq!(ids(&again), ["n5 v2", "w9 v1", "r7 v1", "w8 v3"]);
    }

    #[test]
    fn only_milliseconds_are_cut_from_a_timestamp() {
        assert_eq!(
            whole_second("2020-01-01T00:00:05.250Z"),
            "2020-01-01T00:00:05Z"
        );
        for text in [
            "2020-01-01T00:00:05Z",
            "2020-01-01T00:00:05.garbage",
            "2020-01-01T00:00:05.250",
            "2020-01-01T00:00:05.Z",
        ] {
            assert_eq!(whole_second(text), text);
        }
    }

    #[test]
    fn claims_prove_descent_and_only_single_objects_prove_ascent() {
        let blob = |kind, min_id, max_id, count| ClaimedBlob {
            claim: Some(BlobClaim {
                kind,
                min_id,
                max_id,
                count,
            }),
            index: 0,
            payload_offset: 0,
            datasize: 0,
        };
        let monotonic = |blobs: &[ClaimedBlob]| claimed(blobs)[0].unwrap().monotonic;
        assert_eq!(monotonic(&[blob(0, 1, 1, 1), blob(0, 2, 2, 1)]), Some(true));
        assert_eq!(monotonic(&[blob(0, 1, 2, 2)]), None);
        assert_eq!(
            monotonic(&[blob(0, 1, 5, 2), blob(1, 9, 9, 1), blob(0, 5, 6, 2)]),
            Some(false)
        );
        assert_eq!(monotonic(&[blob(0, 1, 2, 3)]), Some(false));
        assert_eq!(claimed(&[blob(0, 1, 2, 2)])[1], None);
    }

    #[test]
    fn a_shown_record_is_held_line_by_line() {
        let line = FIXTURE.lines().next().unwrap();
        let row = Row::parse(line.as_bytes()).unwrap();
        let text = "node/5\n  lat: -90.0000000\n  lon: -180.0000000\n  version: 2\n  \
                    timestamp: 1619827200\n  changeset: 7\n  uid: 3\n  user: \"a b\\\"\\\\\\n\"\n  \
                    visible: true\n  tags:\n    \"k\\t\"=\"v\\u2028\\u202e\\u007f\"\n    \
                    \"k=\"=\"x,\"\n";
        assert_eq!(judge_shown(text, &row).unwrap(), Shown::Same);
        for (from, to) in [
            ("version: 2", "version: 3"),
            ("  uid: 3\n", ""),
            ("\\u202e", ""),
            ("visible: true", "visible: false"),
            ("  tags:\n", ""),
            ("lat: -90.0000000", "lat: -89.9999998"),
            ("lat: -90.0000000", "lon: -90.0000001"),
            ("lat: -90.0000000", "lat: -900.000001"),
            ("lat: -90.0000000", "lat: -90.0000001"),
            ("lat: -90.0000000", "lat: -90.000000000"),
            ("lat: -90.0000000", "lat: -090.0000000"),
            ("  version: 2\n", "  version: 2\n  version: 0\n"),
            ("  visible: true\n", "  visible: true\n  visible: true\n"),
        ] {
            let judged = judge_shown(&text.replace(from, to), &row).unwrap();
            assert!(matches!(judged, Shown::Differs(_)), "{from}: {judged:?}");
        }
        // osmium cuts what is finer, and has no number for what is larger. A
        // difference elsewhere is one all the same.
        let finer = text.replace("lat: -90.0000000", "lat: -90.000000099");
        assert_eq!(judge_shown(&finer, &row).unwrap(), Shown::Same);
        let larger = text.replace("lon: -180.0000000", "lon: -9223372036.854775808");
        assert!(matches!(
            judge_shown(&larger, &row).unwrap(),
            Shown::Incomparable(_)
        ));
        assert!(matches!(
            judge_shown(&larger.replace("version: 2", "version: 3"), &row).unwrap(),
            Shown::Differs(_)
        ));

        let relation = FIXTURE.lines().last().unwrap();
        let row = Row::parse(relation.as_bytes()).unwrap();
        let shown = shown(&row).unwrap();
        assert_eq!(
            shown[shown.len() - 4..],
            [
                "  members: (3)",
                "    node/5 \"a b\"",
                "    way/8 \"\"",
                "    relation/-2 \"\\\"\""
            ]
        );
    }

    #[test]
    fn a_coordinate_has_one_spelling() {
        let of = |text: &str| coordinate(&format!("  lat: {text}"), "  lat: ");
        assert_eq!(of("0.0000000"), Some(0));
        assert_eq!(of("-0.000000050"), Some(0));
        assert_eq!(of("-1.000000199"), Some(-10_000_001));
        for text in [
            "-0.0000000",
            "00.0000000",
            "01.0000000",
            "+1.0000000",
            "--1.0000000",
            ".0000000",
            "1",
            "1.00000000",
            "1.000000100",
            "1.00000001x",
        ] {
            assert_eq!(of(text), None, "{text}");
        }
    }

    #[test]
    fn a_deleted_node_shows_its_coordinate_lines_unjudged() {
        let row = Row::parse(b"n2 v1 dD c0 t i0 u T x y").unwrap();
        let text = "node/2\n  lat: 0.0000000\n  lon: 7.0000000\n  version: 1\n  visible: false\n";
        assert_eq!(judge_shown(text, &row).unwrap(), Shown::Same);
        for (from, to) in [
            ("  lat: 0.0000000\n", ""),
            ("  lon: 7.0000000", "  lat: 7.0000000"),
            ("  visible: false", "  visible: true\n  visible: false"),
        ] {
            let judged = judge_shown(&text.replace(from, to), &row).unwrap();
            assert!(matches!(judged, Shown::Differs(_)), "{from}: {judged:?}");
        }
    }

    #[test]
    fn node_statistics_are_read_strictly() {
        let text = "Node count: 2\n\nCoordinate ranges (e7):\n  lat: -5 .. 6\n  lon: 7 .. 8\n\nx\n";
        assert_eq!(parse_nodes(text).unwrap(), (2, Some([-5, 6, 7, 8])));
        assert_eq!(parse_nodes("Node count: 0\n").unwrap(), (0, None));
        for (text, why) in [
            ("", "no node count"),
            ("Node count: 0\n\n", "after a node count of 0"),
            ("Node count: 1\n", "no coordinate ranges"),
            (
                "Node count: 1\n\nCoordinate ranges (e7):\n  lon: 1 .. 2\n",
                "no lat: range",
            ),
        ] {
            crate::test_support::refused(parse_nodes(text), why);
        }
    }

    #[test]
    fn an_altered_report_departs() {
        let f = facts(
            "n1 v1 dV c1 t2020-01-01T00:00:05Z i1 ua T x1 y2\n\
             n2 v1 dV c1 t2020-01-01T00:00:06Z i1 u T x3 y4\n",
        );
        let ids = serde_json::json!({"min": 1, "max": 2, "monotonic": true, "count": 2});
        let all = |user: bool| {
            serde_json::json!({
                "version": true, "timestamp": true, "changeset": true, "uid": true, "user": user
            })
        };
        let report = serde_json::json!({
            "elements": {"nodes": 2, "tagged_nodes": 0, "ways": 0, "relations": 0, "total": 2},
            "id_ranges": {"nodes": ids, "ways": null, "relations": null},
            "data": {
                "bbox": [1.000_000_099, 2.0, 3.0, 4.0],
                "timestamp": {
                    "first": "2020-01-01T00:00:05.250Z",
                    "last": "2020-01-01T00:00:06Z"
                },
                "objects_ordered": true,
                "has_negative_ids": false,
            },
            "metadata": {"all_objects": all(false), "some_objects": all(true)},
        });
        assert!(ids_departures(&report, &f.ids).is_empty());
        assert_eq!(extended_departures(&report, &f), Vec::<String>::new());
        for pointer in [
            "/elements/tagged_nodes",
            "/data/bbox",
            "/data/timestamp/first",
            "/data/timestamp/last",
            "/data/objects_ordered",
            "/data/has_negative_ids",
            "/metadata/all_objects/user",
            "/metadata/some_objects/uid",
        ] {
            let mut altered = report.clone();
            *altered.pointer_mut(pointer).unwrap() = Value::Null;
            assert_eq!(extended_departures(&altered, &f).len(), 1, "{pointer}");
        }
        for pointer in ["/elements/ways", "/id_ranges/nodes/max", "/elements/total"] {
            let mut altered = report.clone();
            *altered.pointer_mut(pointer).unwrap() = Value::Null;
            assert_eq!(ids_departures(&altered, &f.ids).len(), 1, "{pointer}");
        }
    }
}
