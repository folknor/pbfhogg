//! Write PBF files.
//!
//! A PBF file is a header and then blocks of elements, each compressed on its
//! own:
//!
//! 1. [`HeaderBuilder`] makes the header.
//! 2. [`BlockBuilder`] collects nodes, ways or relations, one kind per block,
//!    until the block is full.
//! 3. [`PbfWriter`] compresses the blocks and writes them, in the order they
//!    were given.
//!
//! [`flush`](PbfWriter::flush) ends the file and reports what went wrong. A
//! writer that is dropped without it can lose an error.
//!
//! | To write | Use |
//! |---|---|
//! | a file, compressing on several threads | [`PbfWriter::to_path`], or [`PbfWriter::to_path_with`] under a [`Host`](crate::host::Host) |
//! | a file, on the calling thread only | [`PbfWriter::to_path_sync`] |
//! | to memory, a socket or any other [`Write`](std::io::Write) | [`PbfWriter::new`] |
//! | a file that appears only once it is complete | [`Output::pbf_writer`](crate::BoundOutput::pbf_writer) of a bound [`Output`](crate::Output) |
//!
//! With the feature `linux-direct-io` there are writers that bypass the page
//! cache, and with `linux-io-uring` one that writes through io_uring.
//!
//! How the blocks are compressed is a [`Compression`](crate::Compression).
//!
//! # Example
//!
//! ```
//! use pbfhogg::Compression;
//! use pbfhogg::write::{BlockBuilder, HeaderBuilder, PbfWriter};
//!
//! let mut writer = PbfWriter::new(Vec::new(), Compression::default());
//! writer.write_header(&HeaderBuilder::new().sorted().build()?)?;
//!
//! let mut block = BlockBuilder::new();
//! for id in 1..=20_000 {
//!     if !block.can_add_node()
//!         && let Some(bytes) = block.take()?
//!     {
//!         writer.write_primitive_block(bytes)?;
//!     }
//!     block.add_node(id, 556_761_000, 125_683_000, [("name", "Copenhagen")], None);
//! }
//! if let Some(bytes) = block.take()? {
//!     writer.write_primitive_block(bytes)?;
//! }
//! writer.flush()?;
//! let file: Vec<u8> = writer.into_inner()?;
//! # assert!(!file.is_empty());
//! # Ok::<(), pbfhogg::Error>(())
//! ```

// # Four backends, deliberately not unified
//
// `FileWriter` (buffered), `DirectWriter` (`O_DIRECT`), `UringState`
// (`io_uring`) and `parallel_writer`'s `pwrite` pool sit behind the
// `OutputSink` boundary as four separate implementations. That is a
// decision, not drift - see `decisions/0014-output-backends-stay-separate.md`
// for why, including the correction that only two of the four ever
// duplicated the page-alignment logic that unification proposals cite.
//
// What the backends must share, they share by name rather than by
// inheritance: the `SeqTotal` / `check_stream_complete` end-of-stream
// handshake, the `PermitGuard` write-ahead discipline, the
// `WriterMetrics::sync_recorded` / `record_recv_wait` funnels, and the
// `flush`-versus-`sync` split. Each of those is enforced or asserted
// somewhere concrete; changing one is the trigger to re-read the ADR.
//
// The pipelined backends also share one receive loop,
// `pipeline::deliver_in_order`: receive, reorder, time and count each
// handoff, prove the stream complete. It touches no bytes, so it is not the
// unified buffering core the ADR rejects; each backend is an `OutputSink`
// for its byte path and finalizes on its own after the loop returns.

#[cfg_attr(not(feature = "commands"), allow(dead_code))]
pub(crate) mod block_builder;
pub(crate) mod compression;
mod copy_range;
#[cfg(feature = "linux-direct-io")]
pub(crate) mod direct_writer;
#[cfg_attr(not(feature = "commands"), allow(dead_code))]
mod encode;
pub(crate) mod file_writer;
#[cfg_attr(not(feature = "commands"), allow(dead_code))]
mod framing;
#[cfg(all(
    test,
    any(feature = "changes", feature = "subset", feature = "transform")
))]
pub(crate) use framing::encode_blob_header_into;
#[cfg(any(feature = "changes", feature = "subset", feature = "transform"))]
pub(crate) use framing::{check_data_frame, encoded_body_len, worst_case_body_len};
pub(crate) mod header_builder;
#[cfg(feature = "changes")]
pub(crate) mod parallel_gzip;
pub(crate) mod parallel_writer;
mod pipeline;
#[cfg(all(feature = "linux-direct-io", feature = "transform"))]
pub(crate) use pipeline::RawSegments;
mod pool_failure;
mod range_writeback;
#[cfg_attr(not(feature = "commands"), allow(dead_code))]
mod string_table;

pub(crate) mod metrics;

/// The writers' half of [`Host::report_degradations`](crate::host::Host::report_degradations):
///
/// - a warning when output blobs lost their optional tag skip-index
///   (`tagdata`) because their headers exceeded the size limit;
/// - a note when the kernel refused `copy_file_range` for passthrough ranges
///   and they were routed to the userspace copy, naming the first refusal.
///   The note says only that the userspace copy was selected, not that it
///   finished: the count is taken when a range is routed, and this runs on
///   failure too.
///
/// The counts are the invocation totals behind the
/// `writer_tagdata_dropped_oversize` and `writer_copy_range_fallback_*`
/// counters.
pub(crate) fn report_degradations(host: &crate::host::Entered<'_>) {
    use std::sync::atomic::Ordering::Relaxed;
    let diagnostics = &host.diagnostics;
    let m = &host.invocation.metrics().writer;
    let dropped = m.tagdata_dropped_oversize.load(Relaxed);
    if dropped != 0 {
        crate::host::diag_once!(
            diagnostics,
            &host.invocation,
            Warning,
            "writer.tagdata_dropped_oversize",
            "{dropped} output blobs lost their tag skip-index because their headers exceeded the size limit; tag filtering may decode more blobs"
        );
    }
    // Only a kernel refusal on Linux moves these counters.
    let ranges = m.copy_range_fallback_ranges.load(Relaxed);
    if ranges != 0 {
        let bytes = m.copy_range_fallback_bytes.load(Relaxed);
        let errno = m.copy_range_fallback_errno.load(Relaxed);
        let name = copy_range::refusal_name(errno).unwrap_or("errno");
        let first = std::io::Error::from_raw_os_error(errno);
        crate::host::diag_once!(
            diagnostics,
            &host.invocation,
            Note,
            "writer.copy_range_fallback",
            "the kernel refused copy_file_range for {ranges} passthrough ranges ({bytes} bytes requested), so they were routed to the userspace copy, which moves every byte through this process; first refusal: {name}, {first}"
        );
    }
}
pub(crate) mod options;
#[cfg(feature = "linux-io-uring")]
pub(crate) mod uring_writer;
#[cfg_attr(not(feature = "commands"), allow(dead_code))]
pub(crate) mod writer;

pub(crate) use options::OutputBackend;

pub use crate::tunables::DEFAULT_ELEMENT_CAP;
pub use block_builder::{BlockBuilder, MemberData, Metadata, PartialMetadata};
#[cfg(feature = "linux-direct-io")]
pub use direct_writer::DirectWriter;
pub use file_writer::FileWriter;
pub use header_builder::HeaderBuilder;
pub use writer::PbfWriter;

/// What a pipelined writer does at end of stream beyond finishing the file
/// (draining, tail padding, truncation to the logical size).
///
/// Only the `fsync` differs. A writer driven by an [`Output`](crate::Output)
/// is `Deferred`: the output's publication syncs the staged file, after every
/// in-process timer has stopped, through the same
/// [`WriterMetrics::sync_recorded`](metrics::WriterMetrics::sync_recorded)
/// funnel. The public path constructors (`PbfWriter::to_path` and friends)
/// stay `Durable`, because a library caller that owns the path has no
/// publication to do it for them.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Finish {
    /// `fsync` as the last step of end of stream.
    Durable,
    /// Leave the `fsync` to the owner of the file.
    Deferred,
}

/// Create (or truncate) the file a buffered or `pwrite` backend writes: an
/// [`Output`](crate::Output)'s staging path, or the path a library caller
/// handed a public path constructor. The backends' one plain create; the
/// `O_DIRECT` and `io_uring` backends create through
/// `crate::direct_io::create_for_write`, which also returns the alignment
/// their writes keep. Each caller names the path in its error.
#[allow(clippy::disallowed_methods)]
pub(crate) fn create_backend_file(path: &std::path::Path) -> std::io::Result<std::fs::File> {
    std::fs::File::create(path)
}

/// Shared buffered and aligned I/O transfer size; owned by `tunables`
/// (which also asserts it is a multiple of the direct I/O alignment floor).
pub(crate) use crate::tunables::IO_BUF_BYTES;

#[cfg(test)]
mod io_buffer_contract;
