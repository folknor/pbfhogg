//! Blob schedule scan: read all OsmData blob headers once, partition by
//! element kind, and extract indexdata min/max IDs + element counts.

use std::path::Path;

use super::super::Result;
use crate::read::input::PinnedInput;

/// Per-blob task for the parallel pass pool; a task's index in its per-kind
/// schedule is its sequence number for the ordered writer. `data_offset` /
/// `data_size` address the compressed blob body for pread. `element_count`
/// comes from the indexdata `BlobIndex.count`. For node and way blobs it
/// lets the caller precompute base new_ids without racing decode, and each
/// such blob verifies it after decode. A relation blob's count takes no part
/// in numbering or output (relations are numbered by observed rank, and the
/// rewritten blob is indexed by its decoded count), so it is not compared.
// Deliberately schedule payloads without tagdata header lengths or key lists.
// Renumber is terminal; carrying those adds per-blob work and changes output.
pub(super) struct BlobTask {
    /// File-wide ordinal of the blob, counted by the header walker (not the
    /// position in this per-kind schedule). Provenance for error locations.
    pub(super) blob_index: u64,
    /// Start of the blob's on-disk frame (its 4-byte length prefix).
    pub(super) frame_offset: u64,
    pub(super) data_offset: u64,
    pub(super) data_size: usize,
    pub(super) element_count: u64,
    /// Source blob's spatial bbox (node blobs only).
    pub(super) bbox: Option<crate::blob_meta::BlobBbox>,
}

impl BlobTask {
    /// Stamp `error` with this blob's true position in `source`. Workers
    /// capture `source` once, so no per-blob reference counting is needed.
    pub(super) fn locate(
        &self,
        source: &std::sync::Arc<Path>,
        error: crate::Error,
    ) -> crate::Error {
        error.locate(crate::error::Location::new(
            Some(source),
            Some(self.blob_index),
            Some(crate::ByteOffset(self.frame_offset)),
        ))
    }
}

/// What the walk found once it reached the end of the file: the way and
/// relation schedules, the node blobs it published and their claimed
/// element total, and the node range verdict, which the caller applies
/// after a clean walk and before pass 1's own result.
pub(super) struct Discovered {
    pub(super) ways: Vec<BlobTask>,
    pub(super) relations: Vec<BlobTask>,
    pub(super) node_total: u64,
    /// `Err` once a node blob's last new ID would run past the 64-bit
    /// range; node blobs from that one on were not published.
    pub(super) node_range: Result<()>,
}

/// One node blob for pass 1, with its base new ID.
pub(super) struct NodeTask {
    pub(super) task: BlobTask,
    pub(super) base: i64,
}

/// Header-only scan of every blob, run as a discovery producer
/// (`scan::classify::stream_discovery`): each node blob is published to
/// pass 1 with its base new ID as soon as it is found, and the way and
/// relation schedules are kept for the stages after it.
///
/// Requires indexed PBFs: every data blob is routed by its indexdata kind,
/// and a node or way blob's element count is read from `BlobIndex.count`,
/// which is required to precompute its `base_new_id` without a full decode
/// pass. If a data blob is missing
/// indexdata, we error out. Use an indexed dataset from
/// `brokkr run datasets download REGION`;
/// `brokkr bench copy-pbf` measures indexing into iteration scratch and does
/// not retain a reusable indexed file.
///
/// The walk runs to the end of the file whatever pass 1 does, so its framing
/// refusals and the node range check cover the whole file, as they did when
/// the walk completed before pass 1 started. Renumber requires a sorted
/// input, so the node blobs normally form one prefix: the partial batch is
/// flushed at the first way or relation, so pass 1 is not kept waiting on
/// its last node blobs while the walk crosses the rest of the file. A node
/// blob found later is still published (no new refusal), and pass 1's task
/// source answers "no more" only when the walk ends, so the consumer can
/// still wait for the walk's tail once the node prefix is issued.
///
/// Walks via the pread-only `HeaderWalker` + `posix_fadvise(RANDOM)` so
/// blob bodies stay out of the page cache during this scan - renumber's
/// downstream pread workers share one other description of the input and
/// touch only the blobs they rewrite. Under `direct` (direct reads) the walk
/// is `O_DIRECT` instead (`HeaderWalker::open_direct`), and fills no cache.
/// The walker is opened here, on the producer thread: the direct walker's
/// aligned scratch is not shareable across threads.
#[cfg_attr(feature = "hotpath", hotpath::measure)]
pub(super) fn walk_blob_schedules(
    input: &PinnedInput,
    direct: bool,
    start_node_id: i64,
    publisher: &mut crate::scan::classify::Publisher<'_, NodeTask>,
    host: &crate::host::Entered<'_>,
) -> Result<Discovered> {
    // Its own open, derived from the run's pin, on purpose: this walk's
    // buffered descriptor carries FADV_RANDOM, which is kept off the
    // workers' shared plain body descriptor (advice sensitivity is
    // unmeasured for those pools; `InputSource::open_random_access` records
    // where it was measured), and the caller's header reader (which
    // established that the file opens with an OsmHeader and is sorted) is a
    // sequential read, O_DIRECT under direct I/O, already closed. The walk
    // starts at the beginning and consumes the leading frame itself; the
    // walker would accept a data blob there, so the leading-header contract
    // is the caller's earlier read, not this check.
    #[cfg(feature = "linux-direct-io")]
    if direct {
        return walk(
            &mut crate::read::header_walker::HeaderWalker::open_direct(input, host)?,
            input,
            start_node_id,
            publisher,
        );
    }
    let _ = direct;
    // Buffered, the walk has header helpers once pass 1's workers exist:
    // its pool opens the admission then.
    let admission = publisher.admission();
    crate::read::header_walker::HeaderWalker::open(input, host)?.with_header_helpers_when(
        &host.invocation,
        admission,
        |walker| walk(walker, input, start_node_id, publisher),
    )
}

fn walk(
    walker: &mut impl crate::read::header_walker::WalkHeaders,
    input: &PinnedInput,
    start_node_id: i64,
    publisher: &mut crate::scan::classify::Publisher<'_, NodeTask>,
) -> Result<Discovered> {
    drop(
        walker
            .next_header()?
            .ok_or_else(|| crate::error::new_missing_header(input.path()))?,
    );
    let mut bases = super::BaseCursor::new(start_node_id, "node");
    let mut found = Discovered {
        ways: Vec::new(),
        relations: Vec::new(),
        node_total: 0,
        node_range: Ok(()),
    };
    let mut in_node_prefix = true;
    while let Some(meta) = walker.next_header()? {
        if !matches!(meta.blob_type, crate::blob::BlobKind::OsmData) {
            continue;
        }
        let Some(idx) = &meta.index else {
            return Err(walker.locate_meta(
                &meta,
                crate::error::new_missing_indexdata(
                    "renumber requires indexdata on every OsmData blob: blobs are routed \
                     by their indexdata kind, and node and way ids are precomputed from \
                     their indexdata element counts",
                ),
            ));
        };
        let task = BlobTask {
            blob_index: meta.blob_index,
            frame_offset: meta.frame_start,
            data_offset: meta.data_offset,
            data_size: meta.data_size,
            element_count: idx.count,
            bbox: idx.bbox,
        };
        match idx.kind {
            crate::ElementKind::Node => {
                found.node_total = found.node_total.saturating_add(idx.count);
                if found.node_range.is_ok() {
                    match bases.next(idx.count) {
                        Ok(base) => publisher.push(NodeTask { task, base }),
                        Err(e) => found.node_range = Err(e),
                    }
                }
            }
            kind => {
                if in_node_prefix {
                    in_node_prefix = false;
                    publisher.flush();
                }
                if kind == crate::ElementKind::Way {
                    found.ways.push(task);
                } else {
                    found.relations.push(task);
                }
            }
        }
    }
    Ok(found)
}
