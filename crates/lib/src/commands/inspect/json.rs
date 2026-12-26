//! JSON serialization of `InspectReport`.
//!
//! Keep strings as data for serde_json, without pre-escaping display controls.
//! JSON output uses the same escaping regardless of its destination; see
//! `text_quote` for the stronger escaping used by human-readable output.

use serde_json::{Value, json};

use super::format::{bounds_degrees, format_replication_timestamp, format_timestamp};
use super::report::{
    BlockDetail, InspectReport, Row, View, anomaly_blocks, distribution_of_locations, ends_of,
    short_label,
};
use super::summary::{BlobTotals, FileSummary};

impl InspectReport {
    /// The report as a JSON value. A section that was not asked for is null, or
    /// absent for `data` and `metadata`.
    pub fn to_json(&self) -> Value {
        let view = self.view();
        let hm = view.header;

        let bbox = hm.bbox().map(
            |bb| json!({ "left": bb.left, "bottom": bb.bottom, "right": bb.right, "top": bb.top }),
        );
        let header = json!({
            "writing_program": hm.writing_program(),
            "required_features": hm.required_features(),
            "optional_features": hm.optional_features(),
            "bbox": bbox,
            "replication": {
                "sequence": hm.osmosis_replication_sequence_number(),
                "timestamp": hm.osmosis_replication_timestamp().map(format_replication_timestamp),
                "url": hm.osmosis_replication_base_url(),
            },
        });

        let segments_head: Vec<Value> = view
            .order
            .first_runs
            .iter()
            .map(|run| {
                json!({
                    "kind": short_label(Some(run.kind)),
                    "first_block": run.first_blob,
                    "last_block": run.last_blob,
                })
            })
            .collect();

        let mut blocks = json!({ "total": view.blobs });
        for (sort, totals) in &view.totals {
            blocks[short_label(*sort)] = totals_json(totals);
        }

        // Bumped by the rule docs/cli/commands.md states beside the JSON
        // escaping paragraph: removing or renaming a key, making an existing
        // key conditional, changing a value's type (nullable included) or
        // its meaning bumps it; adding a key does not.
        let mut json = json!({
            "schema_version": 6,
            "file": self.file_name,
            "file_size": view.file_size,
            "header": header,
            "indexed": view.indexed,
            "blocks": blocks,
            "elements": {
                "nodes": view.nodes,
                "tagged_nodes": view.tagged_nodes,
                "ways": view.ways,
                "relations": view.relations,
                "total": view.elements(),
            },
            "ordering": {
                "standard": view.order.is_standard(),
                "segment_count": view.order.run_count,
                "segments_head": segments_head,
            },
            "id_ranges": id_ranges_json(&view),
            "anomalies_only": self.request.blocks == Some(BlockDetail::Anomalies),
            "blocks_detail": self.request.blocks.map(|detail| rows_json(&view.rows, detail)),
            "locations": view.summary.and_then(locations_json),
        });

        if self.request.extended
            && let Some(summary) = view.summary
        {
            json["data"] = data_json(summary);
            json["metadata"] = json!(metadata_json(summary));
        }
        json
    }
}

fn totals_json(totals: &BlobTotals) -> Value {
    json!({
        "count": totals.blobs,
        "compressed_bytes": totals.frame_bytes,
        "elements": totals.elements,
    })
}

fn id_ranges_json(view: &View<'_>) -> Option<Value> {
    let ids = view.ids.as_ref()?;
    let range = |i: usize, count: u64| {
        ids[i].map(|r| {
            json!({ "min": r.min, "max": r.max, "monotonic": r.strictly_ascending, "count": count })
        })
    };
    Some(json!({
        "nodes": range(0, view.nodes),
        "ways": range(1, view.ways),
        "relations": range(2, view.relations),
    }))
}

fn data_json(summary: &FileSummary) -> Value {
    let timestamps = summary.metadata.and_then(|m| m.timestamps);
    json!({
        "bbox": summary.node_bounds.as_ref().map(bounds_degrees),
        "timestamp": timestamps.map(|range| json!({
            "first": format_timestamp(range.min),
            "last": format_timestamp(range.max),
        })),
        "objects_ordered": summary.ids.map(|ids| ids.in_canonical_order),
        "has_negative_ids": summary.ids.map(|ids| ids.has_negative()),
    })
}

fn metadata_json(summary: &FileSummary) -> Option<Value> {
    let m = summary.metadata?;
    let elements = summary.elements();
    let fields = |has: &dyn Fn(u64) -> bool| {
        json!({
            "version": has(m.with_version),
            "timestamp": has(m.with_timestamp),
            "changeset": has(m.with_changeset),
            "uid": has(m.with_uid),
            "user": has(m.with_user),
        })
    };
    Some(json!({
        "all_objects": fields(&|count| elements > 0 && count == elements),
        "some_objects": fields(&|count| count > 0),
    }))
}

fn row_json(row: &Row) -> Value {
    json!({
        "number": row.number,
        "type": short_label(row.sort),
        "elements": row.elements,
        "compressed_bytes": row.body_bytes,
        "raw_bytes": row.raw_bytes,
    })
}

fn rows_json(rows: &[Row], detail: BlockDetail) -> Value {
    match detail {
        BlockDetail::Anomalies => anomaly_blocks(rows)
            .iter()
            .map(|(row, reason)| {
                let mut json = row_json(row);
                json["anomaly"] = json!(reason);
                json
            })
            .collect(),
        BlockDetail::All => rows.iter().map(row_json).collect(),
        BlockDetail::Ends(limit) => match ends_of(rows, limit.get()) {
            Some((first, last)) => first.iter().chain(last).map(row_json).collect(),
            None => rows.iter().map(row_json).collect(),
        },
    }
}

fn locations_json(summary: &FileSummary) -> Option<Value> {
    let counts = summary.locations_per_way.as_ref()?;
    let without = counts.get(&0).copied().unwrap_or(0);
    let coords_per_way = distribution_of_locations(counts).map(
        |(min, max, median, p99)| json!({ "min": min, "max": max, "median": median, "p99": p99 }),
    );
    Some(json!({
        "with_locations": summary.ways - without,
        "without_locations": without,
        "coords_per_way": coords_per_way,
    }))
}
