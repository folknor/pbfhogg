//! The read path: blobs, blocks and elements. Private to the crate, whose root
//! re-exports what is public.

#[cfg_attr(not(feature = "commands"), allow(dead_code))]
pub(crate) mod blob;
pub(crate) mod blob_wire;
#[cfg_attr(not(feature = "commands"), allow(dead_code))]
pub(crate) mod block;
#[cfg_attr(not(feature = "commands"), allow(dead_code))]
pub(crate) mod body_advice;
#[cfg_attr(not(feature = "commands"), allow(dead_code))]
pub(crate) mod claims;
#[cfg(any(feature = "subset", test))]
pub(crate) mod columnar;
#[cfg_attr(not(feature = "commands"), allow(dead_code))]
pub(crate) mod decompress;
#[cfg_attr(not(feature = "commands"), allow(dead_code))]
pub(crate) mod dense;
#[cfg(any(feature = "subset", feature = "inspect", test))]
#[cfg_attr(not(feature = "commands"), allow(dead_code))]
pub(crate) mod dense_coords;
#[cfg(feature = "linux-direct-io")]
#[cfg_attr(not(feature = "commands"), allow(dead_code))]
pub(crate) mod direct_extents;
#[cfg(feature = "linux-direct-io")]
pub(crate) mod direct_positional;
#[cfg_attr(not(feature = "commands"), allow(dead_code))]
pub(crate) mod elements;
#[cfg_attr(not(feature = "commands"), allow(dead_code))]
pub(crate) mod file_reader;
#[cfg_attr(not(feature = "commands"), allow(dead_code))]
pub(crate) mod frame;
#[cfg_attr(not(feature = "commands"), allow(dead_code))]
pub(crate) mod frame_pool;
pub(crate) mod frontier;
pub(crate) mod header_density;
#[cfg_attr(not(feature = "commands"), allow(dead_code))]
pub(crate) mod header_walker;
#[cfg_attr(not(feature = "commands"), allow(dead_code))]
pub(crate) mod input;
#[cfg_attr(not(feature = "commands"), allow(dead_code))]
pub(crate) mod parse_scratch;
pub(crate) mod pipeline;
#[cfg_attr(not(feature = "commands"), allow(dead_code))]
pub(crate) mod pipeline_metrics;
#[cfg_attr(not(feature = "commands"), allow(dead_code))]
pub(crate) mod positional;
pub(crate) mod positional_source;
#[cfg_attr(not(feature = "commands"), allow(dead_code))]
pub(crate) mod probe;
#[cfg(any(
    feature = "changes",
    feature = "subset",
    feature = "inspect",
    feature = "geocode-builder",
    test
))]
#[cfg_attr(not(feature = "commands"), allow(dead_code))]
pub(crate) mod project_ids;
#[cfg(any(feature = "subset", feature = "inspect", test))]
#[cfg_attr(not(feature = "commands"), allow(dead_code))]
pub(crate) mod project_spans;
#[cfg_attr(not(feature = "commands"), allow(dead_code))]
pub(crate) mod read_buf;
#[cfg_attr(not(feature = "commands"), allow(dead_code))]
pub(crate) mod reader;
#[cfg(any(feature = "subset", test))]
pub(crate) mod region_grid;
#[cfg_attr(not(feature = "commands"), allow(dead_code))]
pub(crate) mod stream_ahead;
#[cfg_attr(not(feature = "commands"), allow(dead_code))]
pub(crate) mod wire;
pub(crate) mod wire_schema;
// Hand-encoded block bytes and the mutation sweep for the projection tests.
#[cfg(test)]
pub(crate) mod wire_fixtures;

/// The readers' half of
/// [`Invocation::emit_counters`](crate::host::Invocation::emit_counters): the
/// `pipeline_decompress_pool_*`, `pipeline_read_buf_*` and `direct_io_*_opens`
/// counters, and the final `fadvise_willneed_wait_ns` total. The direct-open
/// pair counts writes too, and the advice total includes the writers' range
/// copies, which publish no total of their own, and is emitted as 0 by a run
/// that advised nothing; they are emitted here because every run gets here.
///
/// The totals cover every decompression pool and every worker read buffer of
/// the invocation (classify workers, command-specific readers, altw
/// passthrough), not only the pipelined reader, which is why no per-pipeline
/// path emits them.
pub(crate) fn emit_counters(call: &crate::host::Recorder) {
    let metrics = call.metrics();
    pipeline_metrics::emit_decompress_pool_counters(&metrics.decompress, call);
    crate::direct_io::emit_direct_io_counters(&metrics.direct_io, call);
    metrics.fadvise.emit_willneed(call);
}
