//! Encode the settled cross-blob unsort stream in parallel, preserving
//! continuous cap-sized cuts across both input blobs and encoder batches.

use std::num::NonZeroUsize;

use rayon::prelude::*;

use crate::host::Entered;
use crate::owned::{
    OwnedMetadata, OwnedNode, OwnedRelation, OwnedWay, write_single_node_local,
    write_single_relation_local, write_single_way_local,
};

use super::{
    BlockBuilder, DegradeFlags, ElementKind, Error, FileWriter, KindPayload, OwnedBlock, PbfWriter,
    Result, flush_local, write_central,
};

// Two tasks per core on a 32-core host, with a separate budget for batches
// of large records or large user caps. One oversized input tail is allowed
// through on its own, since the decoder already owns the whole tail.
const BATCH_BLOCKS: usize = 64;
const BATCH_BYTES: usize = 128 * 1024 * 1024;

type AddRecord<T> = fn(&T, &mut BlockBuilder, &mut Vec<OwnedBlock>) -> Result<()>;
type ClearRecord<T> = fn(&mut T);

/// The decoders' record vectors in stream order, each kept as the worker
/// built it. Appending them into one vector copied every record on the
/// ordered consumer, which bounds the phase.
enum Segments {
    Nodes(Vec<Vec<OwnedNode>>),
    Ways(Vec<Vec<OwnedWay>>),
    Relations(Vec<Vec<OwnedRelation>>),
}

impl Segments {
    fn empty(kind: ElementKind) -> Self {
        match kind {
            ElementKind::Node => Self::Nodes(Vec::new()),
            ElementKind::Way => Self::Ways(Vec::new()),
            ElementKind::Relation => Self::Relations(Vec::new()),
        }
    }
}

pub(super) struct Batch<'a, 'h> {
    kind: ElementKind,
    cap: NonZeroUsize,
    prealloc: usize,
    flags: DegradeFlags,
    host: &'a Entered<'h>,
    segments: Segments,
    records: usize,
    bytes: usize,
}

impl<'a, 'h> Batch<'a, 'h> {
    pub(super) fn new(
        kind: ElementKind,
        cap: NonZeroUsize,
        prealloc: usize,
        flags: DegradeFlags,
        host: &'a Entered<'h>,
    ) -> Self {
        Self {
            kind,
            cap,
            prealloc: prealloc.min(crate::tunables::DEFAULT_ELEMENT_CAP.get()),
            flags,
            host,
            segments: Segments::empty(kind),
            records: 0,
            bytes: 0,
        }
    }

    #[cfg_attr(feature = "hotpath", hotpath::measure)]
    pub(super) fn push(
        &mut self,
        records: KindPayload,
        bytes: usize,
        boundary: &mut BlockBuilder,
        writer: &mut PbfWriter<FileWriter>,
    ) -> Result<u64> {
        let n = records.len();
        // A worker whose blob held nothing of this kind (or only dropped
        // IDs) adds no progress toward either threshold; do not keep it.
        if n == 0 {
            return Ok(0);
        }
        let mut blobs = 0;
        if self.bytes.saturating_add(bytes) > BATCH_BYTES {
            blobs += self.flush(boundary, writer)?;
        }
        self.bytes += bytes;
        self.records += n;
        match (&mut self.segments, records) {
            (Segments::Nodes(batch), KindPayload::Nodes(records)) => batch.push(records),
            (Segments::Ways(batch), KindPayload::Ways(records)) => batch.push(records),
            (Segments::Relations(batch), KindPayload::Relations(records)) => batch.push(records),
            _ => return Err(Error::internal("cross-blob unsort batch mixed kinds")),
        }
        if self.records >= self.batch_elements() || self.bytes >= BATCH_BYTES {
            blobs += self.flush(boundary, writer)?;
        }
        Ok(blobs)
    }

    #[cfg_attr(feature = "hotpath", hotpath::measure)]
    pub(super) fn flush(
        &mut self,
        boundary: &mut BlockBuilder,
        writer: &mut PbfWriter<FileWriter>,
    ) -> Result<u64> {
        let mut segments = std::mem::replace(&mut self.segments, Segments::empty(self.kind));
        self.records = 0;
        self.bytes = 0;
        // Each record's heap parts are freed by the thread that encoded it;
        // what drops here is the emptied record vectors. An error leaves
        // intact and cleared records side by side, and both drop normally.
        match &mut segments {
            Segments::Nodes(v) => {
                self.encode(v, write_single_node_local, clear_node, boundary, writer)
            }
            Segments::Ways(v) => {
                self.encode(v, write_single_way_local, clear_way, boundary, writer)
            }
            Segments::Relations(v) => self.encode(
                v,
                write_single_relation_local,
                clear_relation,
                boundary,
                writer,
            ),
        }
    }

    fn batch_elements(&self) -> usize {
        self.cap.get().saturating_mul(BATCH_BLOCKS)
    }

    #[cfg_attr(feature = "hotpath", hotpath::measure)]
    fn encode<T: Send>(
        &self,
        segments: &mut [Vec<T>],
        add: AddRecord<T>,
        clear: ClearRecord<T>,
        boundary: &mut BlockBuilder,
        writer: &mut PbfWriter<FileWriter>,
    ) -> Result<u64> {
        let mut cursor = Cursor::new(segments);
        let mut output = Vec::new();
        // Complete the block left open by the splice or the previous batch.
        if !boundary.is_empty() {
            while !boundary.should_flush() {
                let Some(record) = cursor.next_one() else {
                    return Ok(0);
                };
                add(record, boundary, &mut output)?;
                clear(record);
            }
            flush_local(boundary, &mut output)?;
        }
        let mut blobs = write_central(&mut output, writer, self.flags)?;
        let cap = self.cap.get();
        // One decoded tail can contain more than an entire batch at a
        // small cap. Keep the number of finished blocks in flight bounded.
        loop {
            let full = (cursor.left / cap).min(BATCH_BLOCKS);
            if full == 0 {
                break;
            }
            let partitions: Vec<Vec<&mut [T]>> = (0..full).map(|_| cursor.take(cap)).collect();
            let results = self.host.executor.install(|| {
                partitions
                    .into_par_iter()
                    .map_init(
                        || BlockBuilder::with_element_cap_prealloc(self.cap, self.prealloc),
                        |builder, partition| {
                            self.host.invocation.check()?;
                            let mut output = Vec::new();
                            for slice in partition {
                                for record in slice {
                                    add(record, builder, &mut output)?;
                                    clear(record);
                                }
                            }
                            builder.take_owned()?.ok_or_else(|| {
                                Error::internal("cross-blob unsort partition produced no block")
                            })
                        },
                    )
                    .collect::<Vec<Result<_>>>()
            });
            for result in results {
                output.push(result?);
                blobs += write_central(&mut output, writer, self.flags)?;
            }
        }
        // Leave the partial block encoded so the next batch adds to it
        // without retaining this batch's owned records.
        let left = cursor.left;
        for slice in cursor.take(left) {
            for record in slice {
                add(record, boundary, &mut output)?;
                clear(record);
            }
        }
        Ok(blobs)
    }
}

/// One forward pass over the batch's vectors, handing out disjoint mutable
/// runs in stream order. A run handed out by `take` may span several
/// vectors when they are shorter than the cap.
struct Cursor<'s, T> {
    rest: std::slice::IterMut<'s, Vec<T>>,
    current: &'s mut [T],
    left: usize,
}

impl<'s, T> Cursor<'s, T> {
    fn new(segments: &'s mut [Vec<T>]) -> Self {
        let left = segments.iter().map(Vec::len).sum();
        Self {
            rest: segments.iter_mut(),
            current: &mut [],
            left,
        }
    }

    fn next_one(&mut self) -> Option<&'s mut T> {
        loop {
            if let Some((first, tail)) = std::mem::take(&mut self.current).split_first_mut() {
                self.current = tail;
                self.left -= 1;
                return Some(first);
            }
            self.current = self.rest.next()?.as_mut_slice();
        }
    }

    fn take(&mut self, mut n: usize) -> Vec<&'s mut [T]> {
        let mut runs = Vec::new();
        while n > 0 {
            if self.current.is_empty() {
                match self.rest.next() {
                    Some(v) => self.current = v.as_mut_slice(),
                    None => break,
                }
                continue;
            }
            let current = std::mem::take(&mut self.current);
            let k = n.min(current.len());
            let (run, tail) = current.split_at_mut(k);
            runs.push(run);
            self.current = tail;
            n -= k;
            self.left -= k;
        }
        runs
    }
}

fn clear_metadata(metadata: &mut Option<OwnedMetadata>) {
    *metadata = None;
}

fn clear_node(n: &mut OwnedNode) {
    n.tags = Vec::new();
    clear_metadata(&mut n.metadata);
}

fn clear_way(w: &mut OwnedWay) {
    w.tags = Vec::new();
    w.refs = Vec::new();
    w.locations = Vec::new();
    clear_metadata(&mut w.metadata);
}

fn clear_relation(r: &mut OwnedRelation) {
    r.tags = Vec::new();
    r.members = Vec::new();
    clear_metadata(&mut r.metadata);
}

/// Charge record storage and nested allocations before the tail leaves its
/// decode worker. This keeps the ordered consumer's additional queue bound
/// on inputs with long tag values, ways or relations.
pub(super) fn record_bytes(records: &KindPayload) -> usize {
    match records {
        KindPayload::Nodes(v) => {
            vec_bytes(v)
                + v.iter()
                    .map(|n| element_bytes(&n.tags, n.metadata.as_ref()))
                    .sum::<usize>()
        }
        KindPayload::Ways(v) => {
            vec_bytes(v)
                + v.iter()
                    .map(|w| element_bytes(&w.tags, w.metadata.as_ref()) + vec_bytes(&w.refs))
                    .sum::<usize>()
        }
        KindPayload::Relations(v) => {
            vec_bytes(v)
                + v.iter()
                    .map(|r| {
                        element_bytes(&r.tags, r.metadata.as_ref())
                            + vec_bytes(&r.members)
                            + r.members.iter().map(|m| m.role.capacity()).sum::<usize>()
                    })
                    .sum::<usize>()
        }
    }
}

fn vec_bytes<T>(v: &Vec<T>) -> usize {
    v.capacity() * size_of::<T>()
}

fn element_bytes(tags: &Vec<(String, String)>, metadata: Option<&OwnedMetadata>) -> usize {
    let user_bytes = match metadata {
        Some(
            OwnedMetadata::Dense { user, .. }
            | OwnedMetadata::Plain {
                user: Some(user), ..
            },
        ) => user.capacity(),
        _ => 0,
    };
    vec_bytes(tags)
        + tags
            .iter()
            .map(|(key, value)| key.capacity() + value.capacity())
            .sum::<usize>()
        + user_bytes
}
