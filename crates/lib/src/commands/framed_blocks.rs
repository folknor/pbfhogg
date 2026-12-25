//! Blocks framed on the worker that built them, and the builder such a
//! worker keeps between tasks.

use super::pbf_output::BlockSink;
use super::split;
use crate::block_builder::BlockBuilder;
use crate::error::Result;
use crate::writer::Compression;

/// Blocks framed as they complete, on the worker that built them: each
/// block is framed straight from the builder's buffer
/// (`BlockBuilder::lend_encoded`), so no encode buffer changes hands and a
/// task holds only compressed frames. The frames are written raw
/// (`PbfWriter::write_raw_owned`), as the worker-framing commands always
/// have.
pub(crate) struct FramedBlocks<'a> {
    pub(crate) compression: Compression,
    pub(crate) metrics: &'a crate::write::metrics::WriterMetrics,
    keep_indexdata: bool,
    keep_tagdata: bool,
    /// The frames so far, each with its block's kind, in flush order.
    pub(crate) frames: Vec<(crate::ElementKind, Vec<u8>)>,
    /// Wall time spent framing the blocks (index serialisation, compression
    /// and blob framing; not their encoding), for callers that report it.
    pub(crate) frame_ns: u64,
    /// Whether a refused block is cut ([`FramedBlocks::cutting`]).
    cut: bool,
}

impl<'a> FramedBlocks<'a> {
    /// Frames carrying the block's indexdata and tagdata.
    pub(crate) fn new(
        compression: Compression,
        metrics: &'a crate::write::metrics::WriterMetrics,
    ) -> Self {
        Self::with_fields(compression, metrics, true, true)
    }

    /// Frames whose `BlobHeader` keeps or omits indexdata and tagdata.
    pub(crate) fn with_fields(
        compression: Compression,
        metrics: &'a crate::write::metrics::WriterMetrics,
        keep_indexdata: bool,
        keep_tagdata: bool,
    ) -> Self {
        Self {
            compression,
            metrics,
            keep_indexdata,
            keep_tagdata,
            frames: Vec::new(),
            frame_ns: 0,
            cut: false,
        }
    }
}

impl FramedBlocks<'_> {
    /// Flush like [`BlockSink::flush`], except that a block too large for a
    /// PBF data blob ([`is_block_overflow`]) is returned as `Ok(Some(error))`
    /// rather than failing: no frame is pushed, and the builder is reset and
    /// ready for the next block all the same (`lend_encoded` encodes and
    /// resets before lending, and the overflow is the callback's outcome, not
    /// its error, so the encode buffer's retention rule still runs). For a
    /// caller that can re-encode the block's elements in smaller pieces.
    pub(crate) fn flush_or_overflow(
        &mut self,
        bb: &mut BlockBuilder,
    ) -> Result<Option<crate::error::Error>> {
        self.lend(bb, false)
    }

    /// Opt this sink into the shared cut (`commands/split.rs`): a block the
    /// writer refuses as too large is cut between elements on its lent
    /// bytes, inside the lend, and each piece framed with the index and
    /// tagdata scanned from its own bytes; a block no plan fits keeps its
    /// typed refusal. Only [`BlockSink::flush`] cuts, never
    /// [`Self::flush_or_overflow`], whose caller replays the overflow
    /// itself. Repack and degrade do not opt in: their layouts are count
    /// rules. A block that frames costs nothing more; the cut runs only on
    /// the writer's refusal.
    pub(crate) fn cutting(mut self) -> Self {
        self.cut = true;
        self
    }

    fn frame(
        &mut self,
        bytes: &[u8],
        index: &crate::blob_meta::BlobIndex,
        tagdata: Option<&[u8]>,
    ) -> Result<Vec<u8>> {
        let indexdata = index.serialize();
        crate::writer::frame_blob_pipelined(
            bytes,
            &self.compression,
            self.keep_indexdata.then_some(indexdata.as_slice()),
            if self.keep_tagdata { tagdata } else { None },
            None,
            self.metrics,
        )
    }

    fn lend(
        &mut self,
        bb: &mut BlockBuilder,
        recover: bool,
    ) -> Result<Option<crate::error::Error>> {
        let outcome = bb.lend_encoded(|block| {
            let t_frame = crate::counters::Stopwatch::start();
            match self.frame(block.bytes, &block.index, block.tagdata) {
                Ok(frame) => {
                    self.frames.push((block.index.kind, frame));
                    self.frame_ns += t_frame.elapsed_ns();
                    Ok(None)
                }
                Err(error) if is_block_overflow(&error) => {
                    if !(recover && self.cut) {
                        return Ok(Some(error));
                    }
                    let limits = split::Limits::new(self.compression);
                    let cut = split::cut_lent(
                        block.bytes,
                        block.index.kind,
                        block.index.count,
                        &limits,
                        &mut |piece| {
                            // Only each piece's framing is timed, as for a
                            // block that frames whole; the plan is not.
                            let t_piece = crate::counters::Stopwatch::start();
                            let frame =
                                self.frame(&piece.bytes, &piece.index, piece.tagdata.as_deref())?;
                            self.frames.push((piece.index.kind, frame));
                            self.frame_ns += t_piece.elapsed_ns();
                            Ok(())
                        },
                    )?;
                    Ok(if cut { None } else { Some(error) })
                }
                Err(error) => Err(error),
            }
        })?;
        Ok(outcome.flatten())
    }
}

/// Whether `error` is a data block's payload or encoded body over the PBF
/// blob limits: the one framing failure that cutting the block's elements
/// into smaller blocks can cure. Header-blob parts, and every other error,
/// are not.
pub(crate) fn is_block_overflow(error: &crate::error::Error) -> bool {
    use crate::error::{ErrorKind, OversizePart};
    matches!(
        error.kind(),
        ErrorKind::BlobTooLarge {
            part: OversizePart::Payload | OversizePart::Body,
            ..
        }
    )
}

impl BlockSink for FramedBlocks<'_> {
    fn flush(&mut self, bb: &mut BlockBuilder) -> Result<()> {
        match self.lend(bb, true)? {
            Some(error) => Err(error),
            None => Ok(()),
        }
    }
}

/// A worker's long-lived block builder, kept across the tasks of a worker
/// pool (an ordered pool's worker state, or apply-changes' rewrite workers)
/// as the worker's local state, built on the worker's own thread, so the
/// builder need not be `Send`: its buffers stay warm from one input blob to
/// the next instead of being preallocated and regrown per blob. Every
/// builder scratch buffer above the retention limit is released at each
/// block, and the encode buffer once a lent block has been framed (see
/// `BlockBuilder::release_outliers` and `BlockBuilder::lend_encoded`), so
/// the worker keeps a fixed bound, not the union of every outlier it met.
/// The last block's tag-key index is the one thing kept until the next
/// block replaces it.
///
/// What a kept builder holds is its working set, one block's worth per
/// buffer: at planet, hundreds of MB summed over apply-changes' rewrite
/// workers, with every buffer under the limit (`reference/performance/apply-changes.md`,
/// "apply-changes' retained encode storage, attributed"). That is the price
/// of keeping it, measured against per-blob builders when this was adopted;
/// lowering it means removing buffers that duplicate another's bytes, not
/// releasing ones the next block needs again.
pub(crate) struct WorkerBuilder {
    bb: BlockBuilder,
}

impl WorkerBuilder {
    pub(crate) fn new(bb: BlockBuilder) -> Self {
        Self { bb }
    }

    /// The builder for one task. A task that succeeded left it reset (every
    /// task ends with an unconditional flush, and a flush resets the builder
    /// whether or not it had a block to encode, pre-seeded string table
    /// included), and a task that failed ends its worker (neither pool hands
    /// a worker more work after a failure), so a builder still holding
    /// elements here is a broken invariant: refused, rather than letting
    /// another blob's elements into this one's output.
    pub(crate) fn task(&mut self) -> Result<&mut BlockBuilder> {
        if !self.bb.is_empty() {
            return Err(crate::error::Error::internal(
                "a worker block builder began a task holding another task's elements",
            ));
        }
        Ok(&mut self.bb)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A block past the 32 MiB payload limit, built by count: three
    /// relations with 13 MiB values, uncompressed so the run stays cheap.
    fn oversized_block() -> BlockBuilder {
        let mut bb = BlockBuilder::new();
        for id in 1..=3i64 {
            let value = "v".repeat(13 << 20) + &id.to_string();
            let members = [crate::block_builder::MemberData {
                id: crate::MemberId::Node(id),
                role: "outer",
            }];
            bb.add_relation(id, [("name", value.as_str())], &members, None);
        }
        bb
    }

    /// An opted-in sink cuts a block the writer refuses into frames that
    /// each hold some of its relations, in order; the strict sink, and
    /// `flush_or_overflow` on an opted-in one, keep the typed refusal.
    #[test]
    #[allow(clippy::unwrap_used)]
    fn a_cutting_sink_frames_an_oversized_block_in_pieces() {
        let compression = crate::write::compression::Compression::None;
        let metrics = crate::write::metrics::WriterMetrics::new();

        let mut strict = FramedBlocks::new(compression, &metrics);
        let error = BlockSink::flush(&mut strict, &mut oversized_block()).unwrap_err();
        assert!(is_block_overflow(&error), "{error}");
        assert!(strict.frames.is_empty());

        let mut cutting = FramedBlocks::new(compression, &metrics).cutting();
        let overflow = cutting.flush_or_overflow(&mut oversized_block()).unwrap();
        assert!(overflow.as_ref().is_some_and(is_block_overflow));
        assert!(cutting.frames.is_empty());

        let mut bb = oversized_block();
        BlockSink::flush(&mut cutting, &mut bb).unwrap();
        assert!(bb.is_empty());
        assert!(cutting.frames.len() >= 2, "{} frames", cutting.frames.len());
        let mut ids = Vec::new();
        for (kind, frame) in &cutting.frames {
            assert_eq!(*kind, crate::ElementKind::Relation);
            let mut reader = crate::blob::BlobReader::new(std::io::Cursor::new(frame.clone()));
            let block = reader.next().unwrap().unwrap().to_primitiveblock().unwrap();
            ids.extend(block.elements().map(|e| match e {
                crate::Element::Relation(r) => r.id(),
                _ => 0,
            }));
        }
        assert_eq!(ids, [1, 2, 3]);
    }
}
