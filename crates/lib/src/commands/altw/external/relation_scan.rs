//! Relation-member node-ID collection for ALTW external join.
//!
//! External join has a shared `BlobMeta` table, so this scan preads only
//! relation blobs rather than walking every blob. It decompresses each
//! selected blob via `decompress_blob_raw_into`.

use std::path::Path;
use std::sync::Arc;

use crate::ElementKind;
use crate::block::PrimitiveBlock;

use super::super::Result;
use super::blob_meta::BlobMeta;
use crate::idset::IdSet;

pub(super) struct RelationScanOutput {
    pub(super) member_node_ids: Option<IdSet>,
    pub(super) member_way_ids: Option<IdSet>,
}

#[hotpath::measure]
pub(super) fn collect_relation_member_ids_indexed(
    input: &crate::read::input::PinnedInput,
    blob_meta: &[BlobMeta],
    want_nodes: bool,
    want_ways: bool,
    cancel: &crate::host::Recorder,
) -> Result<RelationScanOutput> {
    let file = Arc::new(crate::read::input::InputSource::from(input).open()?);
    // Test-only: hold the scan with its input open until every armed
    // stage-1 party has opened its files (bounded).
    #[cfg(pbfhogg_test_hooks)]
    cancel
        .faults()
        .on_altw_stage1_fleet(crate::test_hooks::FleetParty::Relation, || {
            cancel.is_cancelled()
        });
    // Errors are located against the input once, not per blob.
    let source: Arc<Path> = Arc::from(input.path());

    let mut node_ids = want_nodes.then(IdSet::new);
    let mut way_ids = want_ways.then(IdSet::new);
    let mut read_buf = crate::read::read_buf::ReadBuf::default();
    let mut decompress_buf: Vec<u8> = Vec::new();
    let mut st_scratch: Vec<(u32, u32)> = Vec::new();
    let mut gr_scratch: Vec<(u32, u32)> = Vec::new();
    let mut order = crate::osm_id::OrderWatermark::default();

    for meta in blob_meta
        .iter()
        .filter(|m| matches!(m.kind, ElementKind::Relation))
    {
        // Once per relation blob: this scan runs beside stage 1 on a thread
        // of its own, and the join waits for it.
        cancel.check()?;
        let locate = |e: crate::Error| {
            e.locate(crate::error::Location::new(
                Some(&source),
                None,
                Some(crate::ByteOffset(meta.frame_offset)),
            ))
        };
        let raw = read_buf
            .read_exact_at(&*file, meta.data_offset, meta.data_size)
            .map_err(|e| locate(crate::Error::from(e).context("relation scan pread")))?;
        crate::blob::decompress_blob_raw_into(raw, &mut decompress_buf)
            .map_err(|e| locate(e.context("relation scan decompress")))?;
        // Done with the compressed bytes; the read buffer follows its
        // retention limit (read/read_buf.rs).
        read_buf.release_outlier(cancel);
        let block = PrimitiveBlock::from_vec_with_scratch(
            std::mem::take(&mut decompress_buf),
            &mut st_scratch,
            &mut gr_scratch,
        )
        .map_err(locate)?;
        // Every relation blob is decoded here, so its claim is held to what
        // it holds: no foreign kind, the exact range and count, and the
        // header's order, which the join writes under.
        block
            .refuse_foreign_kind(Some(ElementKind::Relation))
            .map_err(locate)?;
        let claim = meta.claim();
        let mut walk =
            crate::blob_meta::ClaimWalk::new(Some(&claim), super::blob_meta::EXTERNAL_ORDER);
        super::super::relation_member_ids(&block, want_nodes, want_ways, &mut walk, |way, id| {
            // A kind that was not requested has no set and nothing to
            // record.
            if let Some(set) = if way { &mut way_ids } else { &mut node_ids } {
                set.insert(id);
            }
        })
        .map_err(locate)?;
        // Across blobs too, by each blob's decoded first relation: a
        // mixed-sign range cannot name it, so the metadata scan's range
        // watermark alone misses a descent onto a 0 or small negative.
        if let Some(first) = walk.finish().map_err(locate)?
            && let Err(v) = order.observe_keys(
                ElementKind::Relation.ordinal(),
                crate::osm_id::osm_id_key(first),
                crate::osm_id::blob_osm_last_key(meta.min_id, meta.max_id),
            )
        {
            return Err(locate(crate::error::new_unsorted(format!(
                "altw external: refusing an input whose blob contradicts its \
                 Sort.Type_then_ID header - a relation blob starting at relation {} follows \
                 relation blobs already reaching relation {}",
                v.first_id, v.previous_id
            ))));
        }
    }

    Ok(RelationScanOutput {
        member_node_ids: node_ids,
        member_way_ids: way_ids,
    })
}
