//! PBF file writer - blob framing and compression.
//!
//! Writes valid `.osm.pbf` files. The writer handles the low-level blob framing
//! (4-byte header length, BlobHeader, compressed Blob) and delegates block
//! construction to [`BlockBuilder`](crate::write::BlockBuilder).
//!
//! # Pipelined mode
//!
//! [`to_path`](PbfWriter::to_path) creates a writer that compresses blobs in
//! parallel using rayon, with a dedicated writer thread that reorders results
//! back into sequence order. Raw passthrough blobs bypass compression entirely.

use crate::blob_meta;
use crate::block_builder::OwnedBlock;
use crate::error::{Error, Result, panic_error};
use crate::output::Completion;
use crate::write::Finish;
use crate::write::file_writer::FileWriter;
use crate::write::metrics::WriterMetrics;
use std::borrow::Cow;
use std::fs::File;
use std::io::{BufWriter, Write};
use std::path::Path;
use std::sync::atomic::AtomicU64;
use std::sync::atomic::Ordering::Relaxed;

// Also under `crate::writer`, where the crate's own modules look for it.
pub(crate) use crate::write::compression::Compression;

// Blob framing / encoding helpers live in the sibling `framing` module.
#[cfg(any(feature = "changes", feature = "subset", feature = "transform"))]
pub(crate) use super::framing::frame_blob_pipelined;
#[cfg(any(feature = "subset", feature = "transform"))]
pub(crate) use super::framing::frame_owned_block_pipelined;
#[cfg(feature = "changes")]
pub(crate) use super::framing::reframe_raw_with_index;
pub(crate) use super::framing::{EncodedFrame, frame_blob};
use super::framing::{FrameScratch, PIPELINE_SCRATCH, frame_in_scratch, frame_owned_blob};
#[cfg(feature = "transform")]
pub(crate) use super::framing::{
    frame_blob_pipelined_pieces, strip_blob_header_fields, strip_header_block_fields,
};

// Pipeline plumbing (ordered channel items, sink trait, permit pool, writer
// thread) lives in the sibling `pipeline` module.
use super::pipeline::{
    FileOutputSink, OutputChunk, PermitGuard, Slot, WritePipeline, record_send_wait, recv_permit,
    write_accepted, writer_thread,
};
use crate::host::{Diagnostics, Executor};

/// Returned when a write is attempted on a `PbfWriter` whose inner writer was
/// moved into a pipeline writer thread (every pipelined constructor, and every
/// writer after `flush()`).
const WRITER_CONSUMED: &str = "PbfWriter: the pipelined writer owns the output file; \
                               no further writes are possible after flush()";

/// Recover the writer thread's own error after a pipeline `send` failed.
///
/// A `send` on the pipeline channel only fails because the receiver was
/// dropped, which means the writer thread has already exited - so the join
/// returns immediately and carries the real cause: ENOSPC, EIO, a short uring
/// write, a reorder gap. Every one of these call sites used to substitute
/// a generic "writer thread terminated" error, the caller `?`-bailed on
/// that, `Drop` discarded the join result, and the only description of what
/// actually went wrong was gone. Wrapping the innermost real cause is fine;
/// replacing it is not.
///
/// Takes the join handle, so a later `flush()` will not try to join twice; the
/// recovered error is retained for later writes and flushes.
///
/// This ends the pipeline's useful life, so it records the writer thread's
/// death for every later write (each then comes straight back here, without
/// reserving or dispatching anything) and waits for every framing job still
/// queued or running before it returns ([`WritePipeline::wait_for_framing`]).
/// Every caller holds proof the receiver is gone - an observed death notice
/// or a failed send - and no permit of its own.
fn pipeline_send_error(pipeline: &mut WritePipeline) -> Error {
    if let Some(completion) = &pipeline.completion {
        completion.fail();
    }
    pipeline.writer_gone.record();
    pipeline.wait_for_framing();
    if let Some(error) = &pipeline.recovered_error {
        return error.clone();
    }
    let error = match pipeline.join_handle.take() {
        Some(handle) => match handle.join() {
            Ok(Err(e)) => e,
            Ok(Ok(())) => Error::internal(
                "writer thread finished before all blobs were sent; output is incomplete",
            ),
            Err(payload) => panic_error("writer thread", payload),
        },
        // Defensive fallback: recovered failures normally return above.
        None => Error::internal("writer thread terminated"),
    };
    pipeline.recovered_error = Some(error.clone());
    error
}

fn flush_wrapped_writer<W: Write>(writer: &mut W, _metrics: &WriterMetrics) -> Result<()> {
    Ok(writer.flush()?)
}

fn sync_buffered_file(writer: &mut BufWriter<File>, metrics: &WriterMetrics) -> Result<()> {
    writer.flush()?;
    // `sync_file` records the fsync and decides on the original errno before
    // anything converts it.
    Ok(crate::write::file_writer::sync_file(
        writer.get_ref(),
        metrics,
    )?)
}

/// Take one dispatch permit, blocking until one is free, and return the guard
/// that gives it back.
///
/// The wait goes through [`recv_permit`] and is timed into
/// `writer_permit_wait_ns`.
///
/// The producer's own send paths ([`send_raw`]) hold the guard across their
/// send. The framing path (`write_osm_data`) moves it into the spawned
/// closure and binds it there first, so the permit outlives the spawn and is
/// released after the closure's `tx.send` (or on its unwind).
///
/// Every send path participates in the dispatch bound, including raw writes;
/// see [`WRITE_AHEAD`](crate::tunables::WRITE_AHEAD) for how channel backpressure differs from that bound.
fn acquire_permit(pipeline: &WritePipeline) -> Result<PermitGuard> {
    let t_permit = crate::counters::Stopwatch::start();
    recv_permit(&pipeline.permit_rx, &pipeline.executor, pipeline.metrics())
        .map_err(|_| Error::internal("pipelined writer permit pool disconnected"))?;
    t_permit.record_ns(&pipeline.metrics().permit_wait_ns);
    Ok(PermitGuard::new(pipeline.permit_tx.clone()))
}

/// Reserve the next output slot: a delivery-window token, a dispatch permit
/// and the sequence number the writer thread will place the item at, the
/// last as a [`Slot`] that owes the writer exactly one result for it. Every
/// pipelined write, framed or raw, starts here.
///
/// If a framing closure already found the writer thread gone, join it now
/// and return its real cause, rather than reading, copying or framing the
/// rest of the dataset into a channel nobody is reading (see `WriterGone`).
///
/// The window token comes first, while this thread holds no dispatch
/// permit: a disconnected window means the writer thread has let go of its
/// inbox, and recovering its error waits for every dispatch permit
/// (`pipeline_send_error`), which would deadlock on one held here. The
/// token is not returned by this side at all; the writer thread sends one
/// back per item it hands off (see
/// [`PIPELINE_DELIVERY_WINDOW`](crate::tunables::PIPELINE_DELIVERY_WINDOW)).
fn reserve(pipeline: &mut WritePipeline) -> Result<(PermitGuard, Slot)> {
    if pipeline.writer_gone.observed() {
        return Err(pipeline_send_error(pipeline));
    }
    let t_window = crate::counters::Stopwatch::start();
    // Test builds probe first, so a test can observe a producer that found
    // the window empty instead of inferring it from elapsed time.
    #[cfg(pbfhogg_test_hooks)]
    let window = match pipeline.window_rx.try_recv() {
        Ok(()) => Ok(()),
        Err(std::sync::mpsc::TryRecvError::Empty) => {
            pipeline.invocation.faults().on_window_wait();
            recv_permit(&pipeline.window_rx, &pipeline.executor, pipeline.metrics())
        }
        Err(std::sync::mpsc::TryRecvError::Disconnected) => Err(std::sync::mpsc::RecvError),
    };
    #[cfg(not(pbfhogg_test_hooks))]
    let window = recv_permit(&pipeline.window_rx, &pipeline.executor, pipeline.metrics());
    t_window.record_ns(&pipeline.metrics().window_wait_ns);
    if window.is_err() {
        return Err(pipeline_send_error(pipeline));
    }
    let permit = acquire_permit(pipeline)?;
    let seq = pipeline.seq;
    pipeline.seq += 1;
    Ok((permit, Slot::new(seq, pipeline.tx.clone())))
}

/// An already-framed item the producer sends itself, as the caller handed
/// it over: nothing is copied or measured until [`send_raw`] holds a slot.
enum RawPayload<'a> {
    Segments(super::pipeline::RawSegments),
    Borrowed(&'a [u8]),
    Owned(Vec<u8>),
    Chunks(Vec<Vec<u8>>),
    CopyRange {
        in_file: &'a crate::read::input::InputFile,
        offset: u64,
        len: u64,
    },
}

impl RawPayload<'_> {
    /// The item and byte counters of `m` this payload is reported under, and
    /// its byte count.
    fn metrics<'m>(&self, m: &'m WriterMetrics) -> (&'m AtomicU64, &'m AtomicU64, u64) {
        match self {
            Self::Borrowed(b) => (&m.payload_raw_items, &m.payload_raw_bytes, b.len() as u64),
            Self::Owned(b) => (&m.payload_raw_items, &m.payload_raw_bytes, b.len() as u64),
            Self::Segments(segments) => {
                (&m.payload_raw_items, &m.payload_raw_bytes, segments.len())
            }
            Self::Chunks(chunks) => (
                &m.payload_raw_chunk_items,
                &m.payload_raw_chunk_bytes,
                chunks.iter().map(|c| c.len() as u64).sum(),
            ),
            Self::CopyRange { len, .. } => (
                &m.payload_copy_range_items,
                &m.payload_copy_range_bytes,
                *len,
            ),
        }
    }

    /// Count this payload under its item and byte counters, as submitted
    /// (before the handoff, which may still fail).
    fn count(&self, m: &WriterMetrics) {
        let (items, bytes, len) = self.metrics(m);
        items.fetch_add(1, Relaxed);
        bytes.fetch_add(len, Relaxed);
    }

    /// The channel item. A borrowed payload is copied here.
    fn into_chunk(self) -> OutputChunk {
        match self {
            Self::Borrowed(b) => OutputChunk::Raw(b.to_vec()),
            Self::Owned(b) => OutputChunk::Raw(b),
            Self::Segments(segments) => OutputChunk::Segments(segments),
            Self::Chunks(chunks) => OutputChunk::RawChunks(chunks),
            Self::CopyRange {
                in_file,
                offset,
                len,
            } => OutputChunk::CopyRange {
                in_file: in_file.clone(),
                offset,
                len,
            },
        }
    }
}

/// Send one already-framed item from the producer thread: reserve a slot,
/// count it under its payload counters, and send it with the permit held
/// across the send, so raw writes share the dispatch bound with framing
/// tasks. The send can still block; see [`WRITE_AHEAD`](crate::tunables::WRITE_AHEAD).
///
/// Everything per payload happens after the reservation: the byte count
/// (a walk over the chunks for `Chunks`) before the send timer starts, and
/// building the item (the copy of a borrowed payload) inside it. A failed
/// send joins the writer thread and returns its own error, after giving the
/// permit back: that path waits for every permit.
fn send_raw(pipeline: &mut WritePipeline, payload: RawPayload<'_>) -> Result<()> {
    let (permit, slot) = reserve(pipeline)?;
    payload.count(pipeline.metrics());
    let t_send = crate::counters::Stopwatch::start();
    let sent = slot.send(Ok(payload.into_chunk()));
    if sent.is_ok() {
        record_send_wait(t_send, pipeline.metrics());
    }
    drop(permit);
    if sent.is_err() {
        return Err(pipeline_send_error(pipeline));
    }
    Ok(())
}

/// Where an `OSMData` blob's optional `BlobHeader` fields (indexdata,
/// tagdata, WayMembers) come from. Owned, so the pipelined path moves it
/// into the framing closure without copying.
enum BlobMeta {
    /// Scan the serialized block for its id range and tag keys. Runs on the
    /// framing worker in pipelined mode. A malformed block is an error; a
    /// valid block of a shape the index cannot describe gets no field.
    Scan,
    /// Emit none of the optional fields.
    Bare,
    /// The caller's pre-computed index and payloads, emitted exactly as
    /// given: an absent index, tagdata or WayMembers is not recomputed.
    Given {
        index: Option<blob_meta::BlobIndex>,
        tagdata: Option<Vec<u8>>,
        way_members: Option<Vec<u8>>,
    },
}

impl BlobMeta {
    /// Resolve against `block` and hand the three header fields
    /// (indexdata, tagdata, WayMembers) to `frame`, borrowed for the call.
    fn with_fields<R>(
        &self,
        block: &[u8],
        frame: impl FnOnce(Option<&[u8]>, Option<&[u8]>, Option<&[u8]>) -> Result<R>,
    ) -> Result<R> {
        match self {
            Self::Scan => {
                let (index, tags) = blob_meta::scan_block_ids_and_tags(block)?;
                let indexdata = index.map(|idx| idx.serialize());
                let tagdata = tags.and_then(|ti| ti.serialize());
                frame(
                    indexdata.as_ref().map(<[u8; 42]>::as_slice),
                    tagdata.as_deref(),
                    None,
                )
            }
            Self::Bare => frame(None, None, None),
            Self::Given {
                index,
                tagdata,
                way_members,
            } => {
                let indexdata = index.as_ref().map(blob_meta::BlobIndex::serialize);
                frame(
                    indexdata.as_ref().map(<[u8; 42]>::as_slice),
                    tagdata.as_deref(),
                    way_members.as_deref(),
                )
            }
        }
    }
}

/// One pipelined framing job: everything it owns, in the order it must be
/// released.
///
/// The executor closure captures this whole value (`move || job.run()`), so
/// a closure dropped unrun drops it intact, in field order: the slot first
/// (sending its ordered error), the permit last. A closure that touched the
/// fields one by one would capture them separately, and their drop order
/// would no longer be this declaration's. [`run`](Self::run) keeps the same
/// order on return and on unwind by binding the permit as its first local.
/// Either way, a writer holding every permit (`wait_for_framing`) knows no
/// job still holds its slot, invocation, sender or block bytes.
struct FramingJob {
    slot: Slot,
    panic_here: bool,
    compression: Compression,
    uncompressed: Vec<u8>,
    meta: BlobMeta,
    writer_gone: super::pipeline::WriterGone,
    invocation: crate::host::Permit,
    executor: Executor,
    permit: PermitGuard,
}

impl FramingJob {
    fn run(self) {
        // Bound first so it drops last - the permit is released after the
        // slot's send below, and also on the unwind path if any of the
        // framing work panics. See `PermitGuard`.
        let _permit = self.permit;
        // Every other field becomes a local declared after the permit,
        // before anything that can panic, so it drops before the permit.
        let slot = self.slot;
        let writer_gone = self.writer_gone;
        let invocation = self.invocation;
        let executor = self.executor;
        let uncompressed = self.uncompressed;
        let meta = self.meta;
        let compression = self.compression;
        let seq = slot.seq;
        framing_job_starts(&invocation, seq);
        assert!(!self.panic_here, "test hook: framing panic at seq {seq}");
        let metrics = &invocation.metrics().writer;
        // A scan runs here, on the framing worker, outside the scratch
        // borrow; its failure is this slot's ordered result.
        let framed = meta.with_fields(&uncompressed, |indexdata, tagdata, way_members| {
            PIPELINE_SCRATCH.with_borrow_mut(|scratch| {
                frame_owned_blob(
                    "OSMData",
                    &uncompressed,
                    &compression,
                    indexdata,
                    tagdata,
                    way_members,
                    scratch,
                    metrics,
                )
            })
        });
        // An uncompressed payload is the block itself: it travels on as the
        // frame's body segment for the backend to gather, never copied into
        // a contiguous frame here.
        let result = framed.map(|framed| framed.with_block(uncompressed));
        if let Ok(ref frame) = result {
            metrics.payload_framed_items.fetch_add(1, Relaxed);
            metrics.payload_framed_bytes.fetch_add(frame.len(), Relaxed);
            // Where the framing above actually ran, checked here on the
            // thread that ran it: a worker of the writer's own executor or
            // not. It must stay beside the framing call; moved to a wrapper
            // that hands framing elsewhere, it would report the wrapper's
            // thread instead.
            if executor.on_worker() {
                metrics
                    .payload_framed_on_executor_items
                    .fetch_add(1, Relaxed);
            }
        }
        drop(executor);
        let t_send = crate::counters::Stopwatch::start();
        // A failed send means the writer thread has already exited, and this
        // closure has no `Result` to return it in. Record it so the
        // producer's next call can join and surface the real cause instead
        // of grinding on to `flush()`. See `WriterGone`.
        // Counted as a framed payload above, not as a raw one, because this
        // slot was reserved by `write_osm_data`.
        if slot.send(result.map(OutputChunk::from)).is_err() {
            writer_gone.record();
        }
        record_send_wait(t_send, metrics);
        framing_job_ends(&invocation);
    }
}

/// Test hook: whether the framing closure for `seq` should panic (the
/// fault plan's `framing_panic_at`, see `crate::test_hooks`).
#[cfg(pbfhogg_test_hooks)]
fn framing_panics_at(cancel: &crate::host::Recorder, seq: usize) -> bool {
    cancel.faults().framing_panics_at(seq)
}
#[cfg(not(pbfhogg_test_hooks))]
fn framing_panics_at(_cancel: &crate::host::Recorder, _seq: usize) -> bool {
    false
}

/// Test hooks: a framing job starting and finishing (the fault plan's
/// `hold_framing_at` and `framing_jobs_done`, see `crate::test_hooks`).
#[cfg(pbfhogg_test_hooks)]
fn framing_job_starts(invocation: &crate::host::Recorder, seq: usize) {
    invocation.faults().on_framing_job(seq);
}
#[cfg(not(pbfhogg_test_hooks))]
fn framing_job_starts(_invocation: &crate::host::Recorder, _seq: usize) {}
#[cfg(pbfhogg_test_hooks)]
fn framing_job_ends(invocation: &crate::host::Recorder) {
    invocation.faults().on_framing_job_done();
}
#[cfg(not(pbfhogg_test_hooks))]
fn framing_job_ends(_invocation: &crate::host::Recorder) {}

/// Writes PBF files as a sequence of framed, compressed blobs.
///
/// # Usage
///
/// 1. Call [`write_header`](Self::write_header) with a serialized `HeaderBlock`.
/// 2. Call [`write_primitive_block`](Self::write_primitive_block) for each data block.
/// 3. Call [`flush`](Self::flush) when done.
///
/// For merge passthrough, use [`write_raw`](Self::write_raw) to copy unmodified
/// blob bytes directly.
///
/// # Pipelined mode
///
/// Use [`to_path`](Self::to_path) for parallel compression.
/// The header is written eagerly in the constructor; subsequent
/// `write_primitive_block` calls dispatch compression to the rayon pool,
/// and a dedicated writer thread reorders and writes results in sequence.
// wontfix(type-generic-bounds): bound on struct documents intent; removing is breaking
pub struct PbfWriter<W: Write> {
    writer: Option<W>,
    compression: Compression,
    pipeline: Option<WritePipeline>,
    /// A failed pipeline flush remains failed after its pipeline is consumed.
    flush_error: Option<Error>,
    /// Final operation for the owned synchronous writer. Generic writers only
    /// flush; the path-owned sync constructor also synchronizes the file.
    finalize_writer: fn(&mut W, &WriterMetrics) -> Result<()>,
    #[cfg(test)]
    /// Whether all successfully accepted writes have been explicitly flushed.
    finished: bool,
    /// Scratch buffers for sync-mode blob framing (unused in pipelined mode).
    scratch: FrameScratch,
    /// The writing session of the [`Output`](crate::Output) this writer
    /// fills, if any; see [`PbfWriter::with_completion`].
    completion: Option<Completion>,
    /// The file this writer fills, named in every error it returns: the
    /// output's destination when it fills an `Output` (taken from its
    /// [`Completion`]), else the path a path constructor was given. `None`
    /// for a writer over an arbitrary `Write`.
    output_name: Option<std::sync::Arc<Path>>,
    /// The invocation's cancellation token (a fresh, never-tripped one for
    /// the public constructors). Checked before every block a write method
    /// accepts, and by the writer thread between `copy_file_range` calls, so
    /// a long queued splice stops too. `flush`, `Drop` and the teardown they
    /// run (waiting for every framing job, joining the writer thread) never
    /// check it, so a cancelled writer still shuts down completely.
    cancel: crate::host::Permit,
    /// The census ticket of a writer issued to the caller; `None` for one the
    /// library built for itself. Declared after the permit, so it retires
    /// after the last recording.
    ticket: Option<crate::host::Ticket>,
}

impl PbfWriter<FileWriter> {
    /// Create a pipelined `PbfWriter` that compresses blobs in parallel.
    ///
    /// Writes the OSMHeader blob synchronously, then spawns a writer thread.
    /// Subsequent [`write_primitive_block`](Self::write_primitive_block) calls
    /// dispatch compression to the rayon pool. Raw passthrough blobs
    /// ([`write_raw`](Self::write_raw)) are sent directly to the writer thread.
    ///
    /// Call [`flush`](Self::flush) when done to join the writer thread and
    /// propagate any I/O errors.
    ///
    /// `executor` is where the framing work runs; [`Executor::Ambient`] is
    /// rayon's ambient pool. See [`Executor`] for what handing the writer a
    /// pool of your own means.
    pub fn to_path(
        path: &Path,
        compression: Compression,
        header_block_bytes: &[u8],
        executor: Executor,
    ) -> Result<Self> {
        let invocation = crate::host::Call::detached();
        named_path(
            path,
            Self::to_path_in(
                path,
                compression,
                header_block_bytes,
                executor,
                Diagnostics::discard(),
                Finish::Durable,
                invocation.permit(),
            )
            .map(Self::issued),
        )
    }

    /// [`PbfWriter::to_path`] under `host`: the framing work runs on the
    /// host's executor, and the writer observes and records into the host's
    /// invocation, so its `writer_*` counters are that invocation's.
    pub fn to_path_with(
        path: &Path,
        compression: Compression,
        header_block_bytes: &[u8],
        host: &crate::host::Host,
    ) -> Result<Self> {
        let host = &host.enter()?;
        named_path(
            path,
            Self::to_path_in(
                path,
                compression,
                header_block_bytes,
                host.executor.clone(),
                host.diagnostics.clone(),
                Finish::Durable,
                host.invocation.permit(),
            )
            .map(Self::issued),
        )
    }

    pub(crate) fn to_path_in(
        path: &Path,
        compression: Compression,
        header_block_bytes: &[u8],
        executor: Executor,
        diagnostics: Diagnostics,
        finish: Finish,
        cancel: crate::host::Permit,
    ) -> Result<Self> {
        // The buffered backend's writer thread reports nothing.
        drop(diagnostics);
        let writer = FileWriter::buffered_in(path, &cancel)?;
        Self::start_pipeline(
            writer,
            compression,
            header_block_bytes,
            executor,
            finish,
            cancel,
        )
    }

    /// Create a pipelined `PbfWriter` with `O_DIRECT` for page-cache-free writes.
    ///
    /// All writes bypass the kernel page cache, preventing cache pollution
    /// during planet-scale (80 GB+) PBF writes. Requires a filesystem that
    /// supports `O_DIRECT` (not tmpfs), and a `path` that is a regular file
    /// or absent: a FIFO, socket, device or directory is refused with
    /// [`OutputError::NotAFile`](crate::OutputError::NotAFile) before it is
    /// opened.
    #[cfg(feature = "linux-direct-io")]
    pub fn to_path_direct(
        path: &Path,
        compression: Compression,
        header_block_bytes: &[u8],
        executor: Executor,
    ) -> Result<Self> {
        let invocation = crate::host::Call::detached();
        named_path(
            path,
            Self::to_path_direct_in(
                path,
                compression,
                header_block_bytes,
                executor,
                Diagnostics::discard(),
                Finish::Durable,
                invocation.permit(),
            )
            .map(Self::issued),
        )
    }

    #[cfg(feature = "linux-direct-io")]
    pub(crate) fn to_path_direct_in(
        path: &Path,
        compression: Compression,
        header_block_bytes: &[u8],
        executor: Executor,
        diagnostics: Diagnostics,
        finish: Finish,
        cancel: crate::host::Permit,
    ) -> Result<Self> {
        // The O_DIRECT backend's writer thread reports nothing.
        drop(diagnostics);
        let writer = FileWriter::direct_in(path, &cancel)?;
        Self::start_pipeline(
            writer,
            compression,
            header_block_bytes,
            executor,
            finish,
            cancel,
        )
    }

    /// Create a pipelined `PbfWriter` that uses io_uring for output I/O.
    ///
    /// The writer thread uses `O_DIRECT` + io_uring `WriteFixed` with
    /// registered page-aligned buffers. This provides maximum throughput
    /// when the pipeline is I/O-bound (e.g. `Compression::None` on fast storage).
    ///
    /// Requires the `linux-io-uring` feature and Linux 5.1+. `path` must be a
    /// regular file or absent, as for `to_path_direct` (not linked: that
    /// method exists only with `linux-direct-io`).
    ///
    /// # Latent blocking scenario
    ///
    /// Startup waits on `init_rx.recv()` until the writer thread either
    /// sends an init result or drops its sender. If a buggy kernel left
    /// the writer thread wedged inside a uring setup syscall
    /// (`register_buffers`, `register_files`) without ever returning, this
    /// recv blocks indefinitely. Not reached on any observed kernel; the
    /// correct remediation, if ever needed, is `recv_timeout` - but
    /// picking a value is fraught (too short kills slow-init on a loaded
    /// host, too long doesn't help the wedged-kernel case) and should be
    /// driven by a real reproducer rather than speculation.
    #[cfg(feature = "linux-io-uring")]
    pub fn to_path_uring(
        path: &Path,
        compression: Compression,
        header_block_bytes: &[u8],
        executor: Executor,
    ) -> Result<Self> {
        let invocation = crate::host::Call::detached();
        named_path(
            path,
            Self::to_path_uring_in(
                path,
                compression,
                header_block_bytes,
                executor,
                Diagnostics::discard(),
                Finish::Durable,
                invocation.permit(),
            )
            .map(Self::issued),
        )
    }

    #[cfg(feature = "linux-io-uring")]
    pub(crate) fn to_path_uring_in(
        path: &Path,
        compression: Compression,
        header_block_bytes: &[u8],
        executor: Executor,
        diagnostics: Diagnostics,
        finish: Finish,
        cancel: crate::host::Permit,
    ) -> Result<Self> {
        use crate::write::uring_writer;

        // The writer thread writes no diagnostics: its init reports whether
        // the output takes range copies, and its error is its return value.
        drop(diagnostics);
        let framed_header = frame_blob(
            "OSMHeader",
            header_block_bytes,
            &compression,
            None,
            &cancel.metrics().writer,
        )?;

        let path_owned = path.to_path_buf();
        let thread_cancel = cancel.clone();
        let pipeline = WritePipeline::spawn_with_init(
            "writer thread",
            executor,
            cancel.clone(),
            move |rx, init_tx, expected| {
                uring_writer::uring_writer_thread(
                    rx,
                    path_owned,
                    framed_header,
                    init_tx,
                    expected,
                    finish,
                    &thread_cancel,
                )
            },
        )?;
        Ok(Self::from_pipeline(compression, pipeline, cancel))
    }

    /// Create a pipelined `PbfWriter` that fans disk writes out across
    /// a pool of pwrite-based worker threads on one shared file
    /// descriptor.
    ///
    /// Suited to the production `--compression none` + zstd:1 case
    /// where the single-threaded writer is the observed ceiling even
    /// with `--io-uring` (~1.49 GB/s of ~5 GB/s NVMe peak). The
    /// writer-thread still reorders items in global seq order; each
    /// WriteOp carries its final offset so pool workers run
    /// `pwrite`, `pwritev` or `copy_file_range(out_offset)` independently.
    pub fn to_path_parallel(
        path: &Path,
        compression: Compression,
        header_block_bytes: &[u8],
        executor: Executor,
    ) -> Result<Self> {
        let invocation = crate::host::Call::detached();
        named_path(
            path,
            Self::to_path_parallel_in(
                path,
                compression,
                header_block_bytes,
                executor,
                Diagnostics::discard(),
                Finish::Durable,
                invocation.permit(),
            )
            .map(Self::issued),
        )
    }

    pub(crate) fn to_path_parallel_in(
        path: &Path,
        compression: Compression,
        header_block_bytes: &[u8],
        executor: Executor,
        diagnostics: Diagnostics,
        finish: Finish,
        cancel: crate::host::Permit,
    ) -> Result<Self> {
        use crate::write::parallel_writer;

        // The writer thread writes no diagnostics: its init reports whether
        // the output takes range copies, and its error is its return value.
        drop(diagnostics);
        let framed_header = frame_blob(
            "OSMHeader",
            header_block_bytes,
            &compression,
            None,
            &cancel.metrics().writer,
        )?;

        let path_owned = path.to_path_buf();
        let thread_cancel = cancel.clone();
        let pipeline = WritePipeline::spawn_with_init(
            "parallel writer thread",
            executor,
            cancel.clone(),
            move |rx, init_tx, expected| {
                parallel_writer::parallel_writer_thread(
                    rx,
                    path_owned,
                    framed_header,
                    init_tx,
                    expected,
                    finish,
                    &thread_cancel,
                )
            },
        )?;
        Ok(Self::from_pipeline(compression, pipeline, cancel))
    }

    /// Shared pipelined setup: write header, spawn writer thread.
    fn start_pipeline(
        mut writer: FileWriter,
        compression: Compression,
        header_block_bytes: &[u8],
        executor: Executor,
        finish: Finish,
        cancel: crate::host::Permit,
    ) -> Result<Self> {
        // Write header synchronously before starting the pipeline.
        let metrics = &cancel.metrics().writer;
        let framed_header =
            frame_blob("OSMHeader", header_block_bytes, &compression, None, metrics)?;
        metrics.time_handoff(|| write_accepted(&mut writer, &framed_header, metrics))?;

        // Whether `write_raw_copy` may queue a copy here: a buffered output
        // takes them, with the identity of the file this writer writes for
        // the same-file refusal; a direct output takes none.
        let copies = match writer.buffered() {
            Some(buffered) => super::pipeline::RangeCopies::Supported(
                super::copy_range::FileId::of(buffered.get_ref())
                    .map_err(|e| Error::from(e).context("stat the output file"))?,
            ),
            None => super::pipeline::RangeCopies::Unsupported,
        };
        // Spawn the writer thread and hand it the writer wrapped in a sink.
        let sink = FileOutputSink::new(writer, finish, framed_header.len() as u64, cancel.clone());
        let pipeline = WritePipeline::spawn_with_init(
            "writer thread",
            executor,
            cancel.clone(),
            move |rx, init_tx, expected| writer_thread(rx, sink, copies, init_tx, expected),
        )?;
        Ok(Self::from_pipeline(compression, pipeline, cancel))
    }
}

impl<W: Write> PbfWriter<W> {
    /// A writer driving an already spawned pipeline: no inline writer, the
    /// pipeline's thread owns the output.
    fn from_pipeline(
        compression: Compression,
        pipeline: WritePipeline,
        cancel: crate::host::Permit,
    ) -> Self {
        PbfWriter {
            writer: None,
            compression,
            pipeline: Some(pipeline),
            flush_error: None,
            finalize_writer: flush_wrapped_writer::<W>,
            #[cfg(test)]
            finished: false,
            scratch: FrameScratch::new(),
            completion: None,
            output_name: None,
            cancel,
            ticket: None,
        }
    }

    /// Create a new `PbfWriter` wrapping the given writer.
    ///
    /// If `writer` is backed by a file, callers should wrap it in
    /// `BufWriter` with a 256 KiB capacity for best performance.
    /// PBF blobs are typically 16-64KB compressed, so the default 8KB
    /// `BufWriter` causes excessive write syscalls. See [`to_path`](Self::to_path)
    /// which applies this automatically. For synchronous file output that
    /// owns this buffer and synchronizes it on `flush`, use
    /// [`to_path_sync`](PbfWriter::to_path_sync).
    ///
    /// This constructor calls the supplied writer's ordinary `Write::flush`.
    /// It accepts arbitrary writers, including non-file outputs, so file
    /// durability is opt-in through [`to_path_sync`](PbfWriter::to_path_sync)
    /// and generic callers do not incur an implicit `fsync`.
    pub fn new(writer: W, compression: Compression) -> Self {
        let call = crate::host::Call::detached();
        Self::with_permit(writer, compression, call.permit()).issued()
    }

    /// [`PbfWriter::new`] under `invocation`: the writer observes the token
    /// and records its `writer_*` counters into it.
    ///
    /// # Errors
    /// [`ErrorKind::Sealed`](crate::ErrorKind::Sealed) when `invocation` has
    /// been sealed.
    #[allow(
        clippy::needless_pass_by_value,
        reason = "public signature: the writer takes a permit on the token it is handed"
    )]
    pub fn new_in(
        writer: W,
        compression: Compression,
        invocation: crate::host::Invocation,
    ) -> Result<Self> {
        let call = invocation.call()?;
        Ok(Self::with_permit(writer, compression, call.permit()).issued())
    }

    /// A synchronous writer under a permit, for the library's own use: not
    /// issued to a caller, so it takes no census ticket.
    pub(crate) fn with_permit(
        writer: W,
        compression: Compression,
        invocation: crate::host::Permit,
    ) -> Self {
        PbfWriter {
            writer: Some(writer),
            compression,
            pipeline: None,
            flush_error: None,
            finalize_writer: flush_wrapped_writer::<W>,
            #[cfg(test)]
            finished: true,
            scratch: FrameScratch::new(),
            completion: None,
            output_name: None,
            cancel: invocation,
            ticket: None,
        }
    }

    #[cfg(test)]
    #[inline(always)]
    fn mark_pending(&mut self) {
        self.finished = false;
    }

    #[cfg(not(test))]
    #[inline(always)]
    fn mark_pending(&mut self) {}

    #[cfg(test)]
    #[inline(always)]
    fn mark_finished(&mut self) {
        self.finished = true;
    }

    #[cfg(not(test))]
    #[inline(always)]
    fn mark_finished(&mut self) {}

    /// Test hook: the fault plan of the token this writer observes (see
    /// [`crate::test_hooks`]). The public path constructors mint a token per
    /// writer, so this is how a test reaches their worker loops; a writer
    /// built for an `Output` shares its invocation's token. Its
    /// `framing_panic_at` makes the framing work for that data blob (0-based,
    /// counting every blob sent through the pipeline) panic before it frames;
    /// a sync [`PbfWriter::new`] writer has no framing work.
    #[cfg(pbfhogg_test_hooks)]
    #[doc(hidden)]
    #[must_use]
    pub fn test_faults(&self) -> &crate::test_hooks::FaultPlan {
        self.cancel.faults()
    }

    /// Tie this writer to the writing session of the [`Output`](crate::Output)
    /// it fills. The session finishes only when [`flush`](Self::flush)
    /// succeeds; any failure the writer observes, or taking the inner writer
    /// out, fails it for good, and publication then refuses the output.
    #[must_use]
    pub(crate) fn with_completion(mut self, completion: Completion) -> Self {
        if let Some(pipeline) = self.pipeline.as_mut() {
            pipeline.completion = Some(completion.clone());
        }
        self.output_name = Some(std::sync::Arc::clone(completion.destination()));
        self.completion = Some(completion);
        self
    }

    /// Name this writer's output in `err` (once, however many layers pass
    /// it up). Cold: only a failure builds the name.
    #[cold]
    fn name_output(&self, err: Error) -> Error {
        match &self.output_name {
            Some(name) => err.writing(name),
            None => err,
        }
    }

    /// Fail the output's session on any error a write reports, from wherever
    /// in the method it came (a scan, a permit, framing, the write itself):
    /// a caller that carries on past a lost blob must not be able to certify
    /// the output with a later successful `flush`. A write after a successful
    /// `flush` fails too, and fails the session with it. The error names the
    /// output: a bare "No space left on device" does not say which file.
    fn poison_on_error<T>(&self, result: Result<T>) -> Result<T> {
        result.map_err(|e| {
            if let Some(completion) = &self.completion {
                completion.fail();
            }
            self.name_output(e)
        })
    }

    /// The invocation this writer observes and records its `writer_*`
    /// counters into: the caller's for a writer built under a host or token
    /// ([`BoundOutput::pbf_writer`](crate::BoundOutput::pbf_writer),
    /// [`PbfWriter::to_path_with`], [`PbfWriter::new_in`]), a fresh one of its
    /// own for the other public constructors, whose counters are then read
    /// from here ([`Invocation::for_each_counter`](crate::host::Invocation::for_each_counter)).
    #[must_use]
    pub fn invocation(&self) -> &crate::host::Invocation {
        &self.cancel
    }

    /// The token this writer observes, for a stage that feeds it and checks
    /// the same token at its own consumer.
    pub(crate) fn cancel_token(&self) -> &crate::host::Recorder {
        &self.cancel
    }

    /// This writer, issued to the caller: counted in its invocation's census
    /// as a `writer`. Idempotent, so a value issued twice keeps one ticket.
    #[must_use]
    pub(crate) fn issued(mut self) -> Self {
        if self.ticket.is_none() {
            self.ticket = Some(self.cancel.ticket(crate::host::Kind::Writer));
        }
        self
    }

    /// The per-block checkpoint: once the invocation's token is tripped each
    /// write method returns `ErrorKind::Cancelled` before doing any work,
    /// which fails the output's session like any write error and sends the
    /// command down its existing writer-error path.
    #[inline]
    fn check_cancel(&self) -> Result<()> {
        self.cancel.check()
    }

    /// Write the `OSMHeader` blob. Must be the first blob in the file.
    ///
    /// Not needed when using [`to_path`](Self::to_path), which writes the
    /// header in the constructor.
    ///
    /// `header_block_bytes` is a serialized `HeaderBlock` protobuf message,
    /// typically produced by [`HeaderBuilder::build`](crate::write::HeaderBuilder::build).
    pub fn write_header(&mut self, header_block_bytes: &[u8]) -> Result<()> {
        let _call = self.cancel.call();
        let result = self
            .check_cancel()
            .and_then(|()| self.write_blob("OSMHeader", header_block_bytes));
        let result = self.poison_on_error(result);
        if result.is_ok() {
            self.mark_pending();
        }
        result
    }

    /// Write an `OSMData` blob from a serialized `PrimitiveBlock`.
    ///
    /// In pipelined mode, compression is dispatched to the rayon pool and
    /// this method returns immediately. Errors from compression or I/O are
    /// deferred until [`flush`](Self::flush).
    ///
    /// `block_bytes` is produced by [`BlockBuilder::take`](crate::write::BlockBuilder::take).
    #[cfg_attr(feature = "hotpath", hotpath::measure)]
    pub fn write_primitive_block(&mut self, block_bytes: &[u8]) -> Result<()> {
        let _call = self.cancel.call();
        let result = self
            .check_cancel()
            .and_then(|()| self.write_osm_data(Cow::Borrowed(block_bytes), BlobMeta::Scan));
        self.poison_on_error(result)
    }

    /// Write an `OSMData` blob without the `indexdata` / `tagdata`
    /// `BlobHeader` fields.
    ///
    /// `write_primitive_block` always scans the serialized block for the
    /// id range and present tag keys and emits both `indexdata` (field 2,
    /// 42-byte v3 blob index) and `tagdata` (field 4, tag key index). Some
    /// consumers want to produce byte-for-byte PBFs matching third-party
    /// tools that do not emit either field, or to exercise read paths
    /// (`diff_element_stream`, `ElementReader` fallback) that only fire
    /// on non-indexed inputs. This method is the opt-out.
    ///
    /// The `PrimitiveBlock` payload itself is unchanged - only the outer
    /// `BlobHeader` differs. Readers that skip missing optional fields
    /// treat the output identically to an indexed blob.
    // Keep this public: emitting standard PBF without private indexes is a
    // supported writer operation, including for downstream fixture producers.
    #[cfg_attr(feature = "hotpath", hotpath::measure)]
    pub fn write_primitive_block_no_indexdata(&mut self, block_bytes: &[u8]) -> Result<()> {
        let _call = self.cancel.call();
        let result = self
            .check_cancel()
            .and_then(|()| self.write_osm_data(Cow::Borrowed(block_bytes), BlobMeta::Bare));
        self.poison_on_error(result)
    }

    /// Write an `OSMData` blob, taking ownership of an encoded block.
    ///
    /// Like [`write_primitive_block`](Self::write_primitive_block) but moves
    /// the block bytes and its tagdata and WayMembers payloads into the
    /// pipeline closure instead of copying them, and frames with the block's
    /// pre-computed [`BlobIndex`](crate::blob_meta::BlobIndex) from
    /// [`BlockBuilder::take_owned`](crate::write::BlockBuilder::take_owned)
    /// instead of rescanning the serialized bytes. The block's tagdata and
    /// WayMembers are emitted exactly as given: an absent one is not
    /// recomputed.
    #[cfg_attr(feature = "hotpath", hotpath::measure)]
    pub(crate) fn write_primitive_block_owned(&mut self, block: OwnedBlock) -> Result<()> {
        self.write_owned_block(block, true)
    }

    /// [`write_primitive_block_owned`](Self::write_primitive_block_owned)
    /// without the indexdata field, as
    /// [`write_primitive_block_no_indexdata`](Self::write_primitive_block_no_indexdata)
    /// is to `write_primitive_block`; the block's tagdata and WayMembers are
    /// still emitted as given (clear them on the block to omit them).
    #[cfg_attr(feature = "hotpath", hotpath::measure)]
    pub(crate) fn write_primitive_block_owned_no_indexdata(
        &mut self,
        block: OwnedBlock,
    ) -> Result<()> {
        self.write_owned_block(block, false)
    }

    /// The compression this writer frames blocks with, for a caller that
    /// frames on its own workers and hands the frames to
    /// [`write_raw_owned`](Self::write_raw_owned).
    pub(crate) fn compression(&self) -> Compression {
        self.compression
    }

    fn write_owned_block(&mut self, block: OwnedBlock, keep_indexdata: bool) -> Result<()> {
        let OwnedBlock {
            bytes,
            index,
            tagdata,
            way_members,
        } = block;
        let meta = BlobMeta::Given {
            index: keep_indexdata.then_some(index),
            tagdata,
            way_members,
        };
        let result = self
            .check_cancel()
            .and_then(|()| self.write_osm_data(Cow::Owned(bytes), meta));
        self.poison_on_error(result)
    }

    /// The one per-block dispatch behind the `write_primitive_block*` entry
    /// points, which differ only in where the block's index fields come from
    /// ([`BlobMeta`]) and whether the bytes arrive owned.
    ///
    /// Pipelined: reserve a slot (the dispatch permit bounds in-flight
    /// framing work; see `PIPELINE_DISPATCH_PERMITS` for the planet-scale
    /// OOM story behind it), only then take ownership of borrowed bytes,
    /// and frame on the writer's executor. A scan or framing failure travels
    /// as that slot's ordered result. Sync: resolve and frame on the caller,
    /// writing straight from the scratch with no copy of the block.
    fn write_osm_data(&mut self, block: Cow<'_, [u8]>, meta: BlobMeta) -> Result<()> {
        if let Some(ref mut pipeline) = self.pipeline {
            let (permit, slot) = reserve(pipeline)?;
            let job = FramingJob {
                panic_here: framing_panics_at(&self.cancel, slot.seq),
                slot,
                compression: self.compression,
                uncompressed: block.into_owned(),
                meta,
                writer_gone: pipeline.writer_gone.clone(),
                invocation: pipeline.invocation.clone(),
                executor: pipeline.executor.clone(),
                permit,
            };
            #[cfg(pbfhogg_test_hooks)]
            job.invocation.faults().on_framing_dispatch();
            pipeline.executor.spawn(move || job.run());
            self.mark_pending();
            Ok(())
        } else {
            let result = meta.with_fields(&block, |indexdata, tagdata, way_members| {
                self.write_framed_blob("OSMData", &block, indexdata, tagdata, way_members)
            });
            if result.is_ok() {
                self.mark_pending();
            }
            result
        }
    }

    /// Write pre-framed raw blob bytes directly to the output.
    ///
    /// Used for passthrough of unaffected blocks during merge.
    /// The caller is responsible for providing valid framed bytes:
    /// `[4-byte BE header_len][BlobHeader][Blob]`.
    ///
    /// In pipelined mode, the data is sent directly to the writer thread
    /// (no rayon task needed since there is no compression work).
    pub fn write_raw(&mut self, raw_framed_bytes: &[u8]) -> Result<()> {
        let _call = self.cancel.call();
        let result = self
            .check_cancel()
            .and_then(|()| self.write_raw_unchecked(raw_framed_bytes));
        self.poison_on_error(result)
    }

    fn write_raw_unchecked(&mut self, raw_framed_bytes: &[u8]) -> Result<()> {
        if let Some(ref mut pipeline) = self.pipeline {
            send_raw(pipeline, RawPayload::Borrowed(raw_framed_bytes))?;
            self.mark_pending();
            Ok(())
        } else {
            self.write_raw_sync(RawPayload::Borrowed(raw_framed_bytes))
        }
    }

    /// The synchronous writer's raw write: the same payload and byte
    /// accounting as the pipelined path (`send_raw` plus the writer thread's
    /// handoff), so the counters mean the same thing on both.
    fn write_raw_sync(&mut self, payload: RawPayload<'_>) -> Result<()> {
        let metrics = &self.cancel.metrics().writer;
        payload.count(metrics);
        // `writer` is `None` for every pipelined constructor (the file was
        // moved into the writer thread) and stays `None` after `flush()`
        // joins that thread, so a write on a finished pipelined writer lands
        // here. That used to panic out of a public `&mut self` method; a
        // caller error on a public API is an error to return, not a panic.
        let w = self
            .writer
            .as_mut()
            .ok_or_else(|| Error::invalid_argument(WRITER_CONSUMED))?;
        let result = metrics.time_handoff(|| match payload {
            RawPayload::Borrowed(bytes) => write_accepted(w, bytes, metrics),
            RawPayload::Owned(bytes) => write_accepted(w, &bytes, metrics),
            RawPayload::Segments(segments) => segments
                .bytes
                .iter()
                .try_for_each(|bytes| write_accepted(&mut *w, bytes, metrics)),
            RawPayload::Chunks(chunks) => chunks
                .iter()
                .try_for_each(|chunk| write_accepted(&mut *w, chunk, metrics)),
            // A splice is only ever sent to a pipeline's writer thread
            // (`PbfWriter<FileWriter>::write_raw_copy`); no synchronous
            // writer has a file to splice into.
            RawPayload::CopyRange { .. } => Err(Error::internal(
                "a copy range is only written through a pipeline",
            )),
        });
        if result.is_ok() {
            self.mark_pending();
        }
        result
    }

    /// Write pre-framed raw blob bytes, taking ownership of the Vec.
    ///
    /// Like [`write_raw`](Self::write_raw) but moves the Vec into the
    /// pipeline channel instead of copying. Use when the caller already
    /// owns the bytes and won't need them afterwards (e.g. merge passthrough
    /// with `std::mem::take`).
    pub fn write_raw_owned(&mut self, raw_framed_bytes: Vec<u8>) -> Result<()> {
        let _call = self.cancel.call();
        let result = self
            .check_cancel()
            .and_then(|()| self.write_raw_owned_unchecked(raw_framed_bytes));
        self.poison_on_error(result)
    }

    fn write_raw_owned_unchecked(&mut self, raw_framed_bytes: Vec<u8>) -> Result<()> {
        if let Some(ref mut pipeline) = self.pipeline {
            send_raw(pipeline, RawPayload::Owned(raw_framed_bytes))?;
            self.mark_pending();
            Ok(())
        } else {
            self.write_raw_sync(RawPayload::Owned(raw_framed_bytes))
        }
    }

    /// Write a frame a worker framed itself (see
    /// [`frame_owned_block_pipelined`]), whole or as envelope and body.
    pub(crate) fn write_encoded_frame(&mut self, frame: EncodedFrame) -> Result<()> {
        match frame {
            EncodedFrame::Whole(frame) => self.write_raw_owned(frame),
            EncodedFrame::Segments(segments) => self.write_raw_segments(segments),
        }
    }

    /// Write one pre-framed frame as its envelope and body segments, which
    /// the backend gathers in order without assembling the frame.
    pub(crate) fn write_raw_segments(
        &mut self,
        segments: super::pipeline::RawSegments,
    ) -> Result<()> {
        let _call = self.cancel.call();
        let result = self.check_cancel().and_then(|()| {
            let payload = RawPayload::Segments(segments);
            if let Some(ref mut pipeline) = self.pipeline {
                send_raw(pipeline, payload)?;
                self.mark_pending();
                Ok(())
            } else {
                self.write_raw_sync(payload)
            }
        });
        self.poison_on_error(result)
    }

    /// Write multiple pre-framed raw blob chunks without concatenating them.
    ///
    /// Like [`write_raw_owned`](Self::write_raw_owned) but accepts a list of
    /// owned chunks. Chunks are written in order and file backends can
    /// submit them together with vectored I/O.
    pub fn write_raw_chunks(&mut self, chunks: Vec<Vec<u8>>) -> Result<()> {
        let _call = self.cancel.call();
        let result = self
            .check_cancel()
            .and_then(|()| self.write_raw_chunks_unchecked(chunks));
        self.poison_on_error(result)
    }

    fn write_raw_chunks_unchecked(&mut self, chunks: Vec<Vec<u8>>) -> Result<()> {
        if let Some(ref mut pipeline) = self.pipeline {
            send_raw(pipeline, RawPayload::Chunks(chunks))?;
            self.mark_pending();
            Ok(())
        } else {
            self.write_raw_sync(RawPayload::Chunks(chunks))
        }
    }

    /// Flush the underlying writer.
    ///
    /// In pipelined mode, this waits for every framing job, joins the writer
    /// thread and propagates any deferred compression or I/O errors. It
    /// returns, with or without an error, only once none of the writer's
    /// framing work is left on its executor, so no framing job moves the
    /// invocation's counters after it
    /// ([`Invocation::for_each_counter`](crate::host::Invocation::for_each_counter)).
    /// A write that reports the writer thread's failure, and `Drop`, wait
    /// the same way.
    ///
    /// `flush` finishes the writer. It does not reopen a direct path: a
    /// pipelined `PbfWriter` never held the output file in the first place
    /// (every pipelined constructor moves it into the writer thread), so
    /// there is nothing for a later write to fall back to. Any write after
    /// `flush` on a pipelined writer fails with "the pipelined writer owns
    /// the output file". Successful repeated flushes are harmless. A pipeline
    /// failure remains an error on every later flush, including one already
    /// reported by a write; its original cause is retained.
    ///
    /// After successful writes, `flush` checks completion and reports deferred
    /// errors. The public file-backed constructors (`to_path*`,
    /// [`to_path_sync`](PbfWriter::to_path_sync)) also sync the file; a writer
    /// from [`BoundOutput::pbf_writer`](crate::BoundOutput::pbf_writer) does not, because
    /// the output's publication syncs it (on Linux, a buffered
    /// target that does not support `fsync` - a FIFO, socket or character
    /// device such as `/dev/null` - is not an error); a synchronous writer
    /// created with `new` only calls its underlying `Write::flush`, which does
    /// not guarantee durability. Dropping without flushing performs cleanup
    /// but cannot report errors or a missing tail.
    #[cfg_attr(feature = "hotpath", hotpath::measure)]
    pub fn flush(&mut self) -> Result<()> {
        let _call = self.cancel.call();
        let pipelined = self.pipeline.is_some();
        let result = self.flush_inner();
        if pipelined {
            self.flush_error = result.as_ref().err().cloned();
        }
        if let Some(completion) = &self.completion {
            if result.is_ok() {
                completion.finish();
                // Finishing is terminal for a writer filling an output: a
                // synchronous writer drops its inner writer (already flushed)
                // so a later write fails instead of buffering bytes that the
                // published file would not contain.
                self.writer = None;
            } else {
                completion.fail();
            }
        }
        result.map_err(|e| self.name_output(e))
    }

    fn flush_inner(&mut self) -> Result<()> {
        self.mark_finished();
        if let Some(error) = &self.flush_error {
            return Err(error.clone());
        }
        let t_flush = crate::counters::Stopwatch::start();
        if let Some(mut pipeline) = self.pipeline.take() {
            // State the final item count BEFORE dropping the sender, so the
            // store is ordered ahead of the disconnect the writer thread
            // observes. Without it the writer cannot tell a complete stream
            // from one whose last framing task died: both close a channel
            // with an empty reorder buffer. See `SeqTotal`.
            pipeline.expected.announce(pipeline.seq);
            // Every framing job ends before the join, on success and failure
            // alike: a writer thread that stopped at an error says nothing
            // about the jobs behind it. See `wait_for_framing`.
            pipeline.wait_for_framing();
            // Drop sender to signal the writer thread that no more items are coming.
            drop(pipeline.tx);
            if let Some(error) = pipeline.recovered_error.take() {
                return Err(error);
            }
            if let Some(handle) = pipeline.join_handle.take() {
                handle
                    .join()
                    .map_err(|payload| panic_error("writer thread", payload))??;
            }
        }
        if let Some(ref mut w) = self.writer {
            let finalize = self.finalize_writer;
            finalize(w, &self.cancel.metrics().writer)?;
        }
        t_flush.record_ns(&self.cancel.metrics().writer.flush_ns);
        // Deliberately does NOT emit the writer counters. The set is the
        // invocation's, so emitting here made a multi-writer command
        // (`multi-extract` opens one writer per region) publish the same
        // running totals once per region flush, which reads as a per-region
        // breakdown and is not one. The counters are emitted once per
        // invocation instead - `Invocation::emit_counters`, which
        // the CLI calls on its single exit path.
        Ok(())
    }

    /// Consume the writer and return the inner writer.
    ///
    /// In pipelined mode, the writer was moved to the writer thread and is
    /// not recoverable. Use [`flush`](Self::flush) before dropping instead.
    ///
    /// # Errors
    ///
    /// Returns an invalid-argument error if the writer was consumed by a
    /// pipeline, as every other write method does.
    pub fn into_inner(self) -> Result<W> {
        // Held through the writer's own teardown, which can wait for framing
        // jobs and join its writer thread: `this` is declared after the call,
        // so it drops first.
        let _call = self.cancel.call();
        let mut this = self;
        // The inner writer leaves without end-of-stream finalization, so a
        // writer filling an output can no longer certify it.
        if let Some(completion) = &this.completion {
            completion.fail();
        }
        this.mark_finished();
        this.writer
            .take()
            .ok_or_else(|| Error::invalid_argument(WRITER_CONSUMED))
    }

    // wontfix(type-no-stringly): blob_type is &str matching protobuf wire format;
    // only 2 constants ("OSMHeader"/"OSMData"), no real typo risk.
    #[cfg_attr(feature = "hotpath", hotpath::measure)]
    fn write_blob(&mut self, blob_type: &str, uncompressed: &[u8]) -> Result<()> {
        self.write_framed_blob(blob_type, uncompressed, None, None, None)
    }

    /// Encode, compress, and write a blob directly to the writer using reusable
    /// scratch buffers. Eliminates all intermediate `Vec` allocations after
    /// warmup, except that a scratch buffer grown past the framing module's
    /// 4 MiB retention limit is dropped after its blob and regrown on demand.
    ///
    /// The framing is the pipelined path's own (`frame_in_scratch`); only the
    /// hand-off differs, writing the parts from the scratch instead of
    /// swapping them out, so the size guards cannot drift apart again.
    fn write_framed_blob(
        &mut self,
        blob_type: &str,
        uncompressed: &[u8],
        indexdata: Option<&[u8]>,
        tagdata: Option<&[u8]>,
        way_members: Option<&[u8]>,
    ) -> Result<()> {
        // `frame_in_scratch` trims on entry. Trim again on every exit, error
        // or not, because this path keeps its buffers in the scratch rather
        // than handing them off, so an outlier would otherwise stay pinned in
        // this writer until its next blob.
        let result =
            self.write_framed_blob_inner(blob_type, uncompressed, indexdata, tagdata, way_members);
        self.scratch
            .trim_oversize_retained_buffers(&self.cancel.metrics().writer);
        result
    }

    fn write_framed_blob_inner(
        &mut self,
        blob_type: &str,
        uncompressed: &[u8],
        indexdata: Option<&[u8]>,
        tagdata: Option<&[u8]>,
        way_members: Option<&[u8]>,
    ) -> Result<()> {
        let metrics = &self.cancel.metrics().writer;
        let frame = frame_in_scratch(
            blob_type,
            uncompressed,
            &self.compression,
            indexdata,
            tagdata,
            way_members,
            &mut self.scratch,
            metrics,
        )?;
        // Counted once framing succeeds, before the write, as the pipelined
        // framing closure does; the header frame is not a payload.
        if blob_type == "OSMData" {
            metrics.payload_framed_items.fetch_add(1, Relaxed);
            metrics
                .payload_framed_bytes
                .fetch_add(frame.len() as u64, Relaxed);
        }
        // Write the frame parts directly - no intermediate `out` Vec. One
        // handoff; bytes counted per part, like every other backend.
        let writer = self
            .writer
            .as_mut()
            .ok_or_else(|| Error::invalid_argument(WRITER_CONSUMED))?;
        metrics.time_handoff(|| {
            frame
                .parts()
                .into_iter()
                .try_for_each(|part| write_accepted(&mut *writer, part, metrics))
        })
    }
}

impl PbfWriter<BufWriter<File>> {
    /// A synchronous writer over the staged file of an
    /// [`Output`](crate::Output): like [`to_path_sync`](Self::to_path_sync),
    /// but `flush` only flushes, because publication syncs the file. The
    /// writer runs under `invocation`, the run's.
    pub(crate) fn to_staged_file(
        path: &Path,
        compression: Compression,
        invocation: &crate::host::Invocation,
    ) -> Result<Self> {
        let call = invocation.call()?;
        let file = super::create_backend_file(path)?;
        let buffered = BufWriter::with_capacity(crate::write::IO_BUF_BYTES, file);
        Ok(Self::with_permit(buffered, compression, call.permit()))
    }

    /// Create a synchronous writer that owns a 256 KiB buffered output file.
    ///
    /// The returned writer has no header yet. Call
    /// [`write_header`](Self::write_header), write its blocks, then call
    /// [`flush`](Self::flush). `flush` pushes the buffered bytes onward and
    /// synchronizes the file. Use [`PbfWriter::new`] when the caller owns an
    /// arbitrary `Write` value and only needs its ordinary `Write::flush`
    /// behavior.
    pub fn to_path_sync(path: &Path, compression: Compression) -> Result<Self> {
        let file = super::create_backend_file(path).map_err(|e| Error::from(e).writing(path))?;
        let buffered = BufWriter::with_capacity(crate::write::IO_BUF_BYTES, file);
        let mut writer = Self::new(buffered, compression);
        writer.finalize_writer = sync_buffered_file;
        writer.output_name = Some(std::sync::Arc::from(path));
        Ok(writer)
    }
}

#[cfg(feature = "linux-direct-io")]
impl PbfWriter<crate::write::DirectWriter> {
    /// Create a synchronous writer that owns an output file opened with
    /// `O_DIRECT`: [`to_path_direct`](PbfWriter::to_path_direct) without the
    /// threads.
    ///
    /// The returned writer has no header yet. Call
    /// [`write_header`](Self::write_header), write its blocks, then call
    /// [`flush`](Self::flush), which ends the file and synchronizes it. After
    /// that nothing more can be written: direct I/O writes whole pages, and the
    /// last one has been cut to size. A second `flush` is allowed.
    ///
    /// # Errors
    ///
    /// The path cannot be created, or names something else than a regular file,
    /// or its filesystem has no direct I/O.
    pub fn to_path_direct_sync(path: &Path, compression: Compression) -> Result<Self> {
        let call = crate::host::Call::detached();
        // Recorded in the writer's own invocation, which the file does not
        // hold on to: see `DirectWriter`.
        let opened = crate::write::DirectWriter::create_in(path, &call).map(|file| {
            let mut writer = Self::with_permit(file, compression, call.permit()).issued();
            writer.finalize_writer = |file, metrics| {
                file.flush()?;
                Ok(file.sync_all(metrics)?)
            };
            writer
        });
        named_path(path, opened)
    }
}

/// A path constructor's result, named for `path`: its errors, and every
/// error the writer returns afterwards.
fn named_path<W: Write>(path: &Path, result: Result<PbfWriter<W>>) -> Result<PbfWriter<W>> {
    match result {
        Ok(mut writer) => {
            writer.output_name = Some(std::sync::Arc::from(path));
            Ok(writer)
        }
        Err(e) => Err(e.writing(path)),
    }
}

/// Cleanup only: waits for every framing job, joins the writer thread and
/// reports nothing. A writer that
/// was not [`flush`](PbfWriter::flush)ed may be missing its tail, and `Drop`
/// cannot report the deferred error. Dropping unflushed on an error return is
/// allowed: the caller's primary error dominates.
///
/// The crate's own unit-test builds assert after cleanup when accepted writes
/// reach `Drop` without a flush on a non-panicking path, so a forgotten flush
/// in those tests fails loudly. The check is deliberately not a plain
/// `debug_assertions` one: `Drop` cannot tell a forgotten flush from an
/// ordinary `?` bail-out, and in any debug build (the CLI under the test
/// sweeps, a library consumer's debug build) it would replace the caller's
/// real error with a panic on every error path.
impl<W: Write> Drop for PbfWriter<W> {
    fn drop(&mut self) {
        #[cfg(test)]
        let finished = self.finished;
        if let Some(mut pipeline) = self.pipeline.take() {
            // As in `flush`: every framing job ends before the writer does.
            pipeline.wait_for_framing();
            drop(pipeline.tx);
            if let Some(handle) = pipeline.join_handle.take() {
                // Best-effort join. Any I/O error from the writer thread -
                // including the deferred `sync_all` and (for uring)
                // `set_len` truncation - is silently discarded here;
                // Drop can't surface errors. Callers that care about
                // durability MUST call `flush()` so the join result is
                // routed through `?`. Reaching Drop unflushed means a panic,
                // an earlier-error `?` bail-out (the primary error
                // dominates), or a forgotten flush, which only the unit-test
                // assertion below catches.
                crate::error::discard_join(handle.join());
            }
        }
        #[cfg(test)]
        debug_assert!(
            std::thread::panicking() || finished,
            "PbfWriter dropped with unflushed output; call flush() to observe deferred errors"
        );
    }
}

impl PbfWriter<FileWriter> {
    /// Queue a passthrough blob as an input range for the output backend.
    ///
    /// On Linux, the buffered and parallel sinks try `copy_file_range` for
    /// non-direct inputs. The filesystem may implement the copy as a reflink.
    /// Where the kernel refuses the copy in a way the userspace copy may
    /// take over (no byte moved yet, and the guards in
    /// `crate::write::copy_range` hold), these sinks fall back to userspace.
    /// Off Linux, these sinks always copy in userspace and refuse a copy
    /// onto an append-mode output or a range past `i64::MAX`, which Linux
    /// would first offer to the kernel.
    ///
    /// The caller must supply an input file distinct from the output. A
    /// copy whose input has the output's device and inode (the output's own
    /// path, a hard link to it, a bind mount) is refused here, before
    /// anything is queued, on every backend: a copy within one file can read
    /// bytes it has just written. The check compares the descriptors'
    /// `fstat` identities, so an alias a filesystem reports under another
    /// identity (two overlayfs views of one backing file) can escape it and
    /// corrupt the output.
    ///
    /// `in_file` is the open input PBF and its path, shared rather than
    /// borrowed: the pipelined path queues this request into the writer
    /// thread and returns immediately, so the input has to stay open until
    /// the range copy completes. Passing a bare `RawFd` could not express
    /// that - see `OutputChunk::CopyRange` (in `crate::write::pipeline`).
    /// The path names the input when the read or splice fails. An input the
    /// crate opened `O_DIRECT` (pass 2 of `sort` and `cat --dedupe` under
    /// `--direct-io`) is not spliced: every backend reads it in aligned
    /// chunks (`crate::write::copy_range`).
    /// The buffered sink executes ranges serially on its writer thread.
    /// The parallel sink can execute independent ranges on separate offset
    /// workers. Each submitted range is still one job. The io_uring sink
    /// splits a range into reads that run asynchronously on its ring, several
    /// at once across consecutive ranges, into the registered buffers the
    /// range's output bytes are reserved in.
    /// `offset` and `len` describe the framed blob's position in the input file.
    ///
    /// An O_DIRECT output takes no range copy: this refuses one at
    /// submission, as an invalid argument; use [`write_raw`](Self::write_raw)
    /// there instead. Every library caller decides the route once, from
    /// `OutputBackend::supports_copy_range`, before any output is written,
    /// so `--direct-io` never reaches this refusal (nor the sink's own, its
    /// backstop): they are for a direct library caller, not where a flag
    /// combination is checked.
    ///
    /// This queues a whole range. Scheduling depends on the backend.
    /// Buffered cat's serial range trial lost its read/write overlap
    /// (see reference/performance/cat.md).
    pub fn write_raw_copy(
        &mut self,
        in_file: &crate::read::input::InputFile,
        offset: u64,
        len: u64,
    ) -> Result<()> {
        let _call = self.cancel.call();
        let result = self
            .check_cancel()
            .and_then(|()| self.write_raw_copy_unchecked(in_file, offset, len));
        self.poison_on_error(result)
    }

    fn write_raw_copy_unchecked(
        &mut self,
        in_file: &crate::read::input::InputFile,
        offset: u64,
        len: u64,
    ) -> Result<()> {
        if let Some(ref mut pipeline) = self.pipeline {
            let super::pipeline::RangeCopies::Supported(output) = pipeline.copies else {
                return Err(Error::invalid_argument(
                    "a range copy cannot be written into a direct I/O output; write the \
                     blob's bytes instead",
                ));
            };
            let input = super::copy_range::FileId::of(in_file.file())
                .map_err(|e| in_file.locate_at(offset, Error::from(e)))?;
            if input == output {
                return Err(Error::invalid_argument(format!(
                    "cannot copy a range of {} into this writer's output: it is the output \
                     file itself, and a copy within one file can read bytes it has just \
                     written",
                    in_file.path().display()
                )));
            }
            send_raw(
                pipeline,
                RawPayload::CopyRange {
                    in_file,
                    offset,
                    len,
                },
            )?;
            self.mark_pending();
            Ok(())
        } else {
            // Every `PbfWriter<FileWriter>` is pipelined (`FileWriter` has no
            // public constructor, and the crate never builds a synchronous
            // writer over one), so no pipeline means `flush` has already
            // joined the writer thread: a write after the end of stream,
            // refused before anything is counted.
            Err(Error::invalid_argument(WRITER_CONSUMED))
        }
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::{Compression, Executor, PbfWriter, WritePipeline};
    use crate::block_builder::OwnedBlock;
    use crate::error::{Error, ErrorKind, Result};
    use crate::write::pipeline::{SeqTotal, new_channels};
    use std::io;

    /// A disk-full failure as the writer thread would report it.
    fn storage_full(msg: &'static str) -> Error {
        Error::from(io::Error::new(io::ErrorKind::StorageFull, msg))
    }

    fn is_storage_full(err: &Error) -> bool {
        matches!(err.kind(), ErrorKind::Io(e) if e.kind() == io::ErrorKind::StorageFull)
    }

    #[test]
    fn malformed_primitive_block_is_not_written_without_an_index() {
        let mut writer = PbfWriter::new(Vec::new(), Compression::None);
        let err = writer.write_primitive_block(&[0x80]).unwrap_err();
        assert!(matches!(
            err.kind(),
            ErrorKind::WireFormat {
                msg: "truncated varint"
            }
        ));
        // An empty block is unsupported by the index, but is not malformed.
        writer.write_primitive_block(&[]).unwrap();
        writer.flush().unwrap();
    }

    #[test]
    fn malformed_primitive_block_reaches_pipeline_flush() {
        let dir = crate::path_guard::tests::scratch();
        let path = dir.path().join("malformed.pbf");
        let header = crate::write::HeaderBuilder::new().build().unwrap();
        let mut writer =
            PbfWriter::to_path(&path, Compression::None, &header, Executor::for_tests()).unwrap();
        // The worker reports on the ordered channel; enqueue may succeed.
        let queued = writer.write_primitive_block(&[0x80]);
        let flushed = writer.flush();
        let result = queued.and(flushed);
        assert!(matches!(
            result.unwrap_err().kind(),
            ErrorKind::WireFormat {
                msg: "truncated varint"
            }
        ));
    }

    /// A refused pwrite pool worker spawn fails the parallel constructor
    /// itself: the writer does not report itself started before its pool
    /// exists. Worker 1 is refused, so worker 0 was born and must be joined.
    #[cfg(pbfhogg_test_hooks)]
    #[test]
    fn a_refused_pool_worker_fails_the_parallel_constructor() {
        let dir = crate::path_guard::tests::scratch();
        let path = dir.path().join("refused.pbf");
        let header = crate::write::HeaderBuilder::new().build().unwrap();
        let invocation = crate::host::Call::detached().permit();
        invocation
            .faults()
            .scoped_spawn_refuse_at
            .store(1, std::sync::atomic::Ordering::SeqCst);
        let result = PbfWriter::to_path_parallel_in(
            &path,
            Compression::None,
            &header,
            Executor::for_tests(),
            crate::host::Diagnostics::discard(),
            crate::write::Finish::Durable,
            invocation.clone(),
        );
        assert!(
            invocation
                .faults()
                .scoped_spawn_refused
                .load(std::sync::atomic::Ordering::SeqCst),
            "the armed pool worker spawn was never reached"
        );
        let Err(err) = result else {
            panic!("a refused pool worker must fail the constructor");
        };
        assert!(matches!(err.kind(), ErrorKind::Io(_)), "{err}");
        assert!(
            err.to_string()
                .contains("spawn parallel writer pool worker 1"),
            "{err}"
        );
    }

    /// A refused writeback helper fails the buffered constructor itself: the
    /// writer does not report itself started before every thread it requires
    /// exists, so a caller may start optional ones after it.
    #[cfg(all(pbfhogg_test_hooks, target_os = "linux", target_pointer_width = "64"))]
    #[test]
    fn a_refused_writeback_helper_fails_the_buffered_constructor() {
        let dir = crate::path_guard::tests::scratch();
        let path = dir.path().join("refused.pbf");
        let header = crate::write::HeaderBuilder::new().build().unwrap();
        let invocation = crate::host::Call::detached().permit();
        invocation
            .faults()
            .scoped_spawn_refuse_at
            .store(0, std::sync::atomic::Ordering::SeqCst);
        let result = PbfWriter::to_path_in(
            &path,
            Compression::None,
            &header,
            Executor::for_tests(),
            crate::host::Diagnostics::discard(),
            crate::write::Finish::Deferred,
            invocation.clone(),
        );
        let Err(err) = result else {
            panic!("a refused writeback helper must fail the constructor");
        };
        assert!(matches!(err.kind(), ErrorKind::Io(_)), "{err}");
        assert!(
            err.to_string()
                .contains("spawn staged output writeback helper"),
            "{err}"
        );
    }

    /// A `PbfWriter` whose writer thread has already exited with `outcome`.
    ///
    /// The receiver is dropped before the writer is handed back, so the very
    /// next send fails - which is exactly the shape of a writer thread that
    /// died on ENOSPC halfway through a planet write.
    fn writer_with_dead_thread(outcome: Result<()>) -> PbfWriter<Vec<u8>> {
        let (tx, window_rx, inbox) = new_channels();
        // Drop the receiver before the thread even starts, so every send is
        // guaranteed to fail without a race to synchronise against.
        drop(inbox);
        // Never parks: it returns its stored outcome at once, and the
        // writer under test owns the handle and joins it in flush or Drop,
        // so no test release or bound is owed here.
        let handle = std::thread::spawn(move || outcome);
        let invocation = crate::host::Call::detached().permit();
        PbfWriter::from_pipeline(
            Compression::None,
            WritePipeline::new(
                tx,
                window_rx,
                handle,
                SeqTotal::new(),
                Executor::for_tests(),
                invocation.clone(),
            ),
            invocation,
        )
    }

    /// The error a producer writing to a writer with a dead thread gets: the
    /// first write may still succeed (its framing job is dispatched, and
    /// only the job finds the receiver gone); once every framing job has
    /// ended, which records the death notice before the job's permit is
    /// returned, the next write must fail without dispatching anything.
    fn first_failure(
        w: &mut PbfWriter<Vec<u8>>,
        mut write: impl FnMut(&mut PbfWriter<Vec<u8>>) -> Result<()>,
    ) -> Error {
        if let Err(e) = write(w) {
            return e;
        }
        w.pipeline
            .as_ref()
            .expect("a pipelined writer")
            .wait_for_framing();
        write(w).expect_err("the producer must notice the dead writer thread")
    }

    /// The writer thread's real error must survive, not be replaced.
    ///
    /// Every send-failure path returned a generic "writer thread
    /// terminated" error. The caller `?`-bailed, `Drop` discarded the join
    /// result, and the only description of the actual failure - a full disk,
    /// a permission problem - was thrown away. The assertions here are on the
    /// kind and message the *thread* produced, which no synthetic substitute
    /// can supply.
    #[test]
    fn a_dead_writer_thread_surfaces_its_own_error_not_a_generic_one() {
        let mut w = writer_with_dead_thread(Err(storage_full("no space left on device")));
        let err = w.write_raw(b"blob").expect_err("the send must fail");
        assert!(
            is_storage_full(&err),
            "the ENOSPC kind must reach the caller"
        );
        assert!(
            err.to_string().contains("no space left on device"),
            "the thread's own message must reach the caller, got: {err}"
        );
        let repeated = w.write_raw(b"again").expect_err("writer remains failed");
        assert!(is_storage_full(&repeated));
        assert_eq!(repeated.to_string(), err.to_string());
        for _ in 0..2 {
            let flushed = w.flush().expect_err("failure must remain sticky");
            assert!(is_storage_full(&flushed));
            assert_eq!(flushed.to_string(), err.to_string());
        }
    }

    #[test]
    fn a_failed_pipeline_flush_retains_its_original_error() {
        let mut w = writer_with_dead_thread(Err(storage_full("flush: no space left on device")));
        let first = w.flush().expect_err("thread failed");
        let second = w.flush().expect_err("failure must remain sticky");
        assert!(is_storage_full(&first));
        assert!(is_storage_full(&second));
        assert_eq!(second.to_string(), first.to_string());
    }

    /// A writer thread that exited cleanly mid-stream is still a short file.
    #[test]
    fn a_writer_thread_that_exited_clean_mid_stream_is_reported_as_incomplete() {
        let mut w = writer_with_dead_thread(Ok(()));
        let err = w.write_raw_owned(b"blob".to_vec()).expect_err("send fails");
        assert!(
            err.to_string().contains("output is incomplete"),
            "got: {err}"
        );
        crate::test_support::assert_err_kind!(
            w.flush(),
            crate::ErrorKind::Internal { msg, .. } if msg.contains("output is incomplete"),
        );
        crate::test_support::assert_err_kind!(
            w.flush(),
            crate::ErrorKind::Internal { msg, .. } if msg.contains("output is incomplete"),
        );
    }

    /// Writing after `flush` must be an error, not a panic.
    ///
    /// The `flush` doc promised "subsequent writes go through the direct
    /// (non-pipelined) path". For every pipelined constructor the file was
    /// moved into the writer thread, so `writer` is `None` and the documented
    /// recovery path hit `.expect("writer consumed by pipeline")`.
    #[test]
    fn writing_after_flush_on_a_pipelined_writer_errors_instead_of_panicking() {
        let dir = crate::path_guard::tests::scratch();
        let path = dir.path().join("post-flush.osm.pbf");
        let header = crate::write::HeaderBuilder::new().build().unwrap();
        let mut w =
            PbfWriter::to_path(&path, Compression::None, &header, Executor::for_tests()).unwrap();
        w.flush().unwrap();
        let err = w
            .write_raw(b"anything")
            .expect_err("the pipelined writer is finished; this must not panic");
        assert!(
            err.to_string().contains("no further writes are possible"),
            "got: {err}"
        );
    }

    /// A dead writer thread must stop `write_primitive_block` too, not just
    /// the `write_raw*` family.
    ///
    /// `write_primitive_block*` hands its framing to a closure spawned on the
    /// writer's `Executor` that used to end in `drop(tx.send(...))`, so a writer thread
    /// that died on ENOSPC was invisible until `flush()`. Nothing throttled
    /// the producer, because the permit pool releases on closure *completion*,
    /// not on delivery - a full disk let a whole planet-scale dataset be read,
    /// decoded and framed before anything was reported. Here the producer's
    /// next block once the first one's framing job has ended must come back
    /// with the writer thread's own error (`first_failure`).
    #[test]
    fn write_primitive_block_stops_once_the_writer_thread_is_dead() {
        let mut w = writer_with_dead_thread(Err(storage_full("no space left on device")));
        // A minimal but real PrimitiveBlock: an empty PrimitiveGroup (field 2).
        let block = [0x12u8, 0x00];
        let err = first_failure(&mut w, |w| w.write_primitive_block(&block));
        assert!(
            is_storage_full(&err),
            "the ENOSPC kind must reach the caller, not a generic substitute"
        );
        assert!(
            err.to_string().contains("no space left on device"),
            "the thread's own message must reach the caller, got: {err}"
        );
        crate::test_support::assert_err_kind!(
            w.flush(),
            crate::ErrorKind::Io(e) if e.kind() == std::io::ErrorKind::StorageFull,
        );
        crate::test_support::assert_err_kind!(
            w.flush(),
            crate::ErrorKind::Io(e) if e.kind() == std::io::ErrorKind::StorageFull,
        );
    }

    /// The sync (non-pipelined) path must refuse an oversize blob body too.
    ///
    /// The `MAX_BLOB_DATASIZE` guard first landed in `frame_blob_into`, which
    /// covers every pipelined constructor plus `frame_blob` - but
    /// `write_framed_blob` then carried its own copy of the framing for the
    /// `PbfWriter::new` sync path, so a sync-mode writer kept emitting a body
    /// the crate's own reader refuses ("blob header declares datasize too
    /// big"), with exit zero. Both paths now share `frame_in_scratch`; this
    /// pins the sync end of that, for the header blob it writes first: the
    /// refusal names the OSMHeader part, which no element cap shrinks.
    #[test]
    fn the_sync_path_refuses_an_oversize_blob_body() {
        let cap = usize::try_from(crate::read::blob_wire::MAX_BLOB_DATASIZE).unwrap();
        // Incompressible only in the sense that Compression::None keeps the
        // body length; content is irrelevant to the size guard.
        let body = vec![0x5Au8; cap + 1];
        let mut w = PbfWriter::new(Vec::new(), Compression::None);
        let err = w
            .write_header(&body)
            .expect_err("a blob body past the datasize cap must not be written by the sync path");
        assert!(
            matches!(
                err.kind(),
                ErrorKind::BlobTooLarge {
                    part: crate::OversizePart::OsmHeaderPayload,
                    ..
                }
            ),
            "the sync path must refuse the header blob as one, got: {err}"
        );
        w.flush().unwrap();
    }

    /// A queued `CopyRange` must survive the caller dropping its input handle.
    ///
    /// `write_raw_copy` used to take a bare `RawFd`, queued into the writer
    /// thread with no lifetime tie to the `File` that owned it. The caller
    /// closing the input before `flush()` - or simply letting the fd number be
    /// recycled by an unrelated `open` - meant the splice read whatever now
    /// sat at that descriptor: no error, wrong bytes, on the one path whose
    /// entire purpose is byte-exact passthrough.
    ///
    /// The decoy below is what turns that from a race into a certainty: Linux
    /// hands out the lowest free descriptor, so if dropping the handle really
    /// closed the input, the decoy takes its number and the splice copies the
    /// decoy's bytes.
    #[test]
    fn a_queued_copy_range_outlives_the_callers_handle() {
        use std::sync::Arc;

        let dir = crate::path_guard::tests::scratch();
        let input_path = dir.path().join("input.bin");
        let decoy_path = dir.path().join("decoy.bin");
        let out_path = dir.path().join("out.osm.pbf");

        let payload: Vec<u8> = (0..8192u32)
            .map(|i| u8::try_from(i % 251).unwrap())
            .collect();
        let decoy = vec![0xEEu8; payload.len()];
        std::fs::write(&input_path, &payload).unwrap();
        std::fs::write(&decoy_path, &decoy).unwrap();

        let header = crate::write::HeaderBuilder::new().build().unwrap();
        let mut w =
            PbfWriter::to_path(&out_path, Compression::None, &header, Executor::for_tests())
                .unwrap();

        let input = crate::read::input::InputFile::buffered_for_tests(
            Arc::new(std::fs::File::open(&input_path).unwrap()),
            Arc::from(input_path.as_path()),
        );
        w.write_raw_copy(&input, 0, payload.len() as u64).unwrap();

        // The caller is done with its handle. The writer thread has not
        // necessarily run the splice yet.
        drop(input);
        // Claim the descriptor the input would have vacated.
        let _decoy_handle = std::fs::File::open(&decoy_path).unwrap();

        w.flush().unwrap();

        let out = std::fs::read(&out_path).unwrap();
        assert!(
            out.ends_with(&payload),
            "the splice must copy the input the caller named, not whatever \
             later took its descriptor number"
        );
    }

    type OpenWriter = fn(
        &std::path::Path,
        Compression,
        &[u8],
        Executor,
    ) -> Result<PbfWriter<crate::write::file_writer::FileWriter>>;

    /// The backends that take range copies, each with the platform labels
    /// whose refusal skips it.
    fn copying_backends() -> Vec<(&'static str, OpenWriter, &'static [&'static str])> {
        #[cfg_attr(not(feature = "linux-io-uring"), allow(unused_mut))]
        let mut backends: Vec<(&'static str, OpenWriter, &'static [&'static str])> = vec![
            ("buffered", PbfWriter::to_path, &[]),
            ("parallel", PbfWriter::to_path_parallel, &[]),
        ];
        #[cfg(feature = "linux-io-uring")]
        backends.push((
            "io_uring",
            PbfWriter::to_path_uring,
            &["io-uring", "direct-io"],
        ));
        backends
    }

    /// A range copy whose input is the writer's own output is refused
    /// before anything is queued, on every backend that takes copies,
    /// whether the input names the output by its path, by a hard link, or
    /// by a descriptor whose path now names another file: the identity is
    /// the descriptor's. The writer still flushes.
    #[test]
    fn a_copy_from_the_output_itself_is_refused_before_queueing() {
        use std::sync::Arc;

        let header = crate::write::HeaderBuilder::new().build().unwrap();
        for (backend, open, refusals) in copying_backends() {
            for how in ["path", "hard link", "rebound path"] {
                let dir = crate::path_guard::tests::scratch();
                let out_path = dir.path().join("out.osm.pbf");
                let mut w = match open(&out_path, Compression::None, &header, Executor::for_tests())
                {
                    Ok(w) => w,
                    #[cfg(feature = "linux-io-uring")]
                    Err(e)
                        if crate::test_support::refused(
                            crate::test_support::Backend::IoUring,
                            &e,
                            refusals,
                        ) =>
                    {
                        crate::test_support::skip(format!("{backend}: {e}"));
                        break;
                    }
                    Err(e) => panic!("{backend}: {e}"),
                };
                let named = match how {
                    "hard link" => {
                        let link = dir.path().join("link.osm.pbf");
                        std::fs::hard_link(&out_path, &link).unwrap();
                        link
                    }
                    _ => out_path.clone(),
                };
                let file = std::fs::File::open(&named).unwrap();
                if how == "rebound path" {
                    std::fs::rename(&out_path, dir.path().join("moved.osm.pbf")).unwrap();
                    std::fs::write(&out_path, b"another file").unwrap();
                }
                let input = crate::read::input::InputFile::buffered_for_tests(
                    Arc::new(file),
                    Arc::from(named.as_path()),
                );
                let err = w.write_raw_copy(&input, 0, 16).unwrap_err();
                assert!(
                    matches!(err.kind(), crate::ErrorKind::InvalidArgument { .. }),
                    "{backend}, {how}: {err:?}"
                );
                assert!(err.to_string().contains("output file itself"), "{err}");
                w.flush().unwrap();
            }
            // Read only where a backend can be refused (io_uring).
            #[cfg(not(feature = "linux-io-uring"))]
            let _: &[&str] = refusals;
        }
    }

    /// An O_DIRECT output takes no range copy: it is refused at submission,
    /// not queued for the sink to refuse later.
    #[cfg(feature = "linux-direct-io")]
    #[test]
    fn a_direct_output_refuses_a_copy_at_submission() {
        use std::sync::Arc;

        let dir = crate::path_guard::tests::scratch();
        let input_path = dir.path().join("input.bin");
        std::fs::write(&input_path, [7u8; 64]).unwrap();
        let header = crate::write::HeaderBuilder::new().build().unwrap();
        let mut w = match PbfWriter::to_path_direct(
            &dir.path().join("out.osm.pbf"),
            Compression::None,
            &header,
            Executor::for_tests(),
        ) {
            Ok(w) => w,
            Err(e) if crate::test_support::is_direct_io_refusal(&e) => {
                crate::test_support::skip(format!("direct output: {e}"));
                return;
            }
            Err(e) => panic!("{e}"),
        };
        let input = crate::read::input::InputFile::buffered_for_tests(
            Arc::new(std::fs::File::open(&input_path).unwrap()),
            Arc::from(input_path.as_path()),
        );
        let err = w.write_raw_copy(&input, 0, 16).unwrap_err();
        assert!(
            matches!(err.kind(), crate::ErrorKind::InvalidArgument { .. }),
            "{err:?}"
        );
        assert!(err.to_string().contains("direct I/O output"), "{err}");
        w.flush().unwrap();
    }

    /// End-of-stream finalization must still `fsync`.
    ///
    /// `FileWriter::flush` stopped meaning `fsync` this round, and
    /// the sink's finalization (now `FileOutputSink::finish`) was changed to
    /// call the new `sync()` instead so
    /// that a completed write is still durable. Only the first half of that
    /// pair had a test: `flush_pushes_bytes_onward_without_fsyncing` pins
    /// `FileWriter`'s new behaviour, and nothing at all pinned the sink that
    /// has to ask for the durability the writer stopped providing. Revert
    /// `FileOutputSink::finish` to `self.writer.flush()` and every pipelined
    /// write silently loses its fsync with a green suite - which is precisely
    /// the "tested the producer, forgot the consumer" shape.
    ///
    /// Counted on the writer's own invocation, so exactly one fsync is
    /// required. `to_path_sync`'s synchronous finalizer is held to the same.
    #[test]
    fn end_of_stream_finalization_still_fsyncs() {
        use std::sync::atomic::Ordering::Relaxed;

        let dir = crate::path_guard::tests::scratch();
        let header = crate::write::HeaderBuilder::new().build().unwrap();

        let path = dir.path().join("durable.osm.pbf");
        let mut w =
            PbfWriter::to_path(&path, Compression::None, &header, Executor::for_tests()).unwrap();
        w.write_primitive_block(&[0x12u8, 0x00]).unwrap();
        w.flush().unwrap();
        assert_eq!(
            w.invocation()
                .call()
                .unwrap()
                .metrics()
                .writer
                .sync_all_calls
                .load(Relaxed),
            1,
            "a completed pipelined write must fsync its output exactly once; \
             FileOutputSink::finish has to call FileWriter::sync, not \
             FileWriter::flush"
        );

        let path = dir.path().join("durable-sync.osm.pbf");
        let mut w = PbfWriter::to_path_sync(&path, Compression::None).unwrap();
        w.write_header(&header).unwrap();
        w.write_primitive_block(&[0x12u8, 0x00]).unwrap();
        w.flush().unwrap();
        assert_eq!(
            w.invocation()
                .call()
                .unwrap()
                .metrics()
                .writer
                .sync_all_calls
                .load(Relaxed),
            1,
            "a completed synchronous path write must fsync its output exactly once"
        );
    }

    /// An owned block with a fixed node index and no tagdata or WayMembers.
    fn owned_block(bytes: &[u8]) -> OwnedBlock {
        OwnedBlock {
            bytes: bytes.to_vec(),
            index: crate::blob_meta::BlobIndex {
                kind: crate::ElementKind::Node,
                min_id: 0,
                max_id: 0,
                count: 0,
                bbox: None,
            },
            tagdata: None,
            way_members: None,
        }
    }

    /// The same gap, on the owned-bytes and no-indexdata siblings.
    ///
    /// The three `write_primitive_block*` methods share one dispatch, but
    /// each resolves its header fields differently (scan, given, none), and
    /// these three methods once carried a copy of the dispatch each, where a
    /// fix to one missed the others. Every entry point stays tested so a
    /// future split cannot regress one of them silently.
    #[test]
    fn every_primitive_block_variant_stops_once_the_writer_thread_is_dead() {
        let block = [0x12u8, 0x00];

        let mut w =
            writer_with_dead_thread(Err(storage_full("owned variant: no space left on device")));
        let err = first_failure(&mut w, |w| {
            w.write_primitive_block_owned(owned_block(&block))
        });
        assert!(
            err.to_string().contains("owned variant"),
            "write_primitive_block_owned must surface the writer thread's error"
        );
        crate::test_support::assert_err_kind!(
            w.flush(),
            crate::ErrorKind::Io(e) if e.kind() == std::io::ErrorKind::StorageFull,
        );
        crate::test_support::assert_err_kind!(
            w.flush(),
            crate::ErrorKind::Io(e) if e.kind() == std::io::ErrorKind::StorageFull,
        );

        let mut w = writer_with_dead_thread(Err(storage_full(
            "no-indexdata variant: no space left on device",
        )));
        let err = first_failure(&mut w, |w| w.write_primitive_block_no_indexdata(&block));
        assert!(
            err.to_string().contains("no-indexdata variant"),
            "write_primitive_block_no_indexdata must surface the writer thread's error"
        );
        crate::test_support::assert_err_kind!(
            w.flush(),
            crate::ErrorKind::Io(e) if e.kind() == std::io::ErrorKind::StorageFull,
        );
        crate::test_support::assert_err_kind!(
            w.flush(),
            crate::ErrorKind::Io(e) if e.kind() == std::io::ErrorKind::StorageFull,
        );
    }

    /// Cover the other framing entry points and the raw-send permit path on
    /// the same sole worker, both with flush and during panic cleanup.
    #[test]
    fn every_framing_variant_and_raw_send_completes_on_one_worker() {
        let pool = std::sync::Arc::new(
            rayon::ThreadPoolBuilder::new()
                .num_threads(1)
                .build()
                .unwrap(),
        );
        let dir = crate::path_guard::tests::scratch();
        let header = crate::write::HeaderBuilder::new().build().unwrap();
        let block = [0x12u8, 0x00];
        let raw = super::frame_blob(
            "OSMData",
            &block,
            &Compression::None,
            None,
            &super::WriterMetrics::new(),
        )
        .unwrap();
        for owned in [false, true] {
            for flush in [false, true] {
                let path = dir.path().join(format!("owned-{owned}-flush-{flush}.pbf"));
                let completion = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                    pool.install(|| {
                        let mut writer = PbfWriter::to_path(
                            &path,
                            Compression::None,
                            &header,
                            Executor::Pool(std::sync::Arc::clone(&pool)),
                        )
                        .unwrap();
                        for _ in 0..200 {
                            if owned {
                                writer.write_primitive_block_owned(owned_block(&block))
                            } else {
                                writer.write_primitive_block_no_indexdata(&block)
                            }
                            .unwrap();
                        }
                        writer.write_raw(&raw).unwrap();
                        writer.write_raw_owned(raw.clone()).unwrap();
                        writer.write_raw_chunks(vec![raw.clone()]).unwrap();
                        if flush {
                            writer.flush().unwrap();
                        } else {
                            panic!("exercise PbfWriter cleanup during unwind");
                        }
                    });
                }));
                // Only the test's own panic may unwind, and only when asked.
                let unwound = completion
                    .err()
                    .map(|payload| crate::test_support::panic_text(&*payload));
                let expected =
                    (!flush).then(|| Some("exercise PbfWriter cleanup during unwind".to_owned()));
                assert_eq!(unwound, expected);
                let blobs = crate::BlobReader::from_path(&path)
                    .unwrap()
                    .map(|blob| blob.unwrap())
                    .filter(|blob| blob.get_type() == crate::BlobType::OsmData)
                    .count();
                assert_eq!(blobs, 203, "owned={owned}, flush={flush}");
            }
        }
    }

    /// `writer_bytes_written` equals the output's size, header and raw
    /// writes included, on the synchronous, buffered and `pwrite` pool
    /// writers.
    ///
    /// The synchronous writer used to count only framed blobs (the header
    /// among them) and skip its raw paths, and the pipelined backends skipped
    /// the header, so the counter meant a different subset per backend.
    ///
    /// Each writer counts into its own invocation, so the count is exact and
    /// both an undercount and a double count fail. `CopyRange`, `O_DIRECT`
    /// and io_uring are not exercised.
    #[test]
    fn bytes_written_counts_exactly_the_output() {
        use std::sync::atomic::Ordering::Relaxed;

        fn counted<W: std::io::Write>(writer: &PbfWriter<W>) -> u64 {
            writer
                .cancel_token()
                .metrics()
                .writer
                .bytes_written
                .load(Relaxed)
        }

        fn fill<W: std::io::Write>(writer: &mut PbfWriter<W>, block: &[u8], raw: &[u8]) {
            writer.write_primitive_block(block).unwrap();
            writer.write_raw(raw).unwrap();
            writer.write_raw_owned(raw.to_vec()).unwrap();
            writer
                .write_raw_chunks(vec![raw.to_vec(), raw.to_vec()])
                .unwrap();
            writer.flush().unwrap();
        }

        let dir = crate::path_guard::tests::scratch();
        let header = crate::write::HeaderBuilder::new().build().unwrap();
        let block = [0x12u8, 0x00];
        let raw = super::frame_blob(
            "OSMData",
            &block,
            &Compression::None,
            None,
            &super::WriterMetrics::new(),
        )
        .unwrap();
        for backend in ["sync", "buffered", "parallel"] {
            let path = dir.path().join(format!("{backend}.pbf"));
            let counted = match backend {
                "sync" => {
                    let mut w = PbfWriter::to_path_sync(&path, Compression::None).unwrap();
                    w.write_header(&header).unwrap();
                    fill(&mut w, &block, &raw);
                    counted(&w)
                }
                "buffered" => {
                    let mut w = PbfWriter::to_path(
                        &path,
                        Compression::None,
                        &header,
                        Executor::for_tests(),
                    )
                    .unwrap();
                    fill(&mut w, &block, &raw);
                    counted(&w)
                }
                _ => {
                    let mut w = PbfWriter::to_path_parallel(
                        &path,
                        Compression::None,
                        &header,
                        Executor::for_tests(),
                    )
                    .unwrap();
                    fill(&mut w, &block, &raw);
                    counted(&w)
                }
            };
            let size = std::fs::metadata(&path).unwrap().len();
            assert_eq!(
                counted, size,
                "{backend}: writer_bytes_written moved {counted} for a {size}-byte output"
            );
        }
    }
}
