pub mod blob;
pub(crate) mod blob_wire;
pub mod block;
pub(crate) mod body_advice;
pub(crate) mod claims;
#[cfg(any(feature = "subset", test))]
pub(crate) mod columnar;
pub(crate) mod decompress;
pub mod dense;
#[cfg(any(feature = "subset", feature = "inspect", test))]
pub(crate) mod dense_coords;
#[cfg(feature = "linux-direct-io")]
pub(crate) mod direct_extents;
#[cfg(feature = "linux-direct-io")]
pub(crate) mod direct_positional;
pub mod elements;
pub mod file_reader;
pub(crate) mod frame;
pub(crate) mod frame_pool;
pub(crate) mod frontier;
pub(crate) mod header_density;
pub(crate) mod header_walker;
pub mod input;
pub(crate) mod parse_scratch;
pub(crate) mod pipeline;
pub(crate) mod pipeline_metrics;
pub(crate) mod positional;
pub(crate) mod positional_source;
pub(crate) mod probe;
#[cfg(any(
    feature = "changes",
    feature = "subset",
    feature = "inspect",
    feature = "geocode-builder",
    test
))]
pub(crate) mod project_ids;
#[cfg(any(feature = "subset", feature = "inspect", test))]
pub(crate) mod project_spans;
pub(crate) mod read_buf;
pub mod reader;
#[cfg(any(feature = "subset", test))]
pub(crate) mod region_grid;
pub(crate) mod stream_ahead;
pub(crate) mod wire;
pub(crate) mod wire_schema;
// Hand-encoded block bytes and the mutation sweep for the projection tests.
#[cfg(test)]
pub(crate) mod wire_fixtures;

/// Emit `invocation`'s `pipeline_decompress_pool_*`,
/// `pipeline_read_buf_*` and `direct_io_*_opens` sidecar counters, and the
/// final `fadvise_willneed_wait_ns` total, at most once per invocation (the
/// direct-open pair counts writes too, and the advice total includes the
/// writers' range copies, which publish no total of their own, and is
/// emitted as 0 by a command that advised nothing; they are emitted here
/// because this is the one end-of-invocation emitter every command reaches).
///
/// The read-side twin of [`crate::write::emit_writer_counters`]: call it once,
/// on the way out, after every thread of the invocation has joined - the CLI
/// does so on its single exit path, success or failure. The totals cover
/// every decompression pool and every worker read buffer of the invocation
/// (classify workers, command-specific readers, altw passthrough), not only
/// the pipelined reader, which is why no per-pipeline path emits them. Counter names and
/// FIFO framing are unchanged. Inert without a sink on the invocation, and
/// under a sealed one.
pub fn emit_read_counters(invocation: &crate::host::Invocation) {
    use std::sync::atomic::Ordering::Relaxed;
    let Ok(call) = invocation.call() else {
        return;
    };
    let metrics = call.metrics();
    if metrics.read_emitted.swap(true, Relaxed) {
        return;
    }
    pipeline_metrics::emit_decompress_pool_counters(&metrics.decompress, &call);
    crate::direct_io::emit_direct_io_counters(&metrics.direct_io, &call);
    metrics.fadvise.emit_willneed(&call);
}
