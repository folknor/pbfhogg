//! The store of node locations, whichever nodes it holds: filled one node
//! blob at a time by the workers of a caller's pass, then looked up.

use std::sync::OnceLock;

use super::sparse::{Pass1Counters, SparseArrayIndex, StoreBuild, StoreSink};
use super::{SparseNodes, eager};
use crate::blob_meta::BlobIndex;
use crate::error::{Error, Result};
use crate::read::input::InputFile;
use crate::scan::classify::{ScheduledBlob, parallel_scan_blobs_raw};
use crate::scan::node::NodeTuple;

/// The store while its node blobs are read.
pub(in crate::commands) struct NodeStoreBuild {
    slots: Slots,
    counters: Pass1Counters,
}

enum Slots {
    Referenced(Box<StoreBuild>),
    AllNodes(Vec<OnceLock<eager::Segment>>),
}

impl NodeStoreBuild {
    pub(in crate::commands) fn create(
        nodes: SparseNodes,
        scratch: &crate::scratch::RunScratch,
        host: &crate::host::Entered<'_>,
    ) -> Result<Self> {
        Ok(Self {
            slots: match nodes {
                SparseNodes::AllNodes => Slots::AllNodes(Vec::new()),
                SparseNodes::Referenced(referenced) => {
                    Slots::Referenced(Box::new(StoreBuild::create(scratch, referenced, host)?))
                }
            },
            counters: Pass1Counters::new(),
        })
    }

    /// The workers' writer, for a pass over `blobs` node blobs.
    pub(in crate::commands) fn sink(&mut self, blobs: usize) -> NodeStoreSink<'_> {
        match &mut self.slots {
            Slots::Referenced(build) => NodeStoreSink::Referenced(build.sink(&self.counters)),
            Slots::AllNodes(slots) => {
                slots.resize_with(blobs, OnceLock::new);
                NodeStoreSink::AllNodes(slots)
            }
        }
    }

    /// Every node blob has been stored and its workers joined.
    pub(in crate::commands) fn finish(self, host: &crate::host::Entered<'_>) -> Result<NodeStore> {
        Ok(match self.slots {
            Slots::Referenced(build) => {
                NodeStore::Referenced(Box::new(build.finish(&self.counters, host)))
            }
            Slots::AllNodes(slots) => {
                NodeStore::AllNodes(eager::Index::finish(slots, &host.invocation)?)
            }
        })
    }
}

/// One writer, shared by every worker.
pub(in crate::commands) enum NodeStoreSink<'a> {
    Referenced(StoreSink<'a>),
    AllNodes(&'a [OnceLock<eager::Segment>]),
}

impl NodeStoreSink<'_> {
    /// Store the nodes of the pass's node blob `ordinal`, found at blob
    /// `blob_index` and `frame_offset` of the file, holding the blob to the
    /// exact range and count of `claim`. The caller has judged its kinds.
    pub(in crate::commands) fn store(
        &self,
        ordinal: usize,
        (blob_index, frame_offset): (u64, u64),
        claim: Option<&BlobIndex>,
        tuples: &mut Vec<NodeTuple>,
    ) -> Result<()> {
        match self {
            Self::Referenced(sink) => sink.store_blob(tuples, claim),
            Self::AllNodes(slots) => {
                let claim = claim
                    .ok_or_else(|| Error::internal("all-node segment has no indexdata claim"))?;
                let segment = eager::Segment::from_blob(tuples, claim, blob_index, frame_offset)?;
                slots[ordinal]
                    .set(segment)
                    .map_err(|_| Error::internal("node task filled its all-node segment twice"))
            }
        }
    }
}

/// The finished store.
pub(in crate::commands) enum NodeStore {
    Referenced(Box<SparseArrayIndex>),
    AllNodes(eager::Index),
}

#[cfg(feature = "geojson")]
impl NodeStore {
    /// The latitude and longitude of a node, or `None` for one the input does
    /// not have. The all-node store judges a node only here: one that is in
    /// the input `source` at different locations, or off the globe, is
    /// refused, located at its own blob.
    pub(in crate::commands) fn locate(
        &self,
        id: i64,
        source: &std::sync::Arc<std::path::Path>,
    ) -> Result<Option<(i32, i32)>> {
        match self {
            Self::Referenced(index) => Ok(index.get(id)),
            Self::AllNodes(index) => index
                .get(id)
                .map_err(|candidates| eager::refused_node(id, candidates, source)),
        }
    }
}

/// Fill a store in a pass of its own over `schedule`, the node blobs of
/// `input`, with `claim` the indexdata of each by its position.
///
/// Every node blob is decoded here, so each one's claim is held to what it
/// holds: no foreign kind (the scanner reads only nodes, so a way or relation
/// under a node claim is one no pass would see), and the exact range and
/// count. Order is not checked: either store takes nodes in any order.
///
/// The schedule's own buffered handle is read, whatever the caller's option
/// for direct reads says. The workers do not coordinate: duplicate node IDs can
/// touch the same slot, and the swap that writes it refuses a pair that
/// disagrees, so no location is picked by worker timing.
#[cfg_attr(feature = "hotpath", hotpath::measure)]
pub(in crate::commands) fn read_node_store<'c>(
    input: &InputFile,
    schedule: &[ScheduledBlob],
    claim: impl Fn(usize) -> Option<&'c BlobIndex> + Send + Sync,
    nodes: SparseNodes,
    scratch: &crate::scratch::RunScratch,
    host: &crate::host::Entered<'_>,
) -> Result<NodeStore> {
    let mut build = NodeStoreBuild::create(nodes, scratch, host)?;
    let sink = build.sink(schedule.len());
    type Buffers = (Vec<NodeTuple>, Vec<(usize, usize)>);
    parallel_scan_blobs_raw(
        input,
        schedule,
        None,
        Buffers::default,
        |position, decompressed, (tuples, group_starts), gate| {
            // The blob is decoded into tuples first and the store written
            // after, not fed from the scanner's callback: a shared slot
            // write must wait for `gate.admit`, which needs the whole blob's
            // kinds, so the tuple buffer is what keeps admission ahead of
            // every shared write. Each node is ranked from scratch with
            // `numeric_rank_if_set`; a per-blob merge cursor over
            // `iter_numeric_from` seeded with `numeric_rank` was measured
            // neutral (japan, pass 1 597 and 592 ms against 608 and 597 ms
            // at 406d8e1f, bygg; see the add-locations-to-ways performance
            // record): pass 1 is decode-bound and rank arithmetic is not
            // what it waits on.
            tuples.clear();
            let kinds = crate::scan::node::extract_node_tuples(decompressed, tuples, group_starts)?;
            let admitted = gate.admit(kinds)?;
            let entry = &schedule[position];
            let blob_index = entry
                .blob_index()
                .ok_or_else(|| Error::internal("a node schedule entry has no blob index"))?;
            sink.store(
                position,
                (blob_index, entry.frame_start()),
                claim(position),
                tuples,
            )?;
            Ok((admitted, ()))
        },
        |_position, ()| {},
        host,
    )?;
    build.finish(host)
}
