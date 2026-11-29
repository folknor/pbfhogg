//! Unindexed node comparison over validated, observed key ranges.
//!
//! An exclusive cut is at or before the last observed key of each open
//! input. Every key below it has all its occurrences in the unit, including
//! when duplicates cross blob boundaries. The cut itself stays in lookahead,
//! so the serial merge would never need an unobserved head to emit this
//! prefix. An input fault, warning or range too large to cut stops planning.
//! The serial merge resumes after the ordered units, with the retained
//! blocks, the deferred reader event and the same open readers.

use std::collections::VecDeque;
use std::num::NonZeroUsize;
use std::sync::Arc;

use crate::Element;
use crate::content::Equality;
use crate::error::Result;
use crate::ordered_pool::{Emitter, StreamConfig, StreamConsumer, run_ordered_streams_from};
use crate::osc::merge_join::{
    BlockMergeAction, ChangeElement, NodeRead, StreamingBlocks, compare_elements, element_id,
};
use crate::osm_id::osm_id_ordinal;
use crate::read::pipeline::pair::LocatedBlock;
use crate::tunables::{
    DIFF_NODE_RANGE_CAP_BYTES, DIFF_NODE_RANGE_TARGET_BYTES, DIFF_NODE_RANGE_WINDOW_BYTES,
    DIFF_OUTPUT_CHUNK_DEPTH, DIFF_STREAM_DECODE_WORKERS, DIFF_UNIT_WINDOW_SLACK,
};

/// The node workers share the command's jobs budget with the paired decoders.
pub(super) fn worker_split(jobs: usize) -> (usize, usize) {
    let decode = (jobs / 2).clamp(1, DIFF_STREAM_DECODE_WORKERS);
    (decode, jobs - decode)
}

pub(super) struct NodeRange {
    blocks: [Vec<Arc<LocatedBlock>>; 2],
    start: Option<u64>,
    end: Option<u64>,
}

impl NodeRange {
    pub(super) fn elements(&self, side: usize) -> impl Iterator<Item = Element<'_>> + '_ {
        self.blocks[side].iter().flat_map(move |b| {
            let (first, last) = bounds(b);
            let start = self.start.filter(|&start| first < start);
            let end = self.end.filter(|&end| last >= end);
            b.block
                .elements()
                .skip_while(move |el| start.is_some_and(|start| key(el) < start))
                .take_while(move |el| end.is_none_or(|end| key(el) < end))
        })
    }

    pub(super) fn compare(
        &self,
        equality: Equality,
        common_version: bool,
        mut record: impl FnMut(BlockMergeAction<'_>) -> Result<()>,
    ) -> Result<()> {
        let mut old = self.elements(0);
        let mut new = self.elements(1);
        let mut old_head = old.next();
        let mut new_head = new.next();
        loop {
            let action = match (old_head.take(), new_head.take()) {
                (None, None) => return Ok(()),
                (Some(o), n) if n.as_ref().is_none_or(|n| key(&o) < key(n)) => {
                    old_head = old.next();
                    new_head = n;
                    BlockMergeAction::ElementOldOnly(ChangeElement::Full(o))
                }
                (o, Some(n)) if o.as_ref().is_none_or(|o| key(o) > key(&n)) => {
                    old_head = o;
                    new_head = new.next();
                    BlockMergeAction::ElementNewOnly(ChangeElement::Full(n))
                }
                (Some(o), Some(n)) => {
                    let action = compare_elements(o, n, equality, common_version)?;
                    old_head = old.next();
                    new_head = new.next();
                    action
                }
                _ => return Err(crate::Error::internal("node range lost its merge head")),
            };
            record(action)?;
        }
    }
}

fn key(element: &Element<'_>) -> u64 {
    osm_id_ordinal(element_id(element))
}

/// Only blocks with ordered, observed bounds enter a range.
#[expect(
    clippy::expect_used,
    reason = "the planner only admits blocks with bounds"
)]
fn bounds(block: &LocatedBlock) -> (u64, u64) {
    block.node_bounds.expect("validated node range")
}

#[derive(Default)]
struct Side {
    blocks: VecDeque<Arc<LocatedBlock>>,
    ended: bool,
}

impl Side {
    fn first(&self) -> Option<u64> {
        self.blocks.front().map(|b| bounds(b).0)
    }

    fn last(&self) -> Option<u64> {
        self.blocks.back().map(|b| bounds(b).1)
    }
}

struct Planner {
    sides: [Side; 2],
    start: Option<u64>,
    bytes: usize,
    per_element_bytes: usize,
    serial: bool,
    units: usize,
}

impl Planner {
    fn next(&mut self, cursors: &mut [&mut StreamingBlocks<'_>; 2]) -> Option<NodeRange> {
        loop {
            let Some(side) = (0..2)
                .filter(|&side| !self.sides[side].ended)
                .min_by_key(|&side| self.sides[side].last())
            else {
                return (self.bytes > 0).then(|| self.cut(None));
            };
            let frontier = self.sides[side].last();
            if self.bytes >= DIFF_NODE_RANGE_TARGET_BYTES
                && let Some(end) = frontier
                && self.start.is_none_or(|start| start < end)
                && self
                    .sides
                    .iter()
                    .filter_map(Side::first)
                    .any(|first| first < end)
            {
                return Some(self.cut(Some(end)));
            }
            match cursors[side].plan_node_block() {
                NodeRead::End => self.sides[side].ended = true,
                NodeRead::Serial => {
                    self.serial = true;
                    return None;
                }
                NodeRead::Block(block) => {
                    self.bytes = self
                        .bytes
                        .saturating_add(charge(&block, self.per_element_bytes));
                    let ordered = block
                        .node_bounds
                        .is_some_and(|(first, _)| frontier.is_none_or(|last| last <= first));
                    self.sides[side].blocks.push_back(block);
                    if !ordered || self.bytes > DIFF_NODE_RANGE_CAP_BYTES {
                        self.serial = true;
                        return None;
                    }
                }
            }
        }
    }

    fn cut(&mut self, end: Option<u64>) -> NodeRange {
        let blocks = self.sides.each_mut().map(|side| {
            let inside = |b: &&Arc<LocatedBlock>| end.is_none_or(|end| bounds(b).0 < end);
            let blocks = side.blocks.iter().take_while(inside).cloned().collect();
            while side
                .blocks
                .front()
                .is_some_and(|b| end.is_none_or(|end| bounds(b).1 < end))
            {
                if let Some(block) = side.blocks.pop_front() {
                    self.bytes -= charge(&block, self.per_element_bytes);
                }
            }
            blocks
        });
        self.units += 1;
        NodeRange {
            blocks,
            start: std::mem::replace(&mut self.start, end),
            end,
        }
    }
}

fn charge(block: &LocatedBlock, per_element_bytes: usize) -> usize {
    let elements = usize::try_from(block.block.element_count()).unwrap_or(usize::MAX);
    block
        .capacity
        .saturating_add(size_of::<LocatedBlock>() + 4 * size_of::<usize>())
        .saturating_add(elements.saturating_mul(per_element_bytes))
}

/// Returns whether a serial suffix remains. The range consumers can keep
/// state across the handoff, including the derive repeat guard.
pub(super) fn run<T: Send, E: Send>(
    mut cursors: [&mut StreamingBlocks<'_>; 2],
    workers: usize,
    per_element_bytes: usize,
    invocation: &crate::host::Recorder,
    work: impl Fn(NodeRange, &Emitter<'_, T, E>) -> Result<E> + Sync,
    consumer: &mut impl StreamConsumer<T, E>,
) -> Result<bool> {
    let mut planner = Planner {
        sides: [Side::default(), Side::default()],
        start: None,
        bytes: 0,
        per_element_bytes,
        serial: false,
        units: 0,
    };
    let mut source = || Ok(planner.next(&mut cursors));
    let max_in_flight = DIFF_NODE_RANGE_WINDOW_BYTES / DIFF_NODE_RANGE_CAP_BYTES;
    let window = workers
        .saturating_add(DIFF_UNIT_WINDOW_SLACK)
        .min(max_in_flight);
    let config = StreamConfig {
        window: NonZeroUsize::new(window).unwrap_or(NonZeroUsize::MIN),
        depth: DIFF_OUTPUT_CHUNK_DEPTH,
        start_workers_after_first: true,
        cancel: invocation,
    };
    let result = run_ordered_streams_from(
        &mut source,
        workers.min(window),
        config,
        |_| (),
        |(), _, range, out| work(range, out),
        consumer,
    );
    invocation.counter("diff_unindexed_node_units", planner.units);
    result?;
    if planner.serial {
        for (cursor, side) in cursors.into_iter().zip(planner.sides) {
            cursor.replay_nodes(side.blocks, planner.start);
        }
    }
    Ok(planner.serial)
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use std::path::Path;
    use std::sync::atomic::{AtomicI64, Ordering};

    use crate::block_builder::{BlockBuilder, HeaderBuilder};
    use crate::host::{Host, Invocation, Parallelism};
    use crate::output::{Output, Overwrite};
    use crate::scratch::RunScratch;
    use crate::writer::{Compression, PbfWriter};

    use super::super::{DiffOptions, derive::derive_changes, diff};
    use super::*;

    #[derive(Default)]
    struct UnitCount(AtomicI64);

    impl crate::debug::InstrumentSink for UnitCount {
        fn marker(&self, _: &str) {}

        fn counter(&self, name: &str, value: i64) {
            if name == "diff_unindexed_node_units" {
                self.0.store(value, Ordering::Relaxed);
            }
        }
    }

    fn fixture_host() -> (Host, Arc<UnitCount>) {
        let units = Arc::new(UnitCount::default());
        let mut host = Host::for_tests();
        host.invocation = Invocation::with_sink(Arc::clone(&units) as Arc<_>);
        (host, units)
    }

    struct FixtureBlock<'a> {
        rows: &'a [(i64, i32)],
        padding: usize,
        lat_offset: u64,
    }

    fn padded(rows: &[(i64, i32)]) -> FixtureBlock<'_> {
        FixtureBlock {
            rows,
            padding: DIFF_NODE_RANGE_TARGET_BYTES / 2,
            lat_offset: 0,
        }
    }

    fn write_fixture(path: &Path, blocks: &[FixtureBlock<'_>]) {
        let file = std::fs::File::create(path).unwrap();
        let mut writer = PbfWriter::new(file, Compression::None);
        writer
            .write_header(&HeaderBuilder::new().sorted().build().unwrap())
            .unwrap();
        let mut builder = BlockBuilder::new();
        for block in blocks {
            for &(id, lat) in block.rows {
                builder.add_node(id, lat, 0, [("source", "range & units")], None);
            }
            let mut bytes = builder.take_owned().unwrap().unwrap().bytes;
            if block.padding != 0 {
                protohoggr::encode_bytes_field(&mut bytes, 100, &vec![0; block.padding]);
            }
            if block.lat_offset != 0 {
                protohoggr::encode_varint_field(&mut bytes, 19, block.lat_offset);
            }
            writer.write_primitive_block_no_indexdata(&bytes).unwrap();
        }
        writer.flush().unwrap();
    }

    fn test_diff(
        old: &Path,
        new: &Path,
        host: &Host,
        jobs: NonZeroUsize,
    ) -> (Vec<u8>, Result<super::super::DiffStats>) {
        let mut text = Vec::new();
        let options = DiffOptions {
            suppress_common: false,
            verbose: true,
            type_filter: None,
            parallelism: Parallelism::Fixed(jobs),
            locations: false,
        };
        let result = diff(old, new, &mut text, &options, false, host);
        (text, result)
    }

    fn test_derive(
        old: &Path,
        new: &Path,
        output: &Path,
        host: &Host,
        jobs: NonZeroUsize,
    ) -> Result<Vec<u8>> {
        let directory = output
            .parent()
            .ok_or_else(|| crate::Error::internal("fixture output has no parent"))?;
        let dest = Output::new(output, Overwrite::Refuse, &host.diagnostics)?;
        let scratch = RunScratch::create(directory, &host.entered())?;
        derive_changes(
            old,
            new,
            dest,
            false,
            false,
            Some(0),
            Parallelism::Fixed(jobs),
            host,
            scratch,
        )?;
        std::fs::read(output).map_err(crate::Error::from)
    }

    #[test]
    fn unindexed_ranges_keep_duplicate_clusters_and_output_bytes() {
        let dir = pbfhogg_test_scratch::scratch();
        let old = dir.path().join("old.pbf");
        let new = dir.path().join("new.pbf");
        write_fixture(
            &old,
            &[
                padded(&[(-1, 0), (-3, 0), (1, 0), (4, 40), (4, 41), (5, 50)]),
                padded(&[(5, 51), (6, 0), (10, 0)]),
                padded(&[(12, 0), (14, 0)]),
            ],
        );
        write_fixture(
            &new,
            &[
                padded(&[(-1, 0), (-2, 0), (-3, 0), (1, 10), (3, 0), (4, 40)]),
                padded(&[(4, 41), (5, 50), (5, 51), (7, 0), (8, 0)]),
                padded(&[(10, 10), (12, 0), (15, 0)]),
            ],
        );
        let (host, units) = fixture_host();
        let many = NonZeroUsize::new(4).unwrap();
        let (serial, stats) = test_diff(&old, &new, &host, NonZeroUsize::MIN);
        let (parallel, parallel_stats) = test_diff(&old, &new, &host, many);
        assert_eq!(parallel, serial);
        let (mut left, mut right) = (Vec::new(), Vec::new());
        stats.unwrap().write_summary(&mut left).unwrap();
        parallel_stats.unwrap().write_summary(&mut right).unwrap();
        assert_eq!(left, right);
        assert!(units.0.swap(0, Ordering::Relaxed) > 1);
        for suffix in ["osc", "osc.gz"] {
            let serial = dir.path().join(format!("serial.{suffix}"));
            let parallel = dir.path().join(format!("parallel.{suffix}"));
            assert_eq!(
                test_derive(&old, &new, &serial, &host, NonZeroUsize::MIN).unwrap(),
                test_derive(&old, &new, &parallel, &host, many).unwrap(),
            );
            assert!(units.0.swap(0, Ordering::Relaxed) > 1);
        }
    }

    #[test]
    fn unindexed_ranges_keep_refusals_in_serial_order() {
        let dir = pbfhogg_test_scratch::scratch();
        let old = dir.path().join("old.pbf");
        let new = dir.path().join("new.pbf");
        let (host, units) = fixture_host();
        let many = NonZeroUsize::new(4).unwrap();
        for (bad_offset, backwards, expected) in [
            (
                220_000_000_000,
                false,
                "does not fit in an i32 decimicrodegree",
            ),
            (0, false, "derive: node 2 occurs at least"),
            (0, true, "streaming merge-join: node 1 follows node 2"),
        ] {
            let (next_id, old_end) = if backwards { (1, 2) } else { (3, 3) };
            write_fixture(
                &old,
                &[
                    padded(&[(-1, 0), (2, 0), (2, 0)]),
                    FixtureBlock {
                        rows: &[(next_id, 0)],
                        padding: 0,
                        lat_offset: bad_offset,
                    },
                ],
            );
            write_fixture(&new, &[padded(&[(-1, 0), (2, 0), (2, 10), (old_end, 0)])]);
            let out = dir.path().join("refused.osc");
            let serial = test_derive(&old, &new, &out, &host, NonZeroUsize::MIN)
                .unwrap_err()
                .to_string();
            let parallel = test_derive(&old, &new, &out, &host, many)
                .unwrap_err()
                .to_string();
            assert_eq!(serial, parallel);
            assert!(parallel.contains(expected), "{parallel}");
            assert!(!out.exists());

            let (serial, left) = test_diff(&old, &new, &host, NonZeroUsize::MIN);
            let (parallel, right) = test_diff(&old, &new, &host, many);
            assert_eq!(serial, parallel, "text prefix");
            match (left, right) {
                (Ok(_), Ok(_)) => assert_eq!((bad_offset, backwards), (0, false)),
                (Err(left), Err(right)) => assert_eq!(left.to_string(), right.to_string()),
                (left, right) => panic!("different text verdicts: {left:?}, {right:?}"),
            }
            assert!(units.0.swap(0, Ordering::Relaxed) >= 1);
        }
    }

    #[test]
    fn an_uncuttable_unindexed_range_rejoins_the_same_readers() {
        let dir = pbfhogg_test_scratch::scratch();
        let old = dir.path().join("old.pbf");
        let new = dir.path().join("new.pbf");
        let mut blocks = vec![padded(&[(1, 0), (2, 0)])];
        blocks.extend(
            (0..DIFF_NODE_RANGE_CAP_BYTES / (DIFF_NODE_RANGE_TARGET_BYTES / 2))
                .map(|_| padded(&[(2, 0)])),
        );
        blocks.push(padded(&[(4, 0)]));
        write_fixture(&old, &blocks);
        write_fixture(&new, &[padded(&[(1, 0), (2, 0), (3, 0), (4, 0)])]);
        let (host, units) = fixture_host();
        let (serial, left) = test_diff(&old, &new, &host, NonZeroUsize::MIN);
        let (parallel, right) = test_diff(&old, &new, &host, NonZeroUsize::new(4).unwrap());
        assert_eq!(left.unwrap().deleted, right.unwrap().deleted);
        assert_eq!(serial, parallel);
        assert_eq!(units.0.load(Ordering::Relaxed), 1);
    }
}
