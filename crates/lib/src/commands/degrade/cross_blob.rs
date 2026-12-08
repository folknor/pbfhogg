//! Encode the settled cross-blob unsort stream in parallel, preserving
//! continuous cap-sized cuts across both input blobs and encoder batches.

use std::num::NonZeroUsize;

use rayon::prelude::*;

use crate::host::Entered;
use crate::owned::{
    OwnedMetadata, write_single_node_local, write_single_relation_local, write_single_way_local,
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

pub(super) struct Batch<'a, 'h> {
    kind: ElementKind,
    cap: NonZeroUsize,
    prealloc: usize,
    flags: DegradeFlags,
    host: &'a Entered<'h>,
    records: KindPayload,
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
            records: KindPayload::with_capacity(kind, 0),
            bytes: 0,
        }
    }

    pub(super) fn push(
        &mut self,
        records: KindPayload,
        bytes: usize,
        boundary: &mut BlockBuilder,
        writer: &mut PbfWriter<FileWriter>,
    ) -> Result<u64> {
        let mut blobs = 0;
        if self.bytes.saturating_add(bytes) > BATCH_BYTES {
            blobs += self.flush(boundary, writer)?;
        }
        self.bytes += bytes;
        match (&mut self.records, records) {
            (KindPayload::Nodes(batch), KindPayload::Nodes(mut records)) => {
                batch.append(&mut records);
            }
            (KindPayload::Ways(batch), KindPayload::Ways(mut records)) => {
                batch.append(&mut records);
            }
            (KindPayload::Relations(batch), KindPayload::Relations(mut records)) => {
                batch.append(&mut records);
            }
            _ => return Err(Error::internal("cross-blob unsort batch mixed kinds")),
        }
        if self.records.len() >= self.batch_elements() || self.bytes >= BATCH_BYTES {
            blobs += self.flush(boundary, writer)?;
        }
        Ok(blobs)
    }

    pub(super) fn flush(
        &mut self,
        boundary: &mut BlockBuilder,
        writer: &mut PbfWriter<FileWriter>,
    ) -> Result<u64> {
        let records =
            std::mem::replace(&mut self.records, KindPayload::with_capacity(self.kind, 0));
        self.bytes = 0;
        match &records {
            KindPayload::Nodes(v) => self.encode(v, write_single_node_local, boundary, writer),
            KindPayload::Ways(v) => self.encode(v, write_single_way_local, boundary, writer),
            KindPayload::Relations(v) => {
                self.encode(v, write_single_relation_local, boundary, writer)
            }
        }
    }

    fn batch_elements(&self) -> usize {
        self.cap.get().saturating_mul(BATCH_BLOCKS)
    }

    fn encode<T: Sync>(
        &self,
        records: &[T],
        add: AddRecord<T>,
        boundary: &mut BlockBuilder,
        writer: &mut PbfWriter<FileWriter>,
    ) -> Result<u64> {
        let mut records = records.iter();
        let mut output = Vec::new();
        // Complete the block left open by the splice or the previous batch.
        if !boundary.is_empty() {
            while !boundary.should_flush() {
                let Some(record) = records.next() else {
                    return Ok(0);
                };
                add(record, boundary, &mut output)?;
            }
            flush_local(boundary, &mut output)?;
        }
        let mut blobs = write_central(&mut output, writer, self.flags)?;
        let cap = self.cap.get();
        let remaining = records.as_slice();
        let (full, tail) = remaining.split_at(remaining.len() / cap * cap);
        // One decoded tail can contain more than an entire batch at a
        // small cap. Keep the number of finished blocks in flight bounded.
        for group in full.chunks(self.batch_elements()) {
            let results = self.host.executor.install(|| {
                group
                    .par_chunks(cap)
                    .map_init(
                        || BlockBuilder::with_element_cap_prealloc(self.cap, self.prealloc),
                        |builder, partition| {
                            self.host.invocation.check()?;
                            let mut output = Vec::new();
                            for record in partition {
                                add(record, builder, &mut output)?;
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
        for record in tail {
            add(record, boundary, &mut output)?;
        }
        Ok(blobs)
    }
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
