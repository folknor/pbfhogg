//! One blob's tags, counted through the block validator
//! ([`BlockBuffer::project`]) instead of a built block, and merged into the
//! run's [`CountTable`] by the worker that decoded the blob.
//!
//! The [`TagRuns`] projection records where each selected element's tag
//! arrays lie; nothing is read from them until the blob has been accepted
//! (validation, string table UTF-8, kind claim), so a refused blob counts
//! nothing. The accepted arrays are then read once as SID pairs. The
//! block's cached predicate masks select the key row and pair row independently
//! before either counter is updated. Selected rows are resolved for the
//! merge by text, so duplicate string table entries fold into one row.
//!
//! Block validation refused any key or value index past
//! the string table, so on an accepted blob every index resolves, as it does
//! for `TagIter` and `DenseTagIter`; one that does not is a broken internal
//! invariant and an error. Index 0 is looked up like any other index, and a
//! dense `0` is a terminator only in key position.

use rustc_hash::FxHashMap;

use super::Selection;
use super::table::{CountTable, Shard, key_hash, pair_hash};
use crate::ElementKind;
use crate::commands::tag_select::MaskScratch;
use crate::error::{Error, Result};
use crate::owned::TypeFilter;
use crate::read::block::{BlockBuffer, GroupProjection, ValidatedBlock};
use crate::read::project_ids::Span;
use crate::read::wire::{
    Cursor, PackedUint32Iter, WireDenseInfo, WireDenseNodes, WireInfo, WireNode, WireRelation,
    WireWay,
};
use crate::tunables::{MAX_RETAINED_SCRATCH_CAPACITY, TAGS_COUNT_ROTATION_STEP as ROTATION_STEP};

/// Where one selected element's, or one dense group's, tags lie.
#[derive(Clone, Copy)]
enum TagRun {
    /// A plain node, way or relation: its `keys` and `vals` arrays.
    Plain {
        kind: ElementKind,
        keys: Span,
        vals: Span,
    },
    /// A dense group's `keys_vals` array: every node's run, in order.
    Dense(Span),
}

/// The projection: the tag arrays of the elements `admits` selects, by
/// position. Element order does not matter to a count, so the validator's
/// order (plain nodes, ways, relations, then the dense message) is kept.
pub(super) struct TagRuns<'s> {
    admits: TypeFilter,
    runs: &'s mut Vec<TagRun>,
}

impl<'s> TagRuns<'s> {
    /// The projection recording into `runs`, which it clears.
    fn new(admits: TypeFilter, runs: &'s mut Vec<TagRun>) -> Self {
        runs.clear();
        TagRuns { admits, runs }
    }

    fn plain(&mut self, kind: ElementKind, keys: &[u8], vals: &[u8]) {
        // Validation holds the two arrays to one length, so an element with
        // no keys has no tags.
        if !keys.is_empty() && self.admits.admits(kind) {
            self.runs.push(TagRun::Plain {
                kind,
                keys: Span::of(keys),
                vals: Span::of(vals),
            });
        }
    }
}

impl GroupProjection for TagRuns<'_> {
    fn node(&mut self, node: &WireNode<'_>, _info: Option<&WireInfo>) {
        self.plain(ElementKind::Node, node.keys_data, node.vals_data);
    }

    fn way(&mut self, way: &WireWay<'_>, _info: Option<&WireInfo>, _: usize) {
        self.plain(ElementKind::Way, way.keys_data, way.vals_data);
    }

    fn relation(&mut self, relation: &WireRelation<'_>, _info: Option<&WireInfo>) {
        self.plain(
            ElementKind::Relation,
            relation.keys_data,
            relation.vals_data,
        );
    }

    fn dense(
        &mut self,
        dense: &WireDenseNodes<'_>,
        _ids: usize,
        _info: Option<&WireDenseInfo<'_>>,
    ) {
        if !dense.keys_vals_data.is_empty() && self.admits.admits(ElementKind::Node) {
            self.runs
                .push(TagRun::Dense(Span::of(dense.keys_vals_data)));
        }
    }
}

/// One distinct selected row of a blob, waiting to be merged: its shard,
/// hash, string table indices (no value index for a key row) and count.
struct Pending {
    shard: usize,
    hash: u64,
    key: u32,
    value: Option<u32>,
    count: u64,
}

use crate::tunables::TAGS_COUNT_KEY_PAGE_SIDS;

type KeyPage = [u64; TAGS_COUNT_KEY_PAGE_SIDS];

#[derive(Default)]
struct KeyCounts {
    page_slots: FxHashMap<usize, usize>,
    pages: Vec<KeyPage>,
    touched: Vec<(u32, usize)>,
    last_page: Option<(usize, usize)>,
}

impl KeyCounts {
    fn add(&mut self, sid: u32) {
        let index = sid as usize;
        let page = index / TAGS_COUNT_KEY_PAGE_SIDS;
        let slot = match self.last_page {
            Some((last, slot)) if last == page => slot,
            _ => {
                let next = self.page_slots.len();
                let slot = *self.page_slots.entry(page).or_insert(next);
                if slot == self.pages.len() {
                    self.pages.push([0; TAGS_COUNT_KEY_PAGE_SIDS]);
                }
                self.last_page = Some((page, slot));
                slot
            }
        };
        let count = &mut self.pages[slot][index % TAGS_COUNT_KEY_PAGE_SIDS];
        if *count == 0 {
            self.touched.push((sid, slot));
        }
        *count += 1;
    }

    fn drain(&mut self) -> impl Iterator<Item = (u32, u64)> + '_ {
        self.page_slots.clear();
        self.last_page = None;
        let pages = &mut self.pages;
        self.touched.drain(..).map(move |(sid, slot)| {
            let count = &mut pages[slot][sid as usize % TAGS_COUNT_KEY_PAGE_SIDS];
            (sid, std::mem::take(count))
        })
    }

    fn release_outliers(&mut self) {
        if self.pages.capacity().saturating_mul(size_of::<KeyPage>())
            > MAX_RETAINED_SCRATCH_CAPACITY
        {
            *self = Self::default();
        } else {
            crate::retention::release_scratch(&mut self.touched);
        }
    }
}

/// A worker's tally scratch, reused across its blobs.
pub(super) struct BlobTally {
    runs: Vec<TagRun>,
    masks: MaskScratch,
    /// Selected pair-row occurrences per (key SID, value SID), across kinds.
    pairs: FxHashMap<(u32, u32), u64>,
    /// Selected key-row occurrences per SID, across kinds and values.
    key_rows: KeyCounts,
    pending: Vec<Pending>,
    /// Runs of `pending` (index ranges) whose shard a peer held on the
    /// merge's first pass.
    deferred: Vec<(usize, usize)>,
    /// Where the next blob starts walking the shards. Seeded per worker and
    /// stepped per blob, so workers do not all queue on the same shard.
    rotation: usize,
}

impl BlobTally {
    /// A worker's scratch; `seed` sets where its first blob starts.
    pub(super) fn new(seed: usize) -> Self {
        BlobTally {
            runs: Vec::new(),
            masks: MaskScratch::default(),
            pairs: FxHashMap::default(),
            key_rows: KeyCounts::default(),
            pending: Vec::new(),
            deferred: Vec::new(),
            rotation: seed.wrapping_mul(ROTATION_STEP),
        }
    }

    /// Count one blob's selected tags into `table`, as `selection` says: a
    /// tag counts in its key row when a key expression whose type prefix
    /// admits the element's kind matches it, and in its pair row when a pair
    /// expression does, each independently.
    pub(super) fn add_blob(
        &mut self,
        buffer: BlockBuffer<'_>,
        admits: TypeFilter,
        selection: &Selection<'_>,
        table: &CountTable,
        cancel: &crate::host::Recorder,
    ) -> Result<()> {
        let admits = TypeFilter {
            nodes: admits.nodes && selection.0.admits(ElementKind::Node),
            ways: admits.ways && selection.0.admits(ElementKind::Way),
            relations: admits.relations && selection.0.admits(ElementKind::Relation),
        };
        let (TagRuns { .. }, accepted) =
            buffer.project(|_, _| TagRuns::new(admits, &mut self.runs))?;
        self.count(&accepted, selection)?;
        self.prepare_rows(&accepted)?;
        self.merge(&accepted, table, cancel)?;
        self.release_outliers();
        Ok(())
    }

    fn count(&mut self, accepted: &ValidatedBlock<'_>, selection: &Selection<'_>) -> Result<()> {
        self.pairs.clear();
        let mut masks = self
            .masks
            .block(&selection.0, |sid| accepted.string(sid as usize));
        walk_tags(&self.runs, accepted, |kind, key, value| {
            let hits = masks.rows(kind, key, value)?;
            if hits.key {
                self.key_rows.add(key);
            }
            if hits.pair {
                *self.pairs.entry((key, value)).or_insert(0) += 1;
            }
            Ok(())
        })
    }

    /// Resolve and hash distinct accepted rows for the shard merge.
    fn prepare_rows(&mut self, accepted: &ValidatedBlock<'_>) -> Result<()> {
        let BlobTally {
            pairs,
            key_rows,
            pending,
            ..
        } = self;
        pending.clear();
        for (&(key, value), &count) in pairs.iter() {
            let (k, v) = strings(accepted, key, value)?;
            let hash = pair_hash(k.as_bytes(), v.as_bytes());
            pending.push(Pending {
                shard: CountTable::shard_of(hash),
                hash,
                key,
                value: Some(value),
                count,
            });
        }
        // Two SIDs holding the same text stay two entries here. The shard
        // adds both to the one row by bytes.
        for (key, count) in key_rows.drain() {
            let hash = key_hash(string(accepted, key)?.as_bytes());
            pending.push(Pending {
                shard: CountTable::shard_of(hash),
                hash,
                key,
                value: None,
                count,
            });
        }
        pending.sort_unstable_by_key(|p| p.shard);
        Ok(())
    }

    /// Merge the pending rows into `table`, one shard locked at a time,
    /// starting at this blob's rotation and wrapping, in two passes. The
    /// first probes each shard once without waiting and passes over one a
    /// peer holds; the second visits each passed-over shard once, waiting
    /// for it if it is still held. A worker therefore parks only after it
    /// has merged every shard it found free. Cancellation is checked once
    /// per shard, before its first-pass probe, so the number of checkpoints
    /// a blob passes does not depend on contention. The rows stay borrowed from `accepted` throughout; the
    /// passed-over runs are the only added scratch (at most one per shard).
    /// The time spent blocked reaches the table's
    /// `tags_count_shard_lock_wait_ns` once per blob, outside any shard
    /// lock.
    ///
    /// Partition owners (owner threads holding shards exclusively, workers
    /// handing them copied rows through bounded queues) were built and
    /// measured against this on warm Germany `*=*` pair counting: 16
    /// owners beside the 32 decode workers measured within about 1% of the
    /// pass-over merge's wall, at the cost of a copy of every row, 16 more
    /// threads and about 60 MB more peak memory; with 8 owners, workers
    /// blocked on full queues. The
    /// cells are in `reference/performance/inspect.md`, "Shard lock
    /// deferral and partition owners".
    fn merge(
        &mut self,
        accepted: &ValidatedBlock<'_>,
        table: &CountTable,
        cancel: &crate::host::Recorder,
    ) -> Result<()> {
        let start = self.rotation % table.shard_count();
        self.rotation = self.rotation.wrapping_add(ROTATION_STEP);
        let split = self.pending.partition_point(|p| p.shard < start);
        let (head, tail) = self.pending.split_at(split);
        let pending = &self.pending;
        let deferred = &mut self.deferred;
        deferred.clear();
        // First pass: each shard's run of rows, in rotation order, passing
        // over a shard a peer holds. Each run's one cancellation checkpoint
        // is here, so the checkpoint count does not depend on contention.
        let runs = shard_runs(tail)
            .map(|(from, to)| (from + split, to + split))
            .chain(shard_runs(head));
        // loop-ends: one probe per shard run of this blob, never repeated;
        // a held shard goes to the second pass instead of being retried
        for run in runs {
            cancel.check()?;
            match table.try_lock(pending[run.0].shard)? {
                Some(mut shard) => add_rows(&mut shard, &pending[run.0..run.1], accepted)?,
                None => {
                    table.note_passed_over();
                    deferred.push(run);
                }
            }
        }
        // Second pass: the passed-over shards, waiting for each. Their
        // checkpoints were taken on the first pass.
        if !deferred.is_empty() {
            table.note_blocking_pass();
        }
        let mut waited_ns = 0;
        let merged = deferred.iter().try_for_each(|&(from, to)| {
            let mut shard = table.lock(pending[from].shard, &mut waited_ns)?;
            add_rows(&mut shard, &pending[from..to], accepted)
        });
        table.add_lock_wait(waited_ns);
        merged
    }

    /// Drop scratch one outlier blob grew past
    /// `MAX_RETAINED_SCRATCH_CAPACITY`, so a worker does not pin it for the
    /// rest of the run. The table's figure is an estimate (buckets times
    /// entry size).
    fn release_outliers(&mut self) {
        let over = |capacity: usize, size: usize| {
            capacity.saturating_mul(size) > MAX_RETAINED_SCRATCH_CAPACITY
        };
        if over(self.runs.capacity(), size_of::<TagRun>()) {
            self.runs = Vec::new();
        }
        if over(self.pairs.capacity(), size_of::<((u32, u32), u64)>()) {
            self.pairs = FxHashMap::default();
        }
        self.key_rows.release_outliers();
        self.masks.release_outliers();
        if over(self.pending.capacity(), size_of::<Pending>()) {
            self.pending = Vec::new();
        }
    }
}

/// The runs of `rows` (sorted by shard) that share a shard, as index ranges.
fn shard_runs(rows: &[Pending]) -> impl Iterator<Item = (usize, usize)> + '_ {
    let mut from = 0;
    std::iter::from_fn(move || {
        let first = rows.get(from)?;
        let to = from + rows[from..].partition_point(|p| p.shard == first.shard);
        let run = (from, to);
        from = to;
        Some(run)
    })
}

/// Add one shard's run of pending rows to it, resolving their strings from
/// the accepted block.
fn add_rows(shard: &mut Shard, rows: &[Pending], accepted: &ValidatedBlock<'_>) -> Result<()> {
    for p in rows {
        match p.value {
            Some(value) => {
                let (k, v) = strings(accepted, p.key, value)?;
                shard.add(p.hash, k, v, p.count)?;
            }
            None => shard.add_key(p.hash, string(accepted, p.key)?, p.count)?,
        }
    }
    Ok(())
}

/// Call `f(kind, key index, value index)` for every tag the element walk
/// counts on the recorded runs (module docs).
fn walk_tags(
    runs: &[TagRun],
    accepted: &ValidatedBlock<'_>,
    mut f: impl FnMut(ElementKind, u32, u32) -> Result<()>,
) -> Result<()> {
    let bytes = accepted.bytes();
    let strings = accepted.string_count();
    let resolves = |index: u64| {
        u32::try_from(index)
            .ok()
            .filter(|&i| (i as usize) < strings)
            .ok_or_else(past_the_table)
    };
    for &run in runs {
        match run {
            TagRun::Plain { kind, keys, vals } => {
                let keys = PackedUint32Iter::new(keys.in_blob(bytes)?);
                let vals = PackedUint32Iter::new(vals.in_blob(bytes)?);
                for (k, v) in keys.zip(vals) {
                    f(kind, resolves(k.into())?, resolves(v.into())?)?;
                }
            }
            TagRun::Dense(span) => {
                let mut cursor = Cursor::new(span.in_blob(bytes)?);
                while !cursor.is_empty() {
                    let key = cursor.read_varint()?;
                    if key == 0 {
                        continue;
                    }
                    let value = cursor.read_varint()?;
                    f(ElementKind::Node, resolves(key)?, resolves(value)?)?;
                }
            }
        }
    }
    Ok(())
}

fn past_the_table() -> Error {
    Error::internal(
        "counting tags: a tag string index on an accepted block lies past its string table",
    )
}

/// The string of an index already found in the table.
fn string<'b>(accepted: &'b ValidatedBlock<'_>, index: u32) -> Result<&'b str> {
    accepted.string(index as usize).ok_or_else(past_the_table)
}

/// The key and value strings of an index pair already found in the table.
fn strings<'b>(
    accepted: &'b ValidatedBlock<'_>,
    key: u32,
    value: u32,
) -> Result<(&'b str, &'b str)> {
    Ok((string(accepted, key)?, string(accepted, value)?))
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use std::collections::BTreeMap;

    use super::super::Selection;
    use super::{BlobTally, CountTable};
    use crate::owned::TypeFilter;
    use crate::read::wire_fixtures::{
        Group, block, deltas, dense, field_bytes, field_varint, mutations, packed, plain_node,
        projection_fixtures, relation,
    };
    use crate::tag_expr::{TagExpression, parse_expressions, tag_matches};
    use crate::{Element, ElementKind};

    /// Rows by (key, value), `None` for a key row.
    type Counts = BTreeMap<(String, Option<String>), u64>;

    fn rows(rows: Vec<super::super::TagCount>) -> Counts {
        rows.into_iter()
            .map(|r| ((r.key, r.value), r.count))
            .collect()
    }

    /// The element walk's counts, by osmium's rule written out on its own:
    /// every tag `tags()` yields on an element `admits` selects counts in its
    /// key row when no expression is given or an expression without `=`
    /// matches it, and in its pair row when an expression with `=` matches
    /// it, the two judged independently.
    fn walked(
        block: &crate::PrimitiveBlock,
        admits: TypeFilter,
        expressions: Option<&[TagExpression]>,
    ) -> Counts {
        let matches = |e: &TagExpression, kind: ElementKind, k: &str, v: &str| {
            e.type_filter.admits(kind) && tag_matches(&e.matcher, k, v)
        };
        let mut counts = Counts::new();
        for element in block.elements_skip_metadata() {
            let (kind, tags): (ElementKind, Vec<(&str, &str)>) = match &element {
                Element::DenseNode(dn) => (ElementKind::Node, dn.tags().collect()),
                Element::Node(n) => (ElementKind::Node, n.tags().collect()),
                Element::Way(w) => (ElementKind::Way, w.tags().collect()),
                Element::Relation(r) => (ElementKind::Relation, r.tags().collect()),
            };
            if !admits.admits(kind) {
                continue;
            }
            for (k, v) in tags {
                let key_row = expressions.is_none_or(|es| {
                    es.iter()
                        .any(|e| e.matcher.value.is_none() && matches(e, kind, k, v))
                });
                let pair_row = expressions.is_some_and(|es| {
                    es.iter()
                        .any(|e| e.matcher.value.is_some() && matches(e, kind, k, v))
                });
                if key_row {
                    *counts.entry((k.to_owned(), None)).or_insert(0) += 1;
                }
                if pair_row {
                    *counts
                        .entry((k.to_owned(), Some(v.to_owned())))
                        .or_insert(0) += 1;
                }
            }
        }
        counts
    }

    /// Blocks that exercise the tag rules: duplicate string table entries,
    /// index 0 (holding the empty string, and holding text), dense value
    /// index 0, a final dense run without its terminator, and tags on every
    /// kind. An index past the table is a construction refusal, which the
    /// mutation sweep reaches.
    fn tag_fixtures() -> Vec<(&'static str, Vec<u8>)> {
        let mut tagged_way = Vec::new();
        field_varint(&mut tagged_way, 1, 71);
        field_bytes(&mut tagged_way, 2, &packed([1, 3, 4, 1]));
        field_bytes(&mut tagged_way, 3, &packed([2, 2, 2, 4]));
        field_bytes(&mut tagged_way, 8, &deltas(&[1, 2]));
        let mut tagged_relation = relation(80, &[(1, 5, 0)]);
        field_bytes(&mut tagged_relation, 2, &packed([4, 1]));
        field_bytes(&mut tagged_relation, 3, &packed([2, 0]));
        vec![
            (
                "duplicate strings and index 0 on every kind",
                block(
                    &["", "k", "v", "k", "e"],
                    &[
                        Group {
                            nodes: vec![
                                plain_node(
                                    1,
                                    0,
                                    0,
                                    &[(1, 2), (3, 2), (0, 4), (4, 2), (1, 2)],
                                    None,
                                ),
                                plain_node(2, 0, 0, &[(2, 4), (1, 2)], None),
                            ],
                            dense: Some(dense(
                                &[(3, 0, 0), (4, 0, 0), (5, 0, 0), (6, 0, 0)],
                                &[1, 2, 4, 2, 1, 2, 0, 3, 0, 0, 0, 1, 2, 3, 2],
                            )),
                            ..Group::default()
                        },
                        Group {
                            ways: vec![tagged_way],
                            relations: vec![tagged_relation],
                            ..Group::default()
                        },
                    ],
                ),
            ),
            (
                "index 0 holding text",
                block(
                    &["z", "k", "v"],
                    &[Group {
                        nodes: vec![plain_node(1, 0, 0, &[(0, 0), (1, 2), (0, 2)], None)],
                        dense: Some(dense(&[(2, 0, 0), (3, 0, 0)], &[1, 0, 0, 2, 2])),
                        ..Group::default()
                    }],
                ),
            ),
        ]
    }

    /// For every fixture, every truncation and every probed byte value, under
    /// type filters and expressions: the tally refuses exactly what block
    /// construction refuses, with the same message, and where it accepts, its
    /// counts are the element walk's.
    #[test]
    fn tally_refuses_as_construction_and_counts_as_the_element_walk() {
        let parse = |texts: &[&str]| {
            parse_expressions(&texts.iter().map(|&t| t.to_owned()).collect::<Vec<_>>()).unwrap()
        };
        // Key and pair expressions with type prefixes; overlapping routes
        // with a repeated key expression, a tag both routes count, and a
        // value-only pair matcher; pairs alone.
        let mixed = parse(&["n/k", "w/highway=x", "type", "k=e"]);
        let overlapping = parse(&["k", "k=*", "*=v", "k", "w/e"]);
        let pairs = parse(&["*=*"]);
        let only = |kind| {
            let mut filter = TypeFilter::none();
            match kind {
                ElementKind::Node => filter.nodes = true,
                ElementKind::Way => filter.ways = true,
                ElementKind::Relation => filter.relations = true,
            }
            filter
        };
        let selections: [(TypeFilter, Option<&[TagExpression]>); 8] = [
            (TypeFilter::all(), None),
            (only(ElementKind::Node), None),
            (only(ElementKind::Way), None),
            (only(ElementKind::Relation), Some(&mixed)),
            (TypeFilter::all(), Some(&mixed)),
            (TypeFilter::all(), Some(&overlapping)),
            (only(ElementKind::Way), Some(&overlapping)),
            (TypeFilter::all(), Some(&pairs)),
        ];
        let host_owner = crate::host::Host::for_tests();
        let host = host_owner.entered();
        let mut fixtures = projection_fixtures();
        fixtures.extend(tag_fixtures());
        for (what, bytes) in fixtures {
            assert!(
                crate::PrimitiveBlock::from_vec(bytes.clone()).is_ok(),
                "{what}: fixture must be valid"
            );
            // One worker's scratch across every case, as a worker reuses it.
            let mut tally = BlobTally::new(3);
            let (mut st, mut gr) = (Vec::new(), Vec::new());
            let cases =
                std::iter::once(("as built".to_owned(), bytes.clone())).chain(mutations(&bytes));
            for (how, input) in cases {
                let oracle = crate::PrimitiveBlock::from_vec(input.clone());
                for (n, &(admits, exprs)) in selections.iter().enumerate() {
                    let table = CountTable::new();
                    let buffer = crate::read::block::BlockBuffer::new(
                        input.clone(),
                        None,
                        &mut st,
                        &mut gr,
                        None,
                    );
                    let selection = Selection::new(exprs);
                    let counted = tally
                        .add_blob(buffer, admits, &selection, &table, &host.invocation)
                        .and_then(|()| table.into_counts(|_| true, &host.invocation));
                    match (&oracle, counted) {
                        (Err(a), Err(b)) => {
                            assert_eq!(a.to_string(), b.to_string(), "{what}, {how}, {n}");
                        }
                        (Ok(block), Ok(got)) => {
                            assert_eq!(
                                rows(got.rows),
                                walked(block, admits, exprs),
                                "{what}, {how}, {n}"
                            );
                        }
                        (oracle, counted) => panic!(
                            "{what}, {how}, {n}: construction accepted {}, the tally {}",
                            oracle.is_ok(),
                            counted.is_ok()
                        ),
                    }
                }
            }
        }
    }

    /// The rules the sweep covers, pinned on one block with the counts
    /// written out, so a walk and a tally that drift together still fail.
    #[test]
    fn tag_rules_on_a_known_block() {
        let host_owner = crate::host::Host::for_tests();
        let host = host_owner.entered();
        let (_, bytes) = tag_fixtures().swap_remove(0);
        let count = |texts: &[&str]| {
            let parsed =
                parse_expressions(&texts.iter().map(|&t| t.to_owned()).collect::<Vec<_>>())
                    .unwrap();
            let table = CountTable::new();
            let (mut st, mut gr) = (Vec::new(), Vec::new());
            let buffer =
                crate::read::block::BlockBuffer::new(bytes.clone(), None, &mut st, &mut gr, None);
            BlobTally::new(0)
                .add_blob(
                    buffer,
                    TypeFilter::all(),
                    &Selection::new((!parsed.is_empty()).then_some(parsed.as_slice())),
                    &table,
                    &host.invocation,
                )
                .unwrap();
            rows(table.into_counts(|_| true, &host.invocation).unwrap().rows)
        };
        let key = |k: &str| (k.to_owned(), None);
        let pair = |k: &str, v: &str| (k.to_owned(), Some(v.to_owned()));
        // Plain node 1: k=v twice (indices 1 and 3), ""=e, e=v, k=v. Plain
        // node 2: v=e, k=v. Dense: node 3 k=v, e=v, k=v; node 4 k="" (value
        // index 0); node 5 none; node 6 (unterminated) k=v twice. Way: k=v
        // twice, e=v, k=e. Relation: e=v and k="".
        let pairs: Counts = [
            (pair("k", "v"), 3 + 1 + 4 + 2),
            (pair("", "e"), 1),
            (pair("k", ""), 1 + 1),
            (pair("e", "v"), 1 + 1 + 1 + 1),
            (pair("v", "e"), 1),
            (pair("k", "e"), 1),
        ]
        .into_iter()
        .collect();
        assert_eq!(count(&["*=*"]), pairs);
        let keys: Counts = [(key("k"), 13), (key(""), 1), (key("e"), 4), (key("v"), 1)]
            .into_iter()
            .collect();
        // No expression and a bare `*` both count every key.
        assert_eq!(count(&[]), keys);
        assert_eq!(count(&["*"]), keys);
        // A tag both routes select counts in both rows; the repeated key
        // expression counts once.
        let both: Counts = [(key("k"), 13), (pair("k", "v"), 10)].into_iter().collect();
        assert_eq!(count(&["k", "k=v", "k"]), both);
    }

    #[test]
    fn only_accepted_pairs_reach_the_histogram_and_key_pages_reset() {
        let host_owner = crate::host::Host::for_tests();
        let host = host_owner.entered();
        let mut strings = vec!["", "k", "v", "j", "x"];
        let high_sid = 4 * super::TAGS_COUNT_KEY_PAGE_SIDS;
        strings.resize(high_sid, "unused");
        strings.push("k");
        let high_sid = high_sid as u64;
        let parse = |query: &str| crate::tag_expr::parse_expression(query).unwrap();
        let expressions = [
            parse("n/k"),
            parse("n/k!=x"),
            parse("w/j=x"),
            parse("w/k=x"),
        ];
        let selection = Selection::new(Some(&expressions));
        let mut tally = BlobTally::new(0);
        let (mut st, mut groups) = (Vec::new(), Vec::new());

        for key_sid in [high_sid, 1, high_sid] {
            let bytes = block(
                &strings,
                &[Group {
                    nodes: vec![plain_node(1, 0, 0, &[(key_sid, 2), (1, 4), (3, 4)], None)],
                    ways: vec![crate::read::wire_fixtures::way(2, &[1], (3, 4))],
                    ..Group::default()
                }],
            );
            let oracle = crate::PrimitiveBlock::from_vec(bytes.clone()).unwrap();
            let buffer =
                crate::read::block::BlockBuffer::new(bytes, None, &mut st, &mut groups, None);
            let table = CountTable::new();
            tally
                .add_blob(
                    buffer,
                    TypeFilter::all(),
                    &selection,
                    &table,
                    &host.invocation,
                )
                .unwrap();
            assert_eq!(tally.pairs.len(), 2);
            let key_sid = u32::try_from(key_sid).unwrap();
            assert_eq!(tally.pairs.get(&(key_sid, 2)), Some(&1));
            assert_eq!(tally.pairs.get(&(3, 4)), Some(&1));
            assert_eq!(
                rows(table.into_counts(|_| true, &host.invocation).unwrap().rows),
                walked(&oracle, TypeFilter::all(), Some(&expressions)),
            );
        }
    }

    /// Rows spread over many shards merge to the same totals from any
    /// rotation, and a row seen in two blobs adds up: 600 pairs of one key,
    /// and 600 keys.
    #[test]
    fn counts_add_across_blobs_and_shards() {
        let host_owner = crate::host::Host::for_tests();
        let host = host_owner.entered();
        let words: Vec<String> = (0..600).map(|i| format!("w{i}")).collect();
        let mut strings: Vec<&str> = vec![""];
        strings.extend(words.iter().map(String::as_str));
        let run = |tags: &[(u64, u64)], selection: &Selection| {
            let bytes = block(
                &strings,
                &[Group {
                    nodes: vec![plain_node(1, 0, 0, tags, None)],
                    ..Group::default()
                }],
            );
            let table = CountTable::new();
            for seed in [0, 5] {
                let (mut st, mut gr) = (Vec::new(), Vec::new());
                let buffer = crate::read::block::BlockBuffer::new(
                    bytes.clone(),
                    None,
                    &mut st,
                    &mut gr,
                    None,
                );
                BlobTally::new(seed)
                    .add_blob(
                        buffer,
                        TypeFilter::all(),
                        selection,
                        &table,
                        &host.invocation,
                    )
                    .unwrap();
            }
            table.into_counts(|_| true, &host.invocation).unwrap()
        };

        let star = parse_expressions(&["*=*".to_owned()]).unwrap();
        let one_key: Vec<(u64, u64)> = (1..=600).map(|i| (1, i)).collect();
        let counts = run(&one_key, &Selection::new(Some(&star)));
        assert_eq!((counts.key_rows, counts.pair_rows), (0, 600));
        let got = counts.rows;
        assert_eq!(got.len(), 600);
        assert!(got.iter().all(|r| r.key == "w0" && r.count == 2));
        let values: std::collections::BTreeSet<Option<&str>> =
            got.iter().map(|r| r.value.as_deref()).collect();
        assert_eq!(values.len(), 600);
        assert!(!values.contains(&None));

        let many_keys: Vec<(u64, u64)> = (1..=600).map(|i| (i, 0)).collect();
        let counts = run(&many_keys, &Selection::new(None));
        assert_eq!((counts.key_rows, counts.pair_rows), (600, 0));
        let got = counts.rows;
        assert_eq!(got.len(), 600);
        assert!(got.iter().all(|r| r.value.is_none() && r.count == 2));
        let keys: std::collections::BTreeSet<&str> = got.iter().map(|r| r.key.as_str()).collect();
        assert_eq!(keys.len(), 600);
    }

    /// A shard a peer holds is passed over and merged once it is free: with
    /// one pair's shard held, the worker passes it over, merges every other
    /// shard's rows before it waits, and lands the held shard's rows after
    /// the release, each row exactly once.
    #[test]
    fn a_held_shard_is_passed_over_and_merged_after_release() {
        use std::sync::atomic::Ordering::Relaxed;

        let host_owner = crate::host::Host::for_tests();
        let host = host_owner.entered();
        let words: Vec<String> = (0..64).map(|i| format!("w{i}")).collect();
        let mut strings: Vec<&str> = vec![""];
        strings.extend(words.iter().map(String::as_str));
        let tags: Vec<(u64, u64)> = (1..=64).map(|i| (1, i)).collect();
        let bytes = block(
            &strings,
            &[Group {
                nodes: vec![plain_node(1, 0, 0, &tags, None)],
                ..Group::default()
            }],
        );
        let star = parse_expressions(&["*=*".to_owned()]).unwrap();
        let selection = Selection::new(Some(&star));
        let table = CountTable::new();
        let held = CountTable::shard_of(super::pair_hash(b"w0", b"w7"));
        let held_pairs = words
            .iter()
            .filter(|v| CountTable::shard_of(super::pair_hash(b"w0", v.as_bytes())) == held)
            .count();
        let guard = table.lock(held, &mut 0).unwrap();

        crate::threads::scope(&host.invocation, |scope| {
            let worker = scope
                .spawn(|| {
                    let (mut st, mut gr) = (Vec::new(), Vec::new());
                    let buffer = crate::read::block::BlockBuffer::new(
                        bytes.clone(),
                        None,
                        &mut st,
                        &mut gr,
                        None,
                    );
                    BlobTally::new(0).add_blob(
                        buffer,
                        TypeFilter::all(),
                        &selection,
                        &table,
                        &host.invocation,
                    )
                })
                .unwrap();
            let deadline = std::time::Instant::now() + crate::test_support::OBSERVE_BOUND;
            assert!(
                table
                    .merge_bell
                    .wait(deadline, || table.blocking_passes.load(Relaxed) > 0),
                "the worker never reached its blocking pass"
            );
            assert_eq!(table.passed_over.load(Relaxed), 1);
            // The worker holds no shard now and waits only on the held one:
            // every other shard already has its rows.
            let elsewhere: usize = (0..table.shard_count())
                .filter(|&s| s != held)
                .map(|s| table.lock(s, &mut 0).unwrap().pair_count())
                .sum();
            assert_eq!(elsewhere + held_pairs, 64);
            drop(guard);
            worker.join().unwrap().unwrap();
        });

        let counts = table.into_counts(|_| true, &host.invocation).unwrap();
        assert_eq!(counts.pair_rows, 64);
        let got = counts.rows;
        assert!(got.iter().all(|r| r.key == "w0" && r.count == 1));
        assert!(got.iter().any(|r| r.value.as_deref() == Some("w7")));
    }
}
