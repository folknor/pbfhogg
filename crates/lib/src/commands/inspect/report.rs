//! The report that the command line prints: [`InspectReport`] as text.
//!
//! The report is rendered into a caller-supplied writer rather than straight
//! to the process's stdout. A library does not own its host's stdout, and
//! the CLI needs every write error back as a value: `println!` panics when
//! the reader of a pipe has gone away (`pbfhogg inspect x | head -1`), and a
//! returned `io::Error` is what lets the binary end quietly instead.

use std::collections::BTreeMap;
use std::io::{self, Write};

use super::blob_indexes::{BlobIndexSummary, BlobIndexTotals};
use super::format::{
    format_bounds, format_number, format_number_signed, format_replication_timestamp, format_size,
    format_timestamp, yes_no,
};
use super::scan::InspectRequest;
use super::summary::{BlobOrder, BlobRunKind, BlobTotals, FileSummary, IdRange};
use crate::HeaderBlock;
use crate::text_quote::Quoted;
use crate::tunables::{
    ANOMALY_LARGE_DENOMINATOR, ANOMALY_LARGE_NUMERATOR, ANOMALY_SMALL_DENOMINATOR,
    ANOMALY_SMALL_NUMERATOR,
};

/// Which blobs the report describes. Their distribution is of all blobs, whichever
/// this says.
#[doc(hidden)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BlockDetail {
    /// Every blob.
    All,
    /// This many from the start and as many from the end.
    Ends(std::num::NonZeroUsize),
    /// Those that stand out, however many there are.
    Anomalies,
}

/// What the command line's `inspect` prints: the answer of one of the two
/// documented operations, and what was asked for, which decides what is shown.
#[doc(hidden)]
pub struct InspectReport {
    pub(super) file_name: String,
    pub(super) request: InspectRequest,
    answer: Answer,
}

enum Answer {
    Claims(Box<BlobIndexSummary>),
    Decoded(Box<FileSummary>),
}

// ---------------------------------------------------------------------------
// One view of both answers
// ---------------------------------------------------------------------------

/// The sort of a blob, `None` for one without elements.
pub(super) type Sort = Option<BlobRunKind>;

fn label(sort: Sort) -> &'static str {
    match sort {
        Some(BlobRunKind::Nodes) => "Nodes:",
        Some(BlobRunKind::Ways) => "Ways:",
        Some(BlobRunKind::Relations) => "Relations:",
        Some(BlobRunKind::Mixed) => "Mixed:",
        None => "Empty:",
    }
}

pub(super) fn short_label(sort: Sort) -> &'static str {
    match sort {
        Some(BlobRunKind::Nodes) => "nodes",
        Some(BlobRunKind::Ways) => "ways",
        Some(BlobRunKind::Relations) => "relations",
        Some(BlobRunKind::Mixed) => "mixed",
        None => "empty",
    }
}

const SORTS: [Sort; 5] = [
    Some(BlobRunKind::Nodes),
    Some(BlobRunKind::Ways),
    Some(BlobRunKind::Relations),
    Some(BlobRunKind::Mixed),
    None,
];

/// One line of the list of blobs.
pub(super) struct Row {
    pub(super) number: u64,
    pub(super) sort: Sort,
    pub(super) elements: u64,
    pub(super) body_bytes: u64,
    /// Known only by a decode.
    pub(super) raw_bytes: Option<u64>,
}

/// One line of the ID ranges.
#[derive(Clone, Copy)]
pub(super) struct IdLine {
    pub(super) min: i64,
    pub(super) max: i64,
    pub(super) strictly_ascending: Option<bool>,
}

/// What the text and the JSON show, whichever answer it is from.
pub(super) struct View<'a> {
    pub(super) file_size: u64,
    pub(super) header: &'a HeaderBlock,
    pub(super) indexed: bool,
    pub(super) blobs: u64,
    /// In the order of [`SORTS`].
    pub(super) totals: [(Sort, BlobTotals); 5],
    pub(super) nodes: u64,
    /// `None` if not counted: the claims do not say.
    pub(super) tagged_nodes: Option<u64>,
    pub(super) ways: u64,
    pub(super) relations: u64,
    pub(super) order: &'a BlobOrder,
    /// Empty if no blob is to be described.
    pub(super) rows: Vec<Row>,
    /// Nodes, ways, relations. `None` if not asked for.
    pub(super) ids: Option<[Option<IdLine>; 3]>,
    /// What only a decode has.
    pub(super) summary: Option<&'a FileSummary>,
}

impl View<'_> {
    pub(super) fn elements(&self) -> u64 {
        self.nodes + self.ways + self.relations
    }
}

impl InspectReport {
    pub(super) fn from_claims(
        file_name: String,
        request: InspectRequest,
        claims: Box<BlobIndexSummary>,
    ) -> Self {
        Self {
            file_name,
            request,
            answer: Answer::Claims(claims),
        }
    }

    pub(super) fn from_summary(
        file_name: String,
        request: InspectRequest,
        summary: FileSummary,
    ) -> Self {
        Self {
            file_name,
            request,
            answer: Answer::Decoded(Box::new(summary)),
        }
    }

    /// Whether the answer came from the walk over the headers of the blobs, which
    /// decodes no data blob.
    #[must_use]
    pub fn from_blob_indexes(&self) -> bool {
        matches!(self.answer, Answer::Claims(_))
    }

    pub(super) fn view(&self) -> View<'_> {
        match &self.answer {
            Answer::Claims(claims) => self.view_claims(claims),
            Answer::Decoded(summary) => view_summary(summary),
        }
    }

    fn view_claims<'a>(&self, claims: &'a BlobIndexSummary) -> View<'a> {
        let kinds = [&claims.nodes, &claims.ways, &claims.relations];
        let totals = |t: &BlobIndexTotals| BlobTotals {
            blobs: t.blobs,
            frame_bytes: t.frame_bytes,
            elements: t.elements_claimed,
        };
        // The claims always have the IDs, and the report shows them on request.
        let ids = self.request.id_ranges.then(|| {
            kinds.map(|t| {
                t.ids_claimed.map(|r| IdLine {
                    min: r.min,
                    max: r.max,
                    strictly_ascending: r.strictly_ascending,
                })
            })
        });
        let rows = claims.blob_list.iter().flatten().map(|entry| Row {
            number: entry.number,
            sort: Some(entry.kind_claimed.into()),
            elements: entry.elements_claimed,
            body_bytes: entry.body_bytes,
            raw_bytes: None,
        });
        View {
            file_size: claims.file_size,
            header: &claims.header,
            indexed: true,
            blobs: claims.blobs(),
            totals: [
                (SORTS[0], totals(&claims.nodes)),
                (SORTS[1], totals(&claims.ways)),
                (SORTS[2], totals(&claims.relations)),
                (SORTS[3], BlobTotals::default()),
                (SORTS[4], BlobTotals::default()),
            ],
            nodes: claims.nodes.elements_claimed,
            // Indexdata has no number of tagged nodes. Counting them would mean
            // to decode every node blob. In a file without data blobs there are
            // none for certain.
            tagged_nodes: (claims.blobs() == 0).then_some(0),
            ways: claims.ways.elements_claimed,
            relations: claims.relations.elements_claimed,
            order: &claims.order_claimed,
            rows: rows.collect(),
            ids,
            summary: None,
        }
    }
}

fn view_summary(summary: &FileSummary) -> View<'_> {
    let blobs = summary.blobs();
    let line = |r: IdRange| IdLine {
        min: r.min,
        max: r.max,
        strictly_ascending: Some(r.strictly_ascending),
    };
    let rows = summary.blob_list.iter().flatten().map(|blob| Row {
        number: blob.number,
        sort: BlobRunKind::of(blob.kinds),
        elements: blob.elements,
        body_bytes: blob.body_bytes,
        raw_bytes: Some(blob.raw_bytes),
    });
    View {
        file_size: summary.file_size,
        header: &summary.header,
        // No data blob lacks indexdata, so a file with only a header is
        // indexed: the same answer as by the claims and by the probe of the
        // first data blob.
        indexed: summary.indexed_blobs == blobs,
        blobs,
        totals: [
            (SORTS[0], summary.node_blobs),
            (SORTS[1], summary.way_blobs),
            (SORTS[2], summary.relation_blobs),
            (SORTS[3], summary.mixed_blobs),
            (SORTS[4], summary.empty_blobs),
        ],
        nodes: summary.nodes,
        tagged_nodes: Some(summary.tagged_nodes),
        ways: summary.ways,
        relations: summary.relations,
        order: &summary.blob_order,
        rows: rows.collect(),
        ids: summary
            .ids
            .map(|ids| [ids.nodes, ids.ways, ids.relations].map(|range| range.map(line))),
        summary: Some(summary),
    }
}

// ---------------------------------------------------------------------------
// Blobs that stand out
// ---------------------------------------------------------------------------

/// Describe the thresholds used by `inspect --anomalies`.
fn anomaly_threshold_description() -> String {
    let small_percent = 100 * ANOMALY_SMALL_NUMERATOR / ANOMALY_SMALL_DENOMINATOR;
    let large_percent = 100 * ANOMALY_LARGE_NUMERATOR / ANOMALY_LARGE_DENOMINATOR;
    format!("<{small_percent}% or >{large_percent}% of per-type median")
}

pub(super) fn anomaly_blocks(rows: &[Row]) -> Vec<(&Row, &'static str)> {
    let medians = SORTS.map(|sort| (sort, median_elements(rows, sort)));
    let median_of = |sort: Sort| {
        medians
            .iter()
            .find(|(other, _)| *other == sort)
            .and_then(|(_, median)| *median)
    };
    rows.iter()
        .filter_map(|row| {
            let reason = match row.sort {
                None => "empty",
                Some(BlobRunKind::Mixed) => "mixed",
                sort => {
                    // Keep the displayed threshold and these comparisons tied to
                    // the same ratios so CLI help and report output cannot drift.
                    // In 128 bits, since the counts can be claims.
                    let median = u128::from(median_of(sort)?);
                    let elements = u128::from(row.elements);
                    let is_small = elements * u128::from(ANOMALY_SMALL_DENOMINATOR)
                        < median * u128::from(ANOMALY_SMALL_NUMERATOR);
                    let is_large = elements
                        > median * u128::from(ANOMALY_LARGE_NUMERATOR)
                            / u128::from(ANOMALY_LARGE_DENOMINATOR);
                    match (is_small, is_large) {
                        (true, _) => "small",
                        (_, true) => "large",
                        _ => return None,
                    }
                }
            };
            Some((row, reason))
        })
        .collect()
}

fn median_elements(rows: &[Row], sort: Sort) -> Option<u64> {
    let mut values: Vec<u64> = rows
        .iter()
        .filter(|row| row.sort == sort)
        .map(|row| row.elements)
        .collect();
    values.sort_unstable();
    values.get(values.len() / 2).copied()
}

/// The first and the last `limit` of `rows`, or `None` if that leaves none out.
pub(super) fn ends_of(rows: &[Row], limit: usize) -> Option<(&[Row], &[Row])> {
    // Same as `limit * 2 < len`, without the overflow a huge --blocks hits.
    (limit < rows.len().div_ceil(2)).then(|| (&rows[..limit], &rows[rows.len() - limit..]))
}

/// Lowest, highest, median and 99th percentile of the numbers of locations, among
/// the ways that carry any.
pub(super) fn distribution_of_locations(
    counts: &BTreeMap<u32, u64>,
) -> Option<(u32, u32, u32, u32)> {
    let some = || counts.range(1..);
    let (&min, _) = some().next()?;
    let (&max, _) = some().next_back()?;
    let len: u64 = some().map(|(_, ways)| ways).sum();
    let at = |rank| {
        let mut cumulative = 0;
        for (&count, &ways) in some() {
            cumulative += ways;
            if cumulative > rank {
                return count;
            }
        }
        max
    };
    // floor((len - 1) * 99 / 100), without overflowing.
    let n = len - 1;
    let p99_rank = n / 100 * 99 + n % 100 * 99 / 100;
    Some((min, max, at(len / 2), at(p99_rank)))
}

// ---------------------------------------------------------------------------
// The text
// ---------------------------------------------------------------------------

impl InspectReport {
    /// Write the report to `out`, with the sections that were asked for.
    ///
    /// # Errors
    ///
    /// Returns the first error `out` reports.
    pub fn write_report<W: Write>(&self, out: &mut W) -> io::Result<()> {
        let view = self.view();
        self.write_header(out, &view)?;
        writeln!(out)?;
        write_blocks_summary(out, &view)?;
        writeln!(out)?;
        write_elements(out, &view)?;
        writeln!(out)?;
        write_ordering(out, view.order)?;

        if let Some(detail) = self.request.blocks {
            writeln!(out)?;
            write_block_distribution(out, &view.rows)?;
            writeln!(out)?;
            write_blocks(out, &view.rows, detail)?;
        }
        if let Some(ids) = &view.ids {
            writeln!(out)?;
            write_id_ranges(out, ids)?;
        }
        let Some(summary) = view.summary else {
            return Ok(());
        };
        if self.request.extended {
            writeln!(out)?;
            write_extended(out, summary)?;
        }
        if let Some(counts) = &summary.locations_per_way {
            writeln!(out)?;
            write_locations(out, summary.ways, counts)?;
        }
        Ok(())
    }

    fn write_header(&self, out: &mut impl Write, view: &View<'_>) -> io::Result<()> {
        let header = view.header;
        writeln!(
            out,
            "File:     {} ({})",
            Quoted(&self.file_name),
            format_size(view.file_size)
        )?;
        if let Some(prog) = header.writing_program() {
            writeln!(out, "Program:  {}", Quoted(prog))?;
        }

        // Combine features, skip boilerplate (OsmSchema-V0.6, DenseNodes)
        let features: Vec<&str> = header
            .required_features()
            .iter()
            .chain(header.optional_features())
            .map(String::as_str)
            .filter(|f| *f != HeaderBlock::OSM_SCHEMA_V06 && *f != HeaderBlock::DENSE_NODES)
            .collect();
        if let Some((first, rest)) = features.split_first() {
            write!(out, "Features: {}", Quoted(first))?;
            for feature in rest {
                write!(out, ", {}", Quoted(feature))?;
            }
            writeln!(out)?;
        }

        if let Some(bb) = header.bbox() {
            writeln!(
                out,
                "Bbox:     {},{},{},{}",
                bb.left, bb.bottom, bb.right, bb.top
            )?;
        }

        let mut parts = Vec::new();
        if let Some(seq) = header.osmosis_replication_sequence_number() {
            parts.push(format!("seq {seq}"));
        }
        if let Some(ts) = header.osmosis_replication_timestamp() {
            parts.push(format!("timestamp {}", format_replication_timestamp(ts)));
        }
        if let Some(url) = header.osmosis_replication_base_url() {
            parts.push(Quoted(url).to_string());
        }
        if !parts.is_empty() {
            writeln!(out, "Repl:     {}", parts.join(", "))?;
        }

        writeln!(out, "Indexed:  {}", yes_no(view.indexed))
    }
}

fn write_blocks_summary(out: &mut impl Write, view: &View<'_>) -> io::Result<()> {
    writeln!(out, "Blocks:   {} total", view.blobs)?;
    for (sort, totals) in &view.totals {
        if totals.blobs > 0 {
            writeln!(
                out,
                "  {:13}{:>6}  ({} in the file)",
                label(*sort),
                totals.blobs,
                format_size(totals.frame_bytes)
            )?;
        }
    }
    Ok(())
}

fn write_elements(out: &mut impl Write, view: &View<'_>) -> io::Result<()> {
    writeln!(out, "Elements: {} total", format_number(view.elements()))?;
    write!(out, "  {:13}{}", "Nodes:", format_number(view.nodes))?;
    // The suffix asserts a count only when one was measured and is
    // positive; the claims have none, so a report from them prints none.
    if let Some(tagged) = view.tagged_nodes.filter(|&n| n > 0) {
        write!(out, "  ({} tagged)", format_number(tagged))?;
    }
    writeln!(out)?;
    writeln!(out, "  {:13}{}", "Ways:", format_number(view.ways))?;
    writeln!(
        out,
        "  {:13}{}",
        "Relations:",
        format_number(view.relations)
    )
}

fn write_ordering(out: &mut impl Write, order: &BlobOrder) -> io::Result<()> {
    if order.run_count == 0 {
        return writeln!(out, "Ordering: (empty file)");
    }

    let runs = &order.first_runs;
    let labels: Vec<&str> = runs.iter().map(|r| short_label(Some(r.kind))).collect();
    let omitted = order.run_count - runs.len() as u64;
    let sequence = if omitted > 0 {
        format!(
            "{} \u{2192} ... (+{} more segments)",
            labels.join(" \u{2192} "),
            format_number(omitted)
        )
    } else {
        labels.join(" \u{2192} ")
    };

    if order.is_standard() {
        return writeln!(out, "Ordering: {sequence} (strict)");
    }
    writeln!(out, "Ordering: {sequence} (NON-STANDARD)")?;
    let ranges: Vec<String> = runs
        .iter()
        .map(|run| {
            if run.first_blob == run.last_blob {
                format!("block {}", run.first_blob)
            } else {
                format!("blocks {}-{}", run.first_blob, run.last_blob)
            }
        })
        .collect();
    writeln!(out, "          {}", ranges.join("  "))
}

/// Write per-type distribution stats (min/max/median/p99) for block
/// element counts and the sizes of the bodies.
fn write_block_distribution(out: &mut impl Write, rows: &[Row]) -> io::Result<()> {
    writeln!(out, "Block distribution:")?;
    for sort in SORTS {
        let of_sort = || rows.iter().filter(|row| row.sort == sort);
        let mut elements: Vec<u64> = of_sort().map(|row| row.elements).collect();
        if elements.is_empty() {
            continue;
        }
        elements.sort_unstable();
        let mut sizes: Vec<u64> = of_sort().map(|row| row.body_bytes).collect();
        sizes.sort_unstable();

        writeln!(out, "  {}", label(sort))?;
        write_distribution_line(out, "    elements/block:  ", &elements, false)?;
        write_distribution_line(out, "    body bytes/block:", &sizes, true)?;
    }
    Ok(())
}

fn write_blocks(out: &mut impl Write, rows: &[Row], detail: BlockDetail) -> io::Result<()> {
    let with_raw = rows.iter().any(|row| row.raw_bytes.is_some());
    let ends = match detail {
        BlockDetail::Anomalies => {
            let selected = anomaly_blocks(rows);
            writeln!(
                out,
                "Block anomalies ({} of {} - {}):",
                selected.len(),
                rows.len(),
                anomaly_threshold_description()
            )?;
            // The size column goes by what is listed.
            let with_raw = with_raw && !selected.is_empty();
            write_table_head(out, with_raw, "  Reason")?;
            for (row, reason) in selected {
                write_row(out, row, with_raw)?;
                writeln!(out, "  {reason}")?;
            }
            return Ok(());
        }
        BlockDetail::All => None,
        BlockDetail::Ends(limit) => ends_of(rows, limit.get()),
    };
    write_table_head(out, with_raw, "")?;
    let Some((first, last)) = ends else {
        return write_rows(out, rows, with_raw);
    };
    write_rows(out, first, with_raw)?;
    let omitted = rows.len() - first.len() - last.len();
    writeln!(out, "   ...  ({omitted} blocks omitted)")?;
    write_rows(out, last, with_raw)
}

fn write_rows(out: &mut impl Write, rows: &[Row], with_raw: bool) -> io::Result<()> {
    for row in rows {
        write_row(out, row, with_raw)?;
        writeln!(out)?;
    }
    Ok(())
}

fn write_table_head(out: &mut impl Write, with_raw: bool, more: &str) -> io::Result<()> {
    write!(
        out,
        "{:>6}  {:12}{:>8}  {:>10}",
        "Block", "Type", "Elements", "Body"
    )?;
    if with_raw {
        write!(out, "  {:>10}", "Raw")?;
    }
    writeln!(out, "{more}")
}

/// One row of the table, without the end of the line.
fn write_row(out: &mut impl Write, row: &Row, with_raw: bool) -> io::Result<()> {
    write!(
        out,
        "{:>6}  {:12}{:>8}  {:>10}",
        row.number,
        label(row.sort),
        row.elements,
        format_size(row.body_bytes)
    )?;
    if with_raw {
        write!(out, "  {:>10}", format_size(row.raw_bytes.unwrap_or(0)))?;
    }
    Ok(())
}

fn write_id_ranges(out: &mut impl Write, ids: &[Option<IdLine>; 3]) -> io::Result<()> {
    for (label, ids) in ["Nodes:", "Ways:", "Relations:"].into_iter().zip(ids) {
        if let Some(ids) = ids {
            writeln!(
                out,
                "  {:13}{} .. {}   (monotonic: {})",
                label,
                format_number_signed(ids.min),
                format_number_signed(ids.max),
                ids.strictly_ascending
                    .map_or_else(|| "unknown".to_string(), yes_no)
            )?;
        }
    }
    Ok(())
}

fn write_extended(out: &mut impl Write, summary: &FileSummary) -> io::Result<()> {
    if let Some(ids) = summary.ids {
        writeln!(out, "Ordered:  {}", yes_no(ids.in_canonical_order))?;
        writeln!(out, "Negative IDs: {}", yes_no(ids.has_negative()))?;
    }
    if let Some(range) = summary.metadata.and_then(|m| m.timestamps) {
        writeln!(
            out,
            "Timestamps: {} .. {}",
            format_timestamp(range.min),
            format_timestamp(range.max)
        )?;
    }
    if let Some(bounds) = &summary.node_bounds {
        writeln!(out, "Data bbox:  {}", format_bounds(bounds, ","))?;
    }
    // Printed with no objects too: both predicates are false at a zero
    // total, so both lines read `(none)`, as osmium's fileinfo does.
    let elements = summary.elements();
    write_metadata_line(out, "All objects have:", summary, |count| {
        elements > 0 && count == elements
    })?;
    write_metadata_line(out, "Some objects have:", summary, |count| count > 0)
}

fn write_metadata_line(
    out: &mut impl Write,
    label: &str,
    summary: &FileSummary,
    has: impl Fn(u64) -> bool,
) -> io::Result<()> {
    let Some(m) = summary.metadata else {
        return Ok(());
    };
    let attrs: Vec<&str> = [
        ("version", m.with_version),
        ("timestamp", m.with_timestamp),
        ("changeset", m.with_changeset),
        ("uid", m.with_uid),
        ("user", m.with_user),
    ]
    .into_iter()
    .filter(|&(_, count)| has(count))
    .map(|(name, _)| name)
    .collect();
    if attrs.is_empty() {
        writeln!(out, "  {label} (none)")
    } else {
        writeln!(out, "  {label} {}", attrs.join(", "))
    }
}

#[allow(clippy::cast_precision_loss)]
fn write_locations(out: &mut impl Write, ways: u64, counts: &BTreeMap<u32, u64>) -> io::Result<()> {
    if ways == 0 {
        return writeln!(out, "Locations: no ways in file");
    }
    let without = counts.get(&0).copied().unwrap_or(0);
    let with = ways - without;
    for (label, count) in [
        ("Ways with locations:   ", with),
        ("Ways without locations:", without),
    ] {
        let percent = count as f64 / ways as f64 * 100.0;
        writeln!(out, "{label} {} ({percent:.3}%)", format_number(count))?;
    }
    if let Some((min, max, median, p99)) = distribution_of_locations(counts) {
        writeln!(
            out,
            "Coords per way:         min {min}, max {max}, median {median}, p99 {p99}"
        )?;
    }
    Ok(())
}

/// Write a distribution line (min/max/median/p99) for a sorted slice of values.
///
/// `label` is written as-is (should include leading whitespace and trailing colon).
/// `is_bytes` controls formatting: `true` uses `format_size`, `false` uses `format_number`.
#[allow(clippy::cast_precision_loss)]
fn write_distribution_line(
    out: &mut impl Write,
    label: &str,
    sorted: &[u64],
    is_bytes: bool,
) -> io::Result<()> {
    let fmt = if is_bytes { format_size } else { format_number };
    let len = sorted.len();
    let min = sorted[0];
    let max = sorted[len - 1];
    if len == 1 {
        return writeln!(out, "{label} {}", fmt(min));
    }
    let median = sorted[len / 2];
    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
    let p99_idx = ((len as f64 - 1.0) * 0.99) as usize;
    let p99 = sorted[p99_idx.min(len - 1)];
    writeln!(
        out,
        "{label} min {}  max {}  median {}  p99 {}",
        fmt(min),
        fmt(max),
        fmt(median),
        fmt(p99),
    )
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::{BlobRunKind, Row, anomaly_blocks, distribution_of_locations};

    fn row(sort: super::Sort, elements: u64) -> Row {
        Row {
            number: 1,
            sort,
            elements,
            body_bytes: 1,
            raw_bytes: Some(1),
        }
    }

    #[test]
    fn empty_and_mixed_blobs_are_anomalies() {
        let rows = [row(None, 0), row(Some(BlobRunKind::Mixed), 3)];
        let reasons: Vec<&str> = anomaly_blocks(&rows).iter().map(|(_, why)| *why).collect();
        assert_eq!(reasons, ["empty", "mixed"]);
    }

    /// A count can be a false claim of any size. The largest is not large beside
    /// itself.
    #[test]
    fn anomalies_are_judged_without_overflow() {
        let nodes = Some(BlobRunKind::Nodes);
        assert!(anomaly_blocks(&[row(nodes, u64::MAX)]).is_empty());
        let rows = [
            row(nodes, u64::MAX),
            row(nodes, u64::MAX),
            row(nodes, u64::MAX / 2 - 1),
        ];
        let found = anomaly_blocks(&rows);
        assert_eq!(found.len(), 1);
        assert_eq!(
            (found[0].0.elements, found[0].1),
            (u64::MAX / 2 - 1, "small")
        );
    }

    /// The order statistics are those of the sorted list of ways with locations.
    /// Ways without any are left out.
    #[test]
    fn location_distribution_matches_sorted_order_statistics() {
        for len in [0, 1, 2, 99, 100, 101, 1000] {
            let values: Vec<u32> = (0..len).map(|i| (i * 37) % 19).collect();
            let mut counts = std::collections::BTreeMap::new();
            for &value in &values {
                *counts.entry(value).or_default() += 1;
            }
            let mut some: Vec<u32> = values.into_iter().filter(|&v| v > 0).collect();
            some.sort_unstable();
            let n = some.len();
            let expected =
                (n > 0).then(|| (some[0], some[n - 1], some[n / 2], some[(n - 1) * 99 / 100]));
            assert_eq!(distribution_of_locations(&counts), expected, "{len}");
        }
    }
}
