//! Ordered block read-ahead for a merge that pulls from either input.
//!
//! Each reader admits work against its own byte budget, before submitting it
//! to the shared FIFO decode pool. Workers never wait for a cursor or for
//! credits. Even a full queue on an idle side cannot prevent the other side
//! from submitting and receiving its head, including with one worker.

use super::{BlobReader, BlobType, Decoder, EmitOnDrop, PipelineMetrics, PrimitiveBlock};
use crate::blob::{Blob, BlobSite, ByteOffset, Step, warn_unrecognised_indexdata};
use crate::error::{Error, Result};
use crate::host::{Diagnostics, Entered, Recorder};
use crate::owned::TypeFilter;
use crate::read::frame::IndexWarning;
use crate::read::reader::{ByteBudget, Charge};
use crate::reorder_buffer::ReorderBuffer;
use crate::tunables::{DEFAULT_DECODE_AHEAD, DIFF_STREAM_DECODE_BYTES, DIFF_STREAM_DECODE_WORKERS};
use std::io::Read;
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
use std::sync::mpsc::{Receiver, Sender, channel};

pub(crate) struct LocatedBlock {
    pub(crate) block: PrimitiveBlock,
    pub(crate) index: Option<u64>,
    pub(crate) offset: Option<ByteOffset>,
    pub(crate) bounds: Option<(u64, u64)>,
    pub(crate) capacity: usize,
}

// Drop the result before its charge on abandoned work. The cursor releases
// the charge at handoff and then owns at most one block outside the queue.
struct Item<'a> {
    result: Result<Option<LocatedBlock>>,
    warning: Option<IndexWarning>,
    _charge: Option<Charge<'a>>,
}
type Sequenced<'a> = (usize, Item<'a>);

pub(crate) struct OrderedBlocks<'a> {
    rx: Receiver<Sequenced<'a>>,
    pending: ReorderBuffer<Item<'a>>,
    warned_item: Option<Item<'a>>,
    budget: &'a ByteBudget,
    invocation: &'a Recorder,
    diagnostics: &'a Diagnostics,
    source: Option<&'a Arc<Path>>,
}

impl<'a> OrderedBlocks<'a> {
    pub(crate) fn next_block(&mut self) -> Result<Option<LocatedBlock>> {
        loop {
            // Speculative reads can already be queued when cancellation is
            // observed. Check at the same boundary as a cursor starting a read.
            self.invocation.check()?;
            let Some(item) = self.next_item()? else {
                return Ok(None);
            };
            if let Some(warning) = item.warning {
                warn_unrecognised_indexdata(
                    self.diagnostics,
                    self.invocation,
                    warning.len,
                    BlobSite {
                        source: self.source.map(Arc::as_ref),
                        offset: warning.offset,
                    },
                );
            }
            if let Some(block) = item.result? {
                return Ok(Some(block));
            }
            // The warning came from a skipped blob. Check cancellation
            // again before starting what would have been the next read.
        }
    }

    /// Read ahead for key ranges, leaving a warning at the cursor frontier
    /// for the serial merge to deliver when it actually needs this side.
    pub(crate) fn next_for_range(&mut self) -> Result<RangeRead> {
        self.invocation.check()?;
        let Some(item) = self.next_item()? else {
            return Ok(RangeRead::End);
        };
        if item.warning.is_some() {
            self.warned_item = Some(item);
            return Ok(RangeRead::Warning);
        }
        Ok(item
            .result?
            .map_or(RangeRead::End, |block| RangeRead::Block(Arc::new(block))))
    }

    fn next_item(&mut self) -> Result<Option<Item<'a>>> {
        if let Some(item) = self.warned_item.take() {
            return Ok(Some(item));
        }
        self.recv_ordered()
    }

    fn recv_ordered(&mut self) -> Result<Option<Item<'a>>> {
        loop {
            if let Some(item) = self.pending.pop_ready() {
                return Ok(Some(item));
            }
            match self.rx.recv() {
                Ok((seq, item)) => self.pending.push(seq, item),
                Err(_) if self.pending.filled_len() == 0 => return Ok(None),
                Err(_) => return Err(Error::internal("paired decode ended with a gap")),
            }
        }
    }
}

pub(crate) enum RangeRead {
    Block(Arc<LocatedBlock>),
    End,
    Warning,
}

impl Drop for OrderedBlocks<'_> {
    fn drop(&mut self) {
        // Wake its reader even if all credits are in the channel or in the
        // reorder buffer. Dropping the receiver also discards queued results.
        self.budget.shutdown();
    }
}

/// Run two already opened readers. The caller owns their framing policy and
/// gets the same BlobReader envelope errors as it would in a sequential walk.
pub(crate) fn run<R: Read + Send, T>(
    readers: [BlobReader<R>; 2],
    jobs: usize,
    range_kinds: TypeFilter,
    host: &Entered<'_>,
    consume: impl FnOnce([OrderedBlocks<'_>; 2]) -> Result<T>,
) -> Result<T> {
    let budgets = [(); 2].map(|()| ByteBudget::new(DIFF_STREAM_DECODE_BYTES));
    run_with_budgets(readers, &budgets, jobs, range_kinds, host, consume)
}

fn run_with_budgets<R: Read + Send, T>(
    readers: [BlobReader<R>; 2],
    budgets: &[ByteBudget; 2],
    jobs: usize,
    range_kinds: TypeFilter,
    host: &Entered<'_>,
    consume: impl FnOnce([OrderedBlocks<'_>; 2]) -> Result<T>,
) -> Result<T> {
    let sources = readers.each_ref().map(|reader| reader.source().cloned());
    let invocation = &host.invocation;
    let metrics = &invocation.metrics().pipeline;
    let _emit = EmitOnDrop(metrics, invocation);
    let decode = DecodeState {
        metrics,
        scratch_pool: &AtomicU64::new(0),
        range_kinds,
    };
    let pool = crate::joined_pool::JoinedPool::build(
        "paired decode pool",
        jobs.clamp(1, DIFF_STREAM_DECODE_WORKERS),
        invocation,
    )?;
    // Keep the merge on its own thread (its output need not be Send).
    // The reader threads finish submitting before the FIFO scope joins its
    // tasks, and the pool then joins the workers and their scratch teardown.
    #[allow(
        clippy::disallowed_methods,
        reason = "the pair's dedicated joined decode pool"
    )]
    pool.pool().in_place_scope_fifo(|workers| {
        crate::threads::scope(invocation, |threads| {
            let [(old, old_feed), (new, new_feed)] =
                [0, 1].map(|side| lane(&budgets[side], sources[side].as_ref(), host));
            let [old_reader, new_reader] = readers;
            threads.spawn(move || old_feed.read(old_reader, workers, decode))?;
            threads.spawn(move || new_feed.read(new_reader, workers, decode))?;
            consume([old, new])
        })
    })
}

fn lane<'a>(
    budget: &'a ByteBudget,
    source: Option<&'a Arc<Path>>,
    host: &'a Entered<'_>,
) -> (OrderedBlocks<'a>, Feeder<'a>) {
    let (tx, rx) = channel();
    // Two extra positions for a skipped-frame warning and a terminal
    // framing error, which have no charge.
    let window = DEFAULT_DECODE_AHEAD + 2;
    let cursor = OrderedBlocks {
        rx,
        pending: ReorderBuffer::with_max_window(window, window),
        warned_item: None,
        budget,
        invocation: &host.invocation,
        diagnostics: &host.diagnostics,
        source,
    };
    (cursor, Feeder { tx, budget, source })
}

struct Feeder<'a> {
    tx: Sender<Sequenced<'a>>,
    budget: &'a ByteBudget,
    source: Option<&'a Arc<Path>>,
}

impl<'a> Feeder<'a> {
    fn read<R: Read + Send>(
        self,
        mut reader: BlobReader<R>,
        workers: &rayon::ScopeFifo<'a>,
        decode: DecodeState<'a>,
    ) {
        let mut seq = 0;
        let mut warned = false;
        while !self.budget.is_shutdown() {
            // One frame per turn, so a skipped frame's warning stays at that
            // frame and the shutdown check runs between skipped frames.
            let (step, frame_warning) = reader.step_deferred_warning();
            // The invocation only reports the first warning, so a stream
            // of unknown frames can contribute at most one uncharged item.
            let warning = if warned { None } else { frame_warning };
            warned |= warning.is_some();
            let blob = match step {
                Some(Ok(Step::Blob(blob))) if blob.get_type() == BlobType::OsmData => blob,
                skipped_or_terminal => {
                    let terminal = !matches!(skipped_or_terminal, Some(Ok(_)));
                    let result = skipped_or_terminal.transpose().map(|_| None);
                    if warning.is_some() || result.is_err() {
                        drop(self.tx.send((
                            seq,
                            Item {
                                result,
                                warning,
                                _charge: None,
                            },
                        )));
                        seq += 1;
                    }
                    if terminal {
                        return;
                    }
                    continue;
                }
            };
            // At most this one parsed frame per reader waits outside the
            // budget. No worker takes a job until its credit is secured.
            let Some(charge) = self.budget.acquire(reservation(&blob)) else {
                return;
            };
            let (tx, source, budget) = (self.tx.clone(), self.source, self.budget);
            decode.metrics.decode_tasks.fetch_add(1, Relaxed);
            workers.spawn_fifo(move |_| {
                if !budget.is_shutdown() {
                    let result = decode.block(&blob, source).map(Some);
                    drop(blob);
                    drop(tx.send((
                        seq,
                        Item {
                            result,
                            warning,
                            _charge: Some(charge),
                        },
                    )));
                }
            });
            seq += 1;
        }
    }
}

fn reservation(blob: &Blob) -> u64 {
    // Reserve both the compressed allocation and the successful decode's
    // storage. Every inline table entry adds 8 bytes for at least 2 on the
    // wire (WireBlock::inline_tables). A fresh buffer avoids inheriting some
    // larger block's capacity from the pool. The floor covers small codec
    // allocations and limits the channel and reorder window even for empty
    // blobs. An incorrect declared size can cost one inflating allocation
    // on the worker, bounded by the codec, but cannot enter the output queue.
    let floor = DIFF_STREAM_DECODE_BYTES.div_ceil(DEFAULT_DECODE_AHEAD as u64);
    (blob.retained_len() + 5 * blob.decoded_len_bound()).max(floor)
}

#[derive(Clone, Copy)]
struct DecodeState<'a> {
    metrics: &'a PipelineMetrics,
    scratch_pool: &'a AtomicU64,
    range_kinds: TypeFilter,
}

impl DecodeState<'_> {
    #[expect(
        clippy::redundant_closure_for_method_calls,
        reason = "the BlockBuffer method path is not generic over the buffer lifetime"
    )]
    fn block(&self, blob: &Blob, source: Option<&Arc<Path>>) -> Result<LocatedBlock> {
        let decoder = Decoder {
            blob,
            pool: None,
            refuse_kinds: false,
            metrics: self.metrics,
            scratch_pool: self.scratch_pool,
        };
        let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let (block, capacity, bounds) = if self.range_kinds == TypeFilter::none() {
                (decoder.block()?, 0, None)
            } else {
                let (block, capacity) = decoder.buffer(|buffer| buffer.block_with_capacity())?;
                let bounds = block.ordered_bounds(self.range_kinds);
                (block, capacity, bounds)
            };
            Ok(LocatedBlock {
                block,
                index: blob.blob_index(),
                offset: blob.offset(),
                bounds,
                capacity,
            })
        }));
        result
            .unwrap_or_else(|payload| Err(crate::error::panic_error("decode task", payload)))
            .map_err(|err| blob.locate_error(source, err))
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;
    use crate::block_builder::{BlockBuilder, HeaderBuilder};
    use crate::writer::{Compression, PbfWriter};
    use std::io::Cursor;
    use std::sync::atomic::AtomicUsize;

    #[derive(Default)]
    struct Warnings(AtomicUsize);

    impl crate::host::DiagnosticSink for Warnings {
        fn event(&self, event: &crate::host::Event<'_>) {
            if event.key == "indexdata.unrecognised_length" {
                self.0.fetch_add(1, Relaxed);
            }
        }
    }

    fn input(blobs: &[(i64, usize)]) -> BlobReader<Cursor<Vec<u8>>> {
        let mut pbf = Vec::new();
        let mut writer = PbfWriter::new(&mut pbf, Compression::None);
        writer
            .write_header(&HeaderBuilder::new().sorted().build().unwrap())
            .unwrap();
        let mut builder = BlockBuilder::new();
        for &(id, padding) in blobs {
            builder.add_node(id, 0, 0, std::iter::empty::<(&str, &str)>(), None);
            let mut block = builder.take_owned().unwrap().unwrap().bytes;
            // A legal unknown protobuf field makes this block expensive in
            // bytes without introducing an element or expensive validation.
            if padding > 0 {
                protohoggr::encode_bytes_field(&mut block, 100, &vec![0; padding]);
            }
            writer.write_primitive_block_no_indexdata(&block).unwrap();
        }
        writer.flush().unwrap();
        drop(writer);
        let mut reader = BlobReader::new_seekable(Cursor::new(pbf)).unwrap();
        reader.leading_header().unwrap();
        reader
    }

    fn first_id(block: &LocatedBlock) -> i64 {
        crate::osc::merge_join::element_id(&block.block.elements().next().unwrap())
    }

    #[test]
    fn a_byte_full_input_cannot_hold_up_the_other_head() {
        let _bound = pbfhogg_test_scratch::HangBound::arm(
            crate::tunables::TEST_HANG_BOUND,
            crate::tunables::TEST_HANG_REPORT_GRACE,
            "paired decode did not advance or join",
        );
        let blobs = [(-7, 512 * 1024), (-8, 0), (1, 0), (1, 0)];
        let mut sample = input(&blobs);
        let large = reservation(&sample.next().unwrap().unwrap());
        let small = reservation(&sample.next().unwrap().unwrap());
        assert!(large > small);
        let budgets = [ByteBudget::new(large + small - 1), ByteBudget::new(1)];
        let readers = [input(&blobs), input(&[(9, 0), (10, 0)])];
        let host = crate::host::Host::for_tests();
        let host = host.enter().unwrap();
        run_with_budgets(
            readers,
            &budgets,
            1,
            TypeFilter::none(),
            &host,
            |[mut old, mut new]| {
                assert_eq!(old.budget.bytes_while_parked(1), large);
                assert_eq!(
                    new.budget.bytes_while_parked(1),
                    small,
                    "oversize head admitted"
                );
                assert_eq!(first_id(&new.next_block()?.unwrap()), 9);
                assert_eq!(first_id(&new.next_block()?.unwrap()), 10);
                assert!(new.next_block()?.is_none());
                assert_eq!(old.budget.bytes_while_parked(1), large, "old still full");
                for (ordinal, &(id, _)) in (1u64..).zip(&blobs) {
                    let decoded = old.next_block()?.unwrap();
                    assert_eq!(first_id(&decoded), id);
                    assert_eq!(decoded.index, Some(ordinal));
                }
                assert!(old.next_block()?.is_none());
                Ok(())
            },
        )
        .unwrap();
    }

    #[test]
    fn a_ready_later_fault_and_warning_wait_for_the_cursor_frontier() {
        let warnings = Arc::new(Warnings::default());
        let mut host = crate::host::Host::for_tests();
        host.diagnostics = Diagnostics::new(Arc::<Warnings>::clone(&warnings));
        let host = host.enter().unwrap();
        let budget = ByteBudget::new(DIFF_STREAM_DECODE_BYTES);
        let (mut cursor, feed) = lane(&budget, None, &host);
        let scratch_pool = AtomicU64::new(0);
        let decode = DecodeState {
            metrics: &host.invocation.metrics().pipeline,
            scratch_pool: &scratch_pool,
            range_kinds: TypeFilter::none(),
        };
        let mut input = input(&[(-2, 0), (1, 0)]);
        let first = input.next().unwrap().unwrap();
        let second = input.next().unwrap().unwrap();
        for (seq, result) in [
            (2, Err(Error::invalid_data("later fault"))),
            (1, decode.block(&second, None)),
            (0, decode.block(&first, None)),
        ] {
            let item = Item {
                result: result.map(Some),
                warning: (seq == 2).then_some(IndexWarning {
                    len: 1,
                    offset: None,
                }),
                _charge: None,
            };
            feed.tx.send((seq, item)).unwrap();
        }
        drop(feed);
        assert_eq!(first_id(&cursor.next_block().unwrap().unwrap()), -2);
        assert_eq!(first_id(&cursor.next_block().unwrap().unwrap()), 1);
        assert_eq!(warnings.0.load(Relaxed), 0);
        assert!(matches!(cursor.next_block(), Err(e) if e.to_string().contains("later fault")));
        assert_eq!(warnings.0.load(Relaxed), 1);
    }
}
