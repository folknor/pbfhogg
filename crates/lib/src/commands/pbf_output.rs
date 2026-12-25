//! What every command that writes a PBF shares: the writer it opens from a
//! header, and the helpers that move finished blocks out of a builder.
//!
//! Outputs are written only through `crate::output` (the writer factory takes
//! a `BoundOutput`); the crate root denies the methods clippy.toml lists.

use super::header_overrides::HeaderOverrides;
use super::output_header;
use crate::block_builder::{BlockBuilder, OwnedBlock};
use crate::error::Result;
use crate::file_writer::FileWriter;
use crate::write::OutputBackend;
use crate::writer::{Compression, PbfWriter};

/// Flush the writer of a walk that succeeded, or fail the output of one that
/// did not and return its error.
pub(crate) fn finish_passthrough<T>(
    mut writer: PbfWriter<FileWriter>,
    scanned: Result<T>,
) -> Result<T> {
    match scanned {
        Ok(value) => {
            writer.flush()?;
            Ok(value)
        }
        Err(error) => {
            // Taking the inner writer fails the staging session. The pipeline
            // owns its writer, so into_inner returns its ownership error and
            // joins the pipeline through Drop. Keep the original scan error.
            drop(writer.into_inner());
            Err(error)
        }
    }
}

/// Where a worker's finished blocks go when its [`BlockBuilder`] flushes: the
/// receiving end of [`flush_local`] and the `ensure_*_capacity_local`
/// helpers, so one element walk can either keep owned blocks for the writer
/// to frame (`Vec<OwnedBlock>`) or frame each block on the spot from the
/// builder's own buffer ([`FramedBlocks`]).
pub(crate) trait BlockSink {
    /// Take the builder's current block, if it holds one.
    fn flush(&mut self, bb: &mut BlockBuilder) -> Result<()>;
}

/// Owned blocks, for a writer or a later stage to frame: each one moves the
/// builder's encode buffer out (`BlockBuilder::take_owned`).
impl BlockSink for Vec<OwnedBlock> {
    fn flush(&mut self, bb: &mut BlockBuilder) -> Result<()> {
        if let Some(owned) = bb.take_owned()? {
            self.push(owned);
        }
        Ok(())
    }
}

/// Flush the current block from a [`BlockBuilder`] into a worker's
/// [`BlockSink`].
///
/// Never touches a `PbfWriter`, so it can be called from worker threads.
pub(crate) fn flush_local<O: BlockSink + ?Sized>(
    bb: &mut BlockBuilder,
    output: &mut O,
) -> Result<()> {
    output.flush(bb)
}

/// Ensure the [`BlockBuilder`] has capacity for a node, flushing to local
/// output if full. Used by rayon worker threads in parallel batch processing.
///
/// These helpers cut by element kind and count only, never by bytes. A
/// block whose content passes the blob payload limit is refused when it is
/// framed, with the typed `BlobTooLarge` error, and nothing is published.
/// That is deliberate: repack's and degrade's output layouts are documented
/// count rules (the verifier predicts them from claims, and degrade's
/// unsort modes place their inversions by count), so a byte cut here would
/// silently break them, and a pre-add threshold cannot be exact without the
/// incoming element's size (a block under any threshold can still be
/// pushed over by its next element). A command that needs to write such
/// blocks recovers on the typed overflow with its records retained, as
/// apply-changes does (`apply_changes/overflow.rs`), or cuts the finished
/// wire bytes with the shared cut (`commands/split.rs`), as renumber, the
/// history time-filter, the sort / `cat --dedupe` sweep and
/// add-locations-to-ways do through their own integration points. The
/// blob-local re-encoders (cat re-encode, snapshot time-filter, extract,
/// multi-extract, tags-filter, getid, getparents) opt in through
/// [`FramedBlocks::cutting`], which cuts on the writer's refusal, or
/// `split::fit_blocks` over owned blocks before they are written. Repack
/// and degrade do not opt in.
pub(crate) fn ensure_node_capacity_local<O: BlockSink + ?Sized>(
    bb: &mut BlockBuilder,
    output: &mut O,
) -> Result<()> {
    if !bb.can_add_node() {
        flush_local(bb, output)?;
    }
    Ok(())
}

/// Ensure the [`BlockBuilder`] has capacity for a way, flushing to local
/// output if full.
pub(crate) fn ensure_way_capacity_local<O: BlockSink + ?Sized>(
    bb: &mut BlockBuilder,
    output: &mut O,
) -> Result<()> {
    if !bb.can_add_way() {
        flush_local(bb, output)?;
    }
    Ok(())
}

/// Ensure the [`BlockBuilder`] has capacity for a relation, flushing to local
/// output if full.
pub(crate) fn ensure_relation_capacity_local<O: BlockSink + ?Sized>(
    bb: &mut BlockBuilder,
    output: &mut O,
) -> Result<()> {
    if !bb.can_add_relation() {
        flush_local(bb, output)?;
    }
    Ok(())
}

/// Open a pipelined writer whose header [`output_header::build_one`] derives
/// from one input header and the facts the command states about its output.
///
/// Supports O_DIRECT and io_uring when the corresponding features are compiled
/// in and `backend` asks for them.
#[allow(clippy::too_many_arguments)]
pub(crate) fn writer_from_header(
    output: &crate::output::BoundOutput,
    compression: Compression,
    header: &crate::HeaderBlock,
    facts: &output_header::OutputFacts,
    overrides: &HeaderOverrides,
    backend: OutputBackend,
    host: &crate::host::Entered<'_>,
) -> Result<PbfWriter<FileWriter>> {
    let built = output_header::build_one(header, facts, overrides, host)?;
    writer_from_header_bytes(output, compression, &built.bytes, backend, host)
}

/// Open an output writer from prebuilt header bytes on the given backend.
///
/// The one place the backend is turned into a `PbfWriter`, and so the one
/// place that refuses a backend whose feature is not compiled. A backend the
/// caller named arrives here as named. For one it left open, a command whose
/// output pass is writer-bound at default `zlib:6` compression (apply-changes,
/// ALTW pass 2) passes `Parallel`, which lifts the ~1.5 GB/s NVMe single-thread
/// write ceiling, and every other passes `Buffered`.
///
/// Takes the run's [`BoundOutput`](crate::output::BoundOutput) rather than a
/// path: every backend writes the staging file, and only the command's single
/// publication owner renames it into place. The writer is
/// [`BoundOutput::pbf_writer`](crate::output::BoundOutput::pbf_writer): it holds the
/// output's writing session and leaves the `fsync` to publication.
pub(crate) fn writer_from_header_bytes(
    output: &crate::output::BoundOutput,
    compression: Compression,
    header_bytes: &[u8],
    backend: OutputBackend,
    host: &crate::host::Entered<'_>,
) -> Result<PbfWriter<FileWriter>> {
    output.pbf_writer_unissued(compression, header_bytes, backend, host)
}
