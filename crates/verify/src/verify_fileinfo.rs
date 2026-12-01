//! What verify reads from `osmium fileinfo -e --no-crc`: osmium's own
//! reading of a file's decoded objects, a reference run like any other
//! (`crate::reference`), its human-readable report on stdout written to a
//! file in the check's directory and read back for the fields below, every
//! other line skipped.
//!
//! The report is read as text, not as `-j` JSON: osmium's JSON writer reads
//! the corners of the decoded node bounding box unconditionally, and a box no
//! valid node location extended throws `invalid_location` before anything is
//! written (`command_fileinfo.cpp`, `JSONOutput::data`). That refuses every
//! file holding no node with a valid location - a way-only or relation-only
//! file, or one whose nodes are all deleted records - although the counts and
//! order flags are known. The text writer prints the same box as
//! `(undefined)` and the same values below, from the same counters and the
//! same `get_smallest` / `get_largest` helpers.
//!
//! - `Objects ordered (by type and id)`: `no` when an object's ID steps down
//!   from the previous one of its kind under libosmium's `id_order` (0, the
//!   negatives by ascending absolute value, the positives: the canonical
//!   order pbfhogg uses) or its kind comes after a later kind's.
//! - `Multiple versions of same object`: `yes` when an object repeats the
//!   previous object's kind and ID. osmium judges it only on an ordered file
//!   and prints `unknown (because objects in file are unordered)` otherwise;
//!   either pairing the other way is a malformed report.
//! - `Number of`, `Smallest` and `Largest` `node` / `way` / `relation` (`ID`)
//!   per kind; minimum and maximum mean nothing for a kind with no object.
//!
//! The values are read from the indented lines after the report's last line
//! that is exactly `Data:`, up to the next section. The file name and the header's option values are printed
//! before it and can hold any text, so nothing they hold is read as a value;
//! each field must appear there exactly once.
//!
//! One run of a file serves every check that reads it: the run id, argv and
//! sink name are fixed here, so the reference cache keys it by the file's
//! content alone.

#![allow(
    dead_code,
    reason = "shared verifier helpers consumed by the remaining family slices"
)]

use std::path::Path;

use crate::error::Error;
use crate::harness::Harness;
use crate::reference::ToolRun;

/// osmium's reading of one file.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct FileInfo {
    pub ordered: bool,
    /// `None` where osmium does not say: on an unordered file.
    pub multiple_versions: Option<bool>,
    /// Objects per kind: node, way, relation.
    pub counts: [u64; 3],
    pub min_ids: [i64; 3],
    pub max_ids: [i64; 3],
}

impl FileInfo {
    /// Whether the objects strictly ascend by kind and then ID: ordered and
    /// no ID repeated.
    pub fn strictly_ordered(&self) -> bool {
        self.ordered && self.multiple_versions == Some(false)
    }

    /// The lowest ID of a kind with objects that is negative, as
    /// `(kind index, id)`.
    pub fn negative_id(&self) -> Option<(usize, i64)> {
        (0..3).find_map(|kind| {
            (self.counts[kind] > 0 && self.min_ids[kind] < 0).then_some((kind, self.min_ids[kind]))
        })
    }

    /// The lowest and highest ID of `kind`, `None` without objects.
    pub fn range(&self, kind: usize) -> Option<(i64, i64)> {
        (self.counts[kind] > 0).then_some((self.min_ids[kind], self.max_ids[kind]))
    }
}

const KINDS: [&str; 3] = ["node", "way", "relation"];
const ORDERED: &str = "Objects ordered (by type and id)";
const VERSIONS: &str = "Multiple versions of same object";
const UNKNOWN: &str = "unknown (because objects in file are unordered)";

/// One field of the Data section, read once.
struct Field<'a> {
    name: String,
    value: Option<&'a str>,
}

impl<'a> Field<'a> {
    fn new(name: impl Into<String>) -> Self {
        Self {
            name: name.into(),
            value: None,
        }
    }

    fn take(&mut self, line: &'a str) -> Result<(), String> {
        let Some(value) = line
            .strip_prefix("  ")
            .and_then(|rest| rest.strip_prefix(self.name.as_str()))
            .and_then(|rest| rest.strip_prefix(": "))
        else {
            return Ok(());
        };
        if self.value.replace(value).is_some() {
            return Err(format!("{:?} appears twice", self.name));
        }
        Ok(())
    }

    fn value(&self) -> Result<&'a str, String> {
        self.value.ok_or_else(|| format!("no {:?} line", self.name))
    }

    fn number<T: std::str::FromStr>(&self) -> Result<T, String> {
        let value = self.value()?;
        value
            .parse()
            .map_err(|_| format!("{:?} is not a number: {value:?}", self.name))
    }
}

fn yes_no(field: &Field<'_>) -> Result<bool, String> {
    match field.value()? {
        "yes" => Ok(true),
        "no" => Ok(false),
        other => Err(format!("{:?} is neither yes nor no: {other:?}", field.name)),
    }
}

pub(super) fn parse(mut reader: impl std::io::Read) -> Result<FileInfo, String> {
    let mut bytes = Vec::new();
    reader.read_to_end(&mut bytes).map_err(|e| e.to_string())?;
    // Only the Data section is decoded as text: what precedes it may hold
    // any bytes.
    let start = bytes
        .split(|&b| b == b'\n')
        .scan(0usize, |at, line| {
            let begin = *at;
            *at += line.len() + 1;
            Some((begin, line))
        })
        .filter(|(_, line)| *line == b"Data:")
        .last()
        .map(|(begin, _)| begin)
        .ok_or("no Data: section")?;
    let data = std::str::from_utf8(&bytes[start..])
        .map_err(|_| "the Data: section is not UTF-8".to_owned())?;

    let mut ordered = Field::new(ORDERED);
    let mut versions = Field::new(VERSIONS);
    let mut counts = KINDS.map(|k| Field::new(format!("Number of {k}s")));
    let mut minima = KINDS.map(|k| Field::new(format!("Smallest {k} ID")));
    let mut maxima = KINDS.map(|k| Field::new(format!("Largest {k} ID")));
    // The section's own lines are indented; the next unindented line
    // (`Metadata:`) ends it.
    for line in data
        .lines()
        .skip(1)
        .take_while(|line| line.starts_with(' '))
    {
        ordered.take(line)?;
        versions.take(line)?;
        for field in counts.iter_mut().chain(&mut minima).chain(&mut maxima) {
            field.take(line)?;
        }
    }
    let ordered = yes_no(&ordered)?;
    let multiple_versions = match (ordered, versions.value()?) {
        (true, _) => Some(yes_no(&versions)?),
        (false, UNKNOWN) => None,
        (false, other) => {
            return Err(format!(
                "an unordered file whose {VERSIONS:?} is {other:?}, not {UNKNOWN:?}"
            ));
        }
    };
    let numbers = |fields: &[Field<'_>; 3]| -> Result<[i64; 3], String> {
        Ok([
            fields[0].number()?,
            fields[1].number()?,
            fields[2].number()?,
        ])
    };
    Ok(FileInfo {
        ordered,
        multiple_versions,
        counts: [
            counts[0].number()?,
            counts[1].number()?,
            counts[2].number()?,
        ],
        min_ids: numbers(&minima)?,
        max_ids: numbers(&maxima)?,
    })
}

/// `info` in the layout `osmium fileinfo -e --no-crc` prints, with a node
/// bounding box osmium reports undefined: what a fake osmium answers. The
/// parser is held to a verbatim osmium report separately, so this layout
/// cannot drift from osmium's unnoticed.
pub(crate) fn render(info: &FileInfo) -> String {
    let yes_no = |b: bool| if b { "yes" } else { "no" };
    let versions = info
        .multiple_versions
        .map_or(UNKNOWN, |repeats| yes_no(repeats));
    let mut text = format!(
        "File:\n  Name: fixture\n  Format: PBF\n  Compression: none\n  Size: 1\nHeader:\n  \
         Bounding boxes:\n  With history: no\n  Options:\nData:\n  Bounding box: (undefined)\n  \
         {ORDERED}: {}\n  {VERSIONS}: {versions}\n  CRC32: not calculated (use --crc/-c to \
         enable)\n  Number of changesets: 0\n",
        yes_no(info.ordered)
    );
    for (kind, count) in KINDS.iter().zip(info.counts) {
        text.push_str(&format!("  Number of {kind}s: {count}\n"));
    }
    text.push_str("  Smallest changeset ID: 0\n");
    for (kind, id) in KINDS.iter().zip(info.min_ids) {
        text.push_str(&format!("  Smallest {kind} ID: {id}\n"));
    }
    text.push_str("  Largest changeset ID: 0\n");
    for (kind, id) in KINDS.iter().zip(info.max_ids) {
        text.push_str(&format!("  Largest {kind} ID: {id}\n"));
    }
    text.push_str("Metadata:\n");
    text
}

/// osmium fileinfo of `pbf` (and who wrote it), its report at `report` (a
/// `.txt` file in the check's directory). Exit 0 only; a report that does not
/// read is an error.
pub(crate) fn fileinfo(
    harness: &mut Harness,
    (pbf, origin): (&Path, crate::reference::Origin),
    report: &Path,
) -> Result<FileInfo, Error> {
    let run = ToolRun::osmium("fileinfo-e.2")
        .args(&["fileinfo", "-e", "--no-crc"])
        .input(pbf, origin);
    let captured = harness.reference(&run, report)?;
    harness.require_success(&captured, "osmium fileinfo -e")?;
    let file = std::fs::File::open(report)
        .map_err(|e| Error::Failed(format!("cannot open {}: {e}", report.display())))?;
    let info = parse(std::io::BufReader::new(file)).map_err(|why| {
        Error::Failed(format!(
            "cannot read the osmium fileinfo report {}: {why}",
            report.display()
        ))
    })?;
    narrate_fileinfo(harness, pbf, &info);
    Ok(info)
}

/// Print the ID projection, including when a byte-identical sequence of
/// data payloads lets another case reuse this reading.
pub(crate) fn narrate_fileinfo(harness: &mut Harness, pbf: &Path, info: &FileInfo) {
    harness.msg(&format!(
        "  osmium fileinfo {}: {} nodes, {} ways, {} relations, {}",
        pbf.display(),
        info.counts[0],
        info.counts[1],
        info.counts[2],
        match (info.ordered, info.multiple_versions) {
            (false, _) => "not ordered",
            (true, Some(true)) => "ordered, an ID repeated",
            (true, _) => "ordered, no ID repeated",
        }
    ));
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]
    use super::*;

    /// A report osmium 1.19.1 printed for a sorted, way-only file repeating
    /// way 10, verbatim but for the file name; its `-j` run of the same file
    /// exits 1 with "Invalid location".
    const WAY_ONLY: &str = "File:
  Name: ways.osm.pbf
  Format: PBF
  Compression: none
  Size: 169
Header:
  Bounding boxes:
  With history: no
  Options:
    generator=osmium/1.19.1
    pbf_dense_nodes=true
    pbf_optional_feature_0=Sort.Type_then_ID
    sorting=Type_then_ID
Data:
  Bounding box: (undefined)
  Timestamps:
    First: 2020-01-01T00:00:00Z
    Last: 2020-01-02T00:00:00Z
  Objects ordered (by type and id): yes
  Multiple versions of same object: yes
    WARNING! This is different from the setting in the header.
  CRC32: not calculated (use --crc/-c to enable)
  Number of changesets: 0
  Number of nodes: 0
  Number of ways: 3
  Number of relations: 0
  Smallest changeset ID: 0
  Smallest node ID: 0
  Smallest way ID: 10
  Smallest relation ID: 0
  Largest changeset ID: 0
  Largest node ID: 0
  Largest way ID: 11
  Largest relation ID: 0
  Number of buffers: 1 (avg 3 objects per buffer)
  Sum of buffer sizes: 240 (0 GB)
  Sum of buffer capacities: 65536 (0 GB, 0% full)
Metadata:
  All objects have following metadata attributes: all
  Some objects have following metadata attributes: all
";

    fn ordered() -> FileInfo {
        FileInfo {
            ordered: true,
            multiple_versions: Some(false),
            counts: [2, 1, 0],
            min_ids: [1, 10, 0],
            max_ids: [2, 10, 0],
        }
    }

    #[test]
    fn osmiums_own_report_of_a_way_only_file_reads() {
        let info = parse(WAY_ONLY.as_bytes()).unwrap();
        assert_eq!(
            info,
            FileInfo {
                ordered: true,
                multiple_versions: Some(true),
                counts: [0, 3, 0],
                min_ids: [0, 10, 0],
                max_ids: [0, 11, 0],
            }
        );
        assert_eq!(info.range(0), None);
        assert_eq!(info.range(1), Some((10, 11)));
    }

    #[test]
    fn the_rendered_layout_reads_back() {
        for info in [
            ordered(),
            FileInfo {
                ordered: false,
                multiple_versions: None,
                ..ordered()
            },
            FileInfo {
                multiple_versions: Some(true),
                min_ids: [-4, 10, 0],
                ..ordered()
            },
        ] {
            assert_eq!(parse(render(&info).as_bytes()).unwrap(), info);
        }
        assert_eq!(
            parse(render(&ordered()).as_bytes()).unwrap().negative_id(),
            None
        );
    }

    #[test]
    fn an_unordered_report_needs_no_repeat_flag_and_an_ordered_one_does() {
        let unordered = WAY_ONLY
            .replace(
                "Objects ordered (by type and id): yes",
                "Objects ordered (by type and id): no",
            )
            .replace(
                "Multiple versions of same object: yes",
                "Multiple versions of same object: unknown (because objects in file are unordered)",
            );
        let info = parse(unordered.as_bytes()).unwrap();
        assert!(!info.strictly_ordered());
        assert_eq!(info.multiple_versions, None);
        crate::test_support::refused(
            parse(
                WAY_ONLY
                    .replace(
                        "Multiple versions of same object: yes",
                        "Multiple versions of same object: unknown (because objects in file are \
                         unordered)",
                    )
                    .as_bytes(),
            ),
            "is neither yes nor no",
        );
        crate::test_support::refused(
            parse(
                WAY_ONLY
                    .replace(
                        "Objects ordered (by type and id): yes",
                        "Objects ordered (by type and id): no",
                    )
                    .as_bytes(),
            ),
            "an unordered file whose",
        );
        crate::test_support::refused(
            parse(
                WAY_ONLY
                    .replace("  Multiple versions of same object: yes\n", "")
                    .as_bytes(),
            ),
            "no \"Multiple versions of same object\" line",
        );
    }

    #[test]
    fn a_negative_minimum_counts_only_for_a_kind_with_objects() {
        let negative = render(&FileInfo {
            min_ids: [-4, 10, 0],
            ..ordered()
        });
        assert_eq!(
            parse(negative.as_bytes()).unwrap().negative_id(),
            Some((0, -4))
        );
        let empty_kind = render(&FileInfo {
            min_ids: [1, 10, -3],
            ..ordered()
        });
        assert_eq!(parse(empty_kind.as_bytes()).unwrap().negative_id(), None);
    }

    #[test]
    fn only_the_last_data_section_is_read_and_each_field_once() {
        // A header option value carrying lines of its own comes before the
        // real section and is never read.
        let forged = WAY_ONLY.replace(
            "    sorting=Type_then_ID\n",
            "    sorting=Type_then_ID\nData:\n  Number of ways: 99\n  \u{fffd}\n",
        );
        assert_eq!(parse(forged.as_bytes()).unwrap().counts, [0, 3, 0]);
        let mut binary = b"File:\n  Name: \xff\xfe\n".to_vec();
        binary.extend_from_slice(WAY_ONLY.split_once("File:\n").unwrap().1.as_bytes());
        assert_eq!(parse(&binary[..]).unwrap().counts, [0, 3, 0]);
        crate::test_support::refused(
            parse(
                WAY_ONLY
                    .replace(
                        "  Number of ways: 3\n",
                        "  Number of ways: 3\n  Number of ways: 3\n",
                    )
                    .as_bytes(),
            ),
            "\"Number of ways\" appears twice",
        );
        crate::test_support::refused(
            parse(
                WAY_ONLY
                    .replace("Smallest way ID: 10", "Smallest way ID: ten")
                    .as_bytes(),
            ),
            "\"Smallest way ID\" is not a number",
        );
        crate::test_support::refused(parse(&b"File:\n"[..]), "no Data: section");
        // A field the Data section lacks is not taken from a later section.
        let misplaced = WAY_ONLY
            .replace("  Number of ways: 3\n", "")
            .replace("Metadata:\n", "Metadata:\n  Number of ways: 3\n");
        crate::test_support::refused(parse(misplaced.as_bytes()), "no \"Number of ways\" line");
    }
}
