//! A change file as a listing of its changes, one record per change in
//! document order, for the verify arms over pbfhogg's OSC commands
//! (`verify merge-changes`, `verify tags-filter-osc`).
//!
//! A record joins two independent readings of the same change by position:
//! osmium's (`osmium cat -f opl`, one declared reference run, so it is
//! cached by the file's content), which decodes the object - tags,
//! coordinates, refs, members and the metadata OPL holds - and the
//! verifier's strict XML scan ([`crate::osc::scan_osc_changes`]), which gives what OPL
//! cannot: the action of the container the change sits in (osmium derives
//! create or modify from the version when it writes), and the metadata
//! attributes as written, absence apart from an empty or zero value. At
//! each position the two must name the same kind and ID and the XML version
//! must be the OPL one (`v0` for none); a count mismatch or a trailing OPL
//! line is an error too, so neither reading can drop a change the other
//! sees.
//!
//! Who is charged for a disagreement depends on who wrote the change file:
//! for a pbfhogg output it fails the check, for a dataset OSC or a verifier
//! fixture it is a verifier error ([`crate::reference::Origin`]), and so is
//! the scanner's refusal of such a file. A failure to read or parse osmium's
//! OPL, or to write the listing, is the verifier's whatever the origin.
//!
//! Record format, one line each: the action letter (`c`, `m`, `d`), the
//! XML version (`-` when absent), the timestamp, changeset, uid, user and
//! visible attributes (`-` when absent, else `=` and the decoded value with
//! `%`, tab, line breaks and other control characters as `%XX`), then the
//! OPL line, all tab-separated. osmium escapes every delimiter inside OPL,
//! so a record is one line and a position is its line number.
//!
//! [`compare`] reads the expected side as pbfhogg's OSC writers render an
//! input change: an empty `visible` is written as no attribute, every other
//! metadata attribute is written when present, empty included, and the
//! projection is applied to the expected side only, so the actual output
//! must carry no empty `visible` and must keep every other empty attribute.
//! Every change keeps its body, a delete's
//! included (tags, coordinates, refs, members, as osmium keeps them), and
//! both sides are osmium's decoding, so pbfhogg's normal form (attribute
//! order, coordinate spelling, tags written after children) is not compared
//! while tag, way-ref and member order are. A deleted node with no location
//! has empty `x` and `y` on both sides; one written as 0 0 differs.

#![allow(
    dead_code,
    reason = "shared verifier helpers consumed by the remaining family slices"
)]

use std::fs::File;
use std::io::{BufRead, BufReader, BufWriter, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};

use crate::error::Error;
use crate::harness::Harness;
use crate::osc::{self, OscAction, OscKind, OscMeta};
use crate::reference::ToolRun;

/// One change: the XML reading's action and metadata with osmium's OPL line.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Change {
    pub action: OscAction,
    pub kind: OscKind,
    pub id: i64,
    pub meta: OscMeta,
    pub opl: String,
}

impl Change {
    /// Whether the OPL line carries any body field (tags, coordinates, way
    /// refs, members) with a value.
    pub(crate) fn has_body(&self) -> bool {
        opl_fields(&self.opl)
            .skip(1)
            .any(|field| is_body_field(field) && field.len() > 1)
    }

    /// Whether the OPL line carries the body field `letter` with a value.
    pub(crate) fn has_field(&self, letter: char) -> bool {
        opl_field(&self.opl, letter).is_some_and(|v| !v.is_empty())
    }

    /// The OPL `v` field (`0` when OPL prints none).
    pub(crate) fn opl_version(&self) -> Result<i64, Error> {
        opl_version(&self.opl)
    }

    /// The OPL timestamp in seconds since the epoch, `None` when OPL prints
    /// none (libosmium's invalid timestamp).
    pub(crate) fn opl_timestamp(&self) -> Result<Option<i64>, Error> {
        match opl_field(&self.opl, 't') {
            None | Some("") => Ok(None),
            Some(t) => parse_iso_seconds(t).map(Some).ok_or_else(|| {
                Error::Tool(format!(
                    "OPL record {:?} has a timestamp the verifier cannot read",
                    self.opl
                ))
            }),
        }
    }

    /// This change as pbfhogg's writers render it (see the module docs).
    fn into_pbfhogg_form(mut self) -> Self {
        // Only an empty `visible` is the attribute absent; every other
        // metadata attribute keeps its presence, empty included.
        self.meta.visible = self.meta.visible.filter(|s| !s.is_empty());
        self
    }

    /// The record line, newline included.
    pub(crate) fn record(&self) -> String {
        let mut line = String::with_capacity(self.opl.len() + 64);
        append_record(&mut line, self.action, &self.meta, &self.opl);
        line
    }

    /// A record line (without its newline) read back.
    fn parse(line: &str) -> Result<Self, String> {
        let mut fields = line.split('\t');
        let mut next = |what: &str| fields.next().ok_or_else(|| format!("record has no {what}"));
        let action = match next("action")? {
            "c" => OscAction::Create,
            "m" => OscAction::Modify,
            "d" => OscAction::Delete,
            other => return Err(format!("unknown action {other:?}")),
        };
        let version = match next("version")? {
            "-" => None,
            v => Some(v.parse().map_err(|_| format!("version {v:?}"))?),
        };
        let mut strings: [Option<String>; 5] = Default::default();
        for slot in &mut strings {
            let field = next("metadata field")?;
            *slot = match field {
                "-" => None,
                _ => Some(unescape(
                    field
                        .strip_prefix('=')
                        .ok_or_else(|| format!("metadata field {field:?}"))?,
                )?),
            };
        }
        let opl = next("OPL line")?.to_owned();
        if fields.next().is_some() {
            return Err("record has more fields than it should".into());
        }
        let (kind, id) = opl_identity(&opl)?;
        let [timestamp, changeset, uid, user, visible] = strings;
        Ok(Self {
            action,
            kind,
            id,
            meta: OscMeta {
                version,
                timestamp,
                changeset,
                uid,
                user,
                visible,
            },
            opl,
        })
    }
}

fn append_record(line: &mut String, action: OscAction, meta: &OscMeta, opl: &str) {
    line.push(action_letter(action));
    line.push('\t');
    match meta.version {
        Some(v) => line.push_str(&v.to_string()),
        None => line.push('-'),
    }
    for value in [
        &meta.timestamp,
        &meta.changeset,
        &meta.uid,
        &meta.user,
        &meta.visible,
    ] {
        line.push('\t');
        match value {
            None => line.push('-'),
            Some(v) => {
                line.push('=');
                escape_into(line, v);
            }
        }
    }
    line.push('\t');
    line.push_str(opl);
    line.push('\n');
}

fn action_letter(action: OscAction) -> char {
    match action {
        OscAction::Create => 'c',
        OscAction::Modify => 'm',
        OscAction::Delete => 'd',
    }
}

/// The body fields of an OPL object line: tags, coordinates, way nodes,
/// relation members.
fn is_body_field(field: &str) -> bool {
    matches!(
        field.as_bytes().first(),
        Some(b'T' | b'x' | b'y' | b'N' | b'M')
    )
}

fn opl_fields(opl: &str) -> impl Iterator<Item = &str> {
    opl.split(' ')
}

/// The value of the OPL field with letter `letter`, past the identity.
fn opl_field(opl: &str, letter: char) -> Option<&str> {
    opl_fields(opl).skip(1).find_map(|f| f.strip_prefix(letter))
}

fn opl_version(opl: &str) -> Result<i64, Error> {
    opl_field(opl, 'v')
        .map_or(Ok(0), str::parse)
        .map_err(|_| Error::Tool(format!("OPL record {opl:?} has no integer version")))
}

/// The kind and ID of an OPL object line.
pub(crate) fn opl_identity(opl: &str) -> Result<(OscKind, i64), String> {
    let first = opl.split(' ').next().unwrap_or_default();
    let (kind, digits) = match first.split_at_checked(1) {
        Some(("n", d)) => (OscKind::Node, d),
        Some(("w", d)) => (OscKind::Way, d),
        Some(("r", d)) => (OscKind::Relation, d),
        _ => return Err(format!("not an object record: {opl:?}")),
    };
    let id = digits
        .parse()
        .map_err(|_| format!("object id {digits:?} is not an integer"))?;
    Ok((kind, id))
}

/// `YYYY-MM-DDTHH:MM:SSZ`, the only form osmium's OPL writes, as seconds
/// since the epoch.
pub(crate) fn parse_iso_seconds(t: &str) -> Option<i64> {
    let b = t.as_bytes();
    if b.len() != 20 || b[4] != b'-' || b[7] != b'-' || b[10] != b'T' || b[13] != b':' {
        return None;
    }
    if b[16] != b':' || b[19] != b'Z' {
        return None;
    }
    let num = |r: std::ops::Range<usize>| t.get(r)?.parse::<i64>().ok();
    let (y, mo, d) = (num(0..4)?, num(5..7)?, num(8..10)?);
    let (h, mi, s) = (num(11..13)?, num(14..16)?, num(17..19)?);
    // Days from civil (Howard Hinnant's algorithm).
    let y = if mo <= 2 { y - 1 } else { y };
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let mp = (mo + 9) % 12;
    let doy = (153 * mp + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    let days = era * 146_097 + doe - 719_468;
    Some(days * 86_400 + h * 3600 + mi * 60 + s)
}

/// The inverse of [`parse_iso_seconds`], for years of four digits.
pub(crate) fn iso_seconds(secs: i64) -> String {
    let (days, rest) = (secs.div_euclid(86_400), secs.rem_euclid(86_400));
    // Civil from days (Howard Hinnant's algorithm).
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let mo = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = yoe + era * 400 + i64::from(mo <= 2);
    let (h, mi, s) = (rest / 3600, rest / 60 % 60, rest % 60);
    format!("{y:04}-{mo:02}-{d:02}T{h:02}:{mi:02}:{s:02}Z")
}

fn escape_into(out: &mut String, value: &str) {
    for c in value.chars() {
        if c == '%' || c.is_control() {
            for byte in c.to_string().bytes() {
                out.push_str(&format!("%{byte:02X}"));
            }
        } else {
            out.push(c);
        }
    }
}

/// The inverse of [`escape_into`]: every `%` is followed by exactly two
/// uppercase hex digits, as the writer spells them. A sign (`%+A`, which
/// `from_str_radix` alone would take) or lowercase hex is a bad escape.
fn unescape(field: &str) -> Result<String, String> {
    fn nibble(b: u8) -> Option<u8> {
        match b {
            b'0'..=b'9' => Some(b - b'0'),
            b'A'..=b'F' => Some(b - b'A' + 10),
            _ => None,
        }
    }
    let mut bytes = Vec::with_capacity(field.len());
    let raw = field.as_bytes();
    let mut i = 0;
    while i < raw.len() {
        if raw[i] == b'%' {
            let hex = raw
                .get(i + 1..i + 3)
                .and_then(|h| match *h {
                    [hi, lo] => Some(nibble(hi)? << 4 | nibble(lo)?),
                    _ => None,
                })
                .ok_or_else(|| format!("bad escape in {field:?}"))?;
            bytes.push(hex);
            i += 3;
        } else {
            bytes.push(raw[i]);
            i += 1;
        }
    }
    String::from_utf8(bytes).map_err(|e| e.to_string())
}

/// A change file's listing.
pub(crate) struct Listing {
    pub path: PathBuf,
    /// osmium's OPL of the file, the listing's content side.
    pub opl: PathBuf,
}

/// Write the listing of `osc` to `outdir/<stem>.changes`, from `osmium cat`
/// to `outdir/<stem>.opl` (run id `osc-opl.1`) and the strict XML scan.
pub(crate) fn listing(
    harness: &mut Harness,
    (osc, origin): (&Path, crate::reference::Origin),
    outdir: &Path,
    stem: &str,
) -> Result<Listing, Error> {
    let opl = outdir.join(format!("{stem}.opl"));
    let captured = harness.reference(
        &ToolRun::osmium("osc-opl.1")
            .arg("cat")
            .input(osc, origin)
            .args(&["-f", "opl", "-o"])
            .output(&opl)
            .arg("--overwrite"),
        &outdir.join(format!("{stem}.opl.stdout")),
    )?;
    harness.require_success(&captured, "osmium cat -f opl")?;
    let path = outdir.join(format!("{stem}.changes"));
    let changes = harness.timed("osc listing", || zip((osc, origin), &opl, &path))?;
    harness.msg(&format!("  {}: {changes} changes", osc.display()));
    Ok(Listing { path, opl })
}

/// Join the XML scan of `osc` with its OPL `opl` into the listing `out`;
/// returns the change count. A disagreement between the two readings, and
/// the scanner's refusal, are charged by `origin`; anything else is a
/// verifier error.
fn zip(
    (osc, origin): (&Path, crate::reference::Origin),
    opl: &Path,
    out: &Path,
) -> Result<u64, Error> {
    let mut lines = BufReader::with_capacity(crate::tunables::OPL_READ_BUFFER, File::open(opl)?);
    let mut writer = BufWriter::new(File::create(out)?);
    let mut count: u64 = 0;
    // A disagreement of the two readings, or a verifier-side failure.
    let mut failure: Option<Error> = None;
    let mut line = String::new();
    let mut record = String::new();
    osc::scan_osc_changes_as(osc, origin, |change| {
        if failure.is_some() {
            return;
        }
        count += 1;
        line.clear();
        let disagree = |why: String| {
            origin.refuse(format!(
                "{} and {} disagree: change {count}: {why}",
                osc.display(),
                opl.display()
            ))
        };
        let tool = |why: String| {
            Error::Tool(format!(
                "{} change {count} against {}: {why}",
                osc.display(),
                opl.display()
            ))
        };
        let step = (|| -> Result<(), Error> {
            let read = lines
                .read_line(&mut line)
                .map_err(|e| tool(e.to_string()))?;
            let opl_line = match line.strip_suffix('\n') {
                Some(l) => l,
                None if read == 0 => return Err(disagree("osmium's OPL ends early".into())),
                None => return Err(tool("OPL line without its newline".into())),
            };
            let (kind, id) = opl_identity(opl_line).map_err(tool)?;
            if (kind, id) != (change.kind, change.id) {
                return Err(disagree(format!(
                    "the XML names {:?} {} where osmium's OPL has {opl_line:?}",
                    change.kind, change.id
                )));
            }
            let version = opl_version(opl_line)?;
            if change.meta.version.unwrap_or(0) != version {
                return Err(disagree(format!(
                    "the XML version {:?} is not osmium's v{version} in {opl_line:?}",
                    change.meta.version
                )));
            }
            record.clear();
            append_record(&mut record, change.action, &change.meta, opl_line);
            writer
                .write_all(record.as_bytes())
                .map_err(|e| tool(e.to_string()))
        })();
        if let Err(e) = step {
            failure = Some(e);
        }
    })?;
    if let Some(e) = failure {
        return Err(e);
    }
    line.clear();
    if lines.read_line(&mut line)? > 0 {
        return Err(origin.refuse(format!(
            "{} holds more objects than the {count} changes the verifier reads in {}",
            opl.display(),
            osc.display()
        )));
    }
    writer.flush()?;
    Ok(count)
}

/// Reads a listing record by record, tracking each record's byte offset.
pub(crate) struct ListingReader {
    path: PathBuf,
    reader: BufReader<File>,
    line: String,
    offset: u64,
    records: u64,
}

impl ListingReader {
    pub(crate) fn open(path: &Path) -> Result<Self, Error> {
        Ok(Self {
            path: path.to_path_buf(),
            reader: BufReader::new(File::open(path)?),
            line: String::new(),
            offset: 0,
            records: 0,
        })
    }

    /// The next record and its byte offset, or `None` at the end.
    pub(crate) fn next_record(&mut self) -> Result<Option<(u64, Change)>, Error> {
        self.line.clear();
        let read = self.reader.read_line(&mut self.line)?;
        if read == 0 {
            return Ok(None);
        }
        let at = self.offset;
        self.offset += read as u64;
        self.records += 1;
        let body = self.line.strip_suffix('\n').ok_or_else(|| {
            Error::Failed(format!("{} ends inside a record", self.path.display()))
        })?;
        let change = Change::parse(body).map_err(|why| {
            Error::Failed(format!(
                "{} record {}: {why}",
                self.path.display(),
                self.records
            ))
        })?;
        Ok(Some((at, change)))
    }
}

/// Random access to a listing's records by byte offset.
pub(crate) struct ListingFile {
    path: PathBuf,
    reader: BufReader<File>,
    line: String,
}

impl ListingFile {
    pub(crate) fn open(path: &Path) -> Result<Self, Error> {
        Ok(Self {
            path: path.to_path_buf(),
            reader: BufReader::new(File::open(path)?),
            line: String::new(),
        })
    }

    pub(crate) fn at(&mut self, offset: u64) -> Result<Change, Error> {
        self.reader.seek(SeekFrom::Start(offset))?;
        self.line.clear();
        self.reader.read_line(&mut self.line)?;
        let body = self.line.strip_suffix('\n').ok_or_else(|| {
            Error::Failed(format!(
                "{} has no record at offset {offset}",
                self.path.display()
            ))
        })?;
        Change::parse(body)
            .map_err(|why| Error::Failed(format!("{} at {offset}: {why}", self.path.display())))
    }
}

/// Append the records of `listings`, in order, to the new file `out`.
pub(crate) fn concatenate(listings: &[&Path], out: &Path) -> Result<(), Error> {
    let mut writer = BufWriter::new(File::create(out)?);
    for path in listings {
        std::io::copy(&mut File::open(path)?, &mut writer)?;
    }
    writer.flush()?;
    Ok(())
}

/// Where two listings first part, if they do.
pub(crate) struct Comparison {
    pub expected: u64,
    pub actual: u64,
    /// The 1-based record number and the two records there (`None` past
    /// one side's end).
    pub first_difference: Option<(u64, Option<String>, Option<String>)>,
}

impl Comparison {
    pub(crate) fn is_equal(&self) -> bool {
        self.first_difference.is_none()
    }

    /// Print the outcome under `label`; on a difference, the record number
    /// and both records, each cut to a bounded length.
    pub(crate) fn report(&self, harness: &mut Harness, label: &str) {
        match &self.first_difference {
            None => harness.msg(&format!("  {label}: {} records equal PASS", self.expected)),
            Some((at, expected, actual)) => {
                harness.msg(&format!(
                    "  {label}: {} expected records, {} actual, first difference at record {at} FAIL",
                    self.expected, self.actual
                ));
                let show = |r: &Option<String>| match r {
                    None => "(none: the listing ends)".to_owned(),
                    Some(r) => bounded(r.trim_end()),
                };
                harness.msg(&format!("    expected: {}", show(expected)));
                harness.msg(&format!("    actual:   {}", show(actual)));
            }
        }
    }
}

fn bounded(s: &str) -> String {
    use crate::tunables::CHANGE_PREVIEW_CHARS as MAX;
    match s.char_indices().nth(MAX) {
        Some((cut, _)) => format!("{}...", &s[..cut]),
        None => s.to_owned(),
    }
}

/// Compare the listing `expected`, each record as pbfhogg's writers render
/// it (see the module docs), with the listing `actual` record for record;
/// both are read to their ends, so the counts are whole.
pub(crate) fn compare(expected: &Path, actual: &Path) -> Result<Comparison, Error> {
    let mut left = ListingReader::open(expected)?;
    let mut right = ListingReader::open(actual)?;
    let mut comparison = Comparison {
        expected: 0,
        actual: 0,
        first_difference: None,
    };
    loop {
        let l = left.next_record()?.map(|(_, c)| c.into_pbfhogg_form());
        let r = right.next_record()?.map(|(_, c)| c);
        if l.is_none() && r.is_none() {
            return Ok(comparison);
        }
        comparison.expected += u64::from(l.is_some());
        comparison.actual += u64::from(r.is_some());
        if comparison.first_difference.is_none() && l != r {
            let at = comparison.expected.max(comparison.actual);
            comparison.first_difference = Some((at, l.map(|c| c.record()), r.map(|c| c.record())));
        }
    }
}

/// Compare two plain line files byte for byte, line by line (osmium OPL
/// outputs), with the same report shape as [`compare`].
pub(crate) fn compare_lines(expected: &Path, actual: &Path) -> Result<Comparison, Error> {
    let mut left = BufReader::new(File::open(expected)?);
    let mut right = BufReader::new(File::open(actual)?);
    let mut comparison = Comparison {
        expected: 0,
        actual: 0,
        first_difference: None,
    };
    let (mut l, mut r) = (String::new(), String::new());
    loop {
        l.clear();
        r.clear();
        let lr = left.read_line(&mut l)?;
        let rr = right.read_line(&mut r)?;
        if lr == 0 && rr == 0 {
            return Ok(comparison);
        }
        comparison.expected += u64::from(lr > 0);
        comparison.actual += u64::from(rr > 0);
        if comparison.first_difference.is_none() && (lr == 0 || rr == 0 || l != r) {
            let at = comparison.expected.max(comparison.actual);
            let some = |n: usize, s: &String| (n > 0).then(|| s.clone());
            comparison.first_difference = Some((at, some(lr, &l), some(rr, &r)));
        }
    }
}

/// Whether two change files carry the same decompressed content (gzip
/// framing not compared), with a message naming the first differing offset.
pub(crate) fn same_content(a: &Path, b: &Path) -> Result<Option<String>, Error> {
    Ok(osc::first_content_difference(a, b)?.map(|at| {
        format!(
            "{} and {} differ from decompressed byte {at}",
            a.display(),
            b.display()
        )
    }))
}

/// Whether a file exists, an unreadable answer being an error.
pub(crate) fn exists(path: &Path) -> Result<bool, Error> {
    match std::fs::symlink_metadata(path) {
        Ok(_) => Ok(true),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(false),
        Err(e) => Err(e.into()),
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
    use super::*;

    fn change(action: OscAction, opl: &str) -> Change {
        let (kind, id) = opl_identity(opl).unwrap();
        Change {
            action,
            kind,
            id,
            meta: OscMeta {
                version: Some(2),
                timestamp: Some("2020-01-01T00:00:00Z".into()),
                changeset: Some(String::new()),
                uid: None,
                user: Some("a\tb%c\nd".into()),
                visible: Some(String::new()),
            },
            opl: opl.into(),
        }
    }

    #[test]
    fn a_record_round_trips_with_control_characters_in_metadata() {
        let c = change(
            OscAction::Modify,
            "n5 v2 dV c0 t2020-01-01T00:00:00Z i0 u Ta=b x1 y2",
        );
        let line = c.record();
        assert_eq!(line.matches('\n').count(), 1);
        assert_eq!(Change::parse(line.trim_end_matches('\n')).unwrap(), c);
    }

    #[test]
    fn seconds_and_their_iso_spelling_are_inverse() {
        for (secs, iso) in [
            (0, "1970-01-01T00:00:00Z"),
            (951_782_399, "2000-02-28T23:59:59Z"),
            (951_782_400, "2000-02-29T00:00:00Z"),
            (951_868_800, "2000-03-01T00:00:00Z"),
            (1_735_689_599, "2024-12-31T23:59:59Z"),
            (4_294_967_295, "2106-02-07T06:28:15Z"),
        ] {
            assert_eq!(iso_seconds(secs), iso);
            assert_eq!(parse_iso_seconds(iso), Some(secs));
        }
    }

    #[test]
    fn an_escape_is_two_uppercase_hex_digits() {
        assert_eq!(unescape("a%0Ab%25%C2%85").unwrap(), "a\nb%\u{85}");
        for field in ["%+A", "%0a", "%-1", "% A", "%A", "%"] {
            crate::test_support::refused(unescape(field), "bad escape in");
        }
    }

    #[test]
    fn positional_join_encodes_metadata_and_keeps_the_opl_body() {
        let scratch = pbfhogg_test_scratch::scratch();
        let osc = scratch.path().join("input.osc");
        let opl = scratch.path().join("input.opl");
        let listing = scratch.path().join("input.changes");
        std::fs::write(
            &osc,
            r#"<osmChange>
            <delete><way id="-7" changeset="" user="a&#9;b%" visible=""><nd ref="3"/></way></delete>
            <modify><way id="-7" version="0" timestamp="2020-01-01T00:00:00Z"/></modify>
            </osmChange>"#,
        )
        .unwrap();
        let delete = "w-7 v0 dD c0 t i0 u T Nn3";
        let modify = "w-7 v0 dV c0 t2020-01-01T00:00:00Z i0 u T N";
        std::fs::write(&opl, format!("{delete}\n{modify}\n")).unwrap();
        let other = crate::reference::Origin::Other;
        assert_eq!(zip((&osc, other), &opl, &listing).unwrap(), 2);
        assert_eq!(
            std::fs::read_to_string(&listing).unwrap(),
            format!(
                "d\t-\t-\t=\t-\t=a%09b%25\t=\t{delete}\nm\t0\t=2020-01-01T00:00:00Z\t-\t-\t-\t-\t{modify}\n"
            )
        );
    }

    #[test]
    fn a_disagreement_is_charged_by_who_wrote_the_change_file() {
        use crate::reference::Origin;
        let scratch = pbfhogg_test_scratch::scratch();
        let osc = scratch.path().join("input.osc");
        let opl = scratch.path().join("input.opl");
        let listing = scratch.path().join("input.changes");
        std::fs::write(
            &osc,
            r#"<osmChange><modify><node id="1" version="2"/></modify></osmChange>"#,
        )
        .unwrap();
        for (body, what) in [
            ("n2 v2 dV c0 t i0 u T x y\n", "names another object"),
            ("n1 v3 dV c0 t i0 u T x y\n", "another version"),
            ("", "OPL ends early"),
            (
                "n1 v2 dV c0 t i0 u T x y\nn2 v1 dV c0 t i0 u T x y\n",
                "trailing",
            ),
        ] {
            std::fs::write(&opl, body).unwrap();
            assert!(
                matches!(
                    zip((&osc, Origin::Pbfhogg), &opl, &listing),
                    Err(Error::Failed(_))
                ),
                "{what}"
            );
            assert!(
                matches!(
                    zip((&osc, Origin::Other), &opl, &listing),
                    Err(Error::Tool(_))
                ),
                "{what}"
            );
        }
        // An OPL the verifier cannot read is its own failure either way.
        std::fs::write(&opl, "n1 v2 dV c0 t i0 u T x y").unwrap();
        assert!(matches!(
            zip((&osc, Origin::Pbfhogg), &opl, &listing),
            Err(Error::Tool(_))
        ));
        // The scanner's refusal follows the origin too.
        std::fs::write(&osc, "<osmChange><modify><node id=\"1\"></way>").unwrap();
        assert!(matches!(
            zip((&osc, Origin::Pbfhogg), &opl, &listing),
            Err(Error::Failed(_))
        ));
        assert!(matches!(
            zip((&osc, Origin::Other), &opl, &listing),
            Err(Error::Tool(_))
        ));
    }

    #[test]
    fn pbfhogg_writes_a_delete_with_its_body_and_only_an_empty_visible_as_absent() {
        let d = change(
            OscAction::Delete,
            "w9 v2 dD c0 t2020-01-01T00:00:00Z i0 u Ta=b Nn1,n2",
        );
        assert!(d.has_body());
        assert!(d.has_field('N') && !d.has_field('M'));
        let written = d.clone().into_pbfhogg_form();
        assert_eq!(written.opl, d.opl);
        assert_eq!(written.meta.changeset, Some(String::new()));
        assert_eq!(written.meta.visible, None);
        assert_eq!(written.meta.user, d.meta.user);
        let m = change(OscAction::Modify, "n1 v2 dV c0 t i0 u Ta=b x1 y2");
        assert_eq!(m.clone().into_pbfhogg_form().opl, m.opl);
    }

    #[test]
    fn opl_versions_and_timestamps_are_read() {
        let c = change(
            OscAction::Create,
            "n1 v7 dV c0 t1970-01-02T00:00:01Z i0 u T x y",
        );
        assert_eq!(c.opl_version().unwrap(), 7);
        assert_eq!(c.opl_timestamp().unwrap(), Some(86_401));
        let none = change(OscAction::Create, "n1 v0 dV c0 t i0 u T x y");
        assert_eq!(none.opl_timestamp().unwrap(), None);
        assert_eq!(parse_iso_seconds("2000-03-01T00:00:00Z"), Some(951_868_800));
        assert_eq!(parse_iso_seconds("2000-03-01 00:00:00Z"), None);
    }

    #[test]
    fn comparisons_name_the_first_differing_record_and_count_both_sides() {
        let scratch_dir = pbfhogg_test_scratch::scratch();
        let dir = scratch_dir.path().join("fixture");
        std::fs::create_dir_all(&dir).unwrap();
        let a = change(OscAction::Delete, "n1 v2 dD c0 t i0 u Tx=y x1 y1");
        let mut b = a.clone().into_pbfhogg_form();
        let expected = dir.join("e.changes");
        let actual = dir.join("a.changes");
        std::fs::write(&expected, a.record()).unwrap();
        std::fs::write(&actual, b.record()).unwrap();
        assert!(compare(&expected, &actual).unwrap().is_equal());
        // The projection is the expected side's only: an actual empty
        // `visible` differs, and so does an actual that dropped an empty
        // changeset the input carried.
        std::fs::write(&actual, a.record()).unwrap();
        assert!(!compare(&expected, &actual).unwrap().is_equal());
        let mut dropped = b.clone();
        dropped.meta.changeset = None;
        std::fs::write(&actual, dropped.record()).unwrap();
        assert!(!compare(&expected, &actual).unwrap().is_equal());
        // A delete that lost its body, or a missing location written as
        // 0 0, differs.
        for opl in ["n1 v2 dD c0 t i0 u T x y", "n1 v2 dD c0 t i0 u Tx=y x0 y0"] {
            let mut lost = b.clone();
            lost.opl = opl.into();
            std::fs::write(&actual, lost.record()).unwrap();
            assert!(!compare(&expected, &actual).unwrap().is_equal());
        }
        b.action = OscAction::Modify;
        std::fs::write(&actual, format!("{}{}", b.record(), b.record())).unwrap();
        let cmp = compare(&expected, &actual).unwrap();
        assert_eq!((cmp.expected, cmp.actual), (1, 2));
        assert_eq!(cmp.first_difference.unwrap().0, 1);
    }
}
