//! Tests for reading path equivalence: pipeline, par_map_reduce, and seek operations.
//!
//! Verifies that all reading modes produce identical results and that seek
//! operations work correctly on BlobReader.
#![allow(
    clippy::unwrap_used,
    clippy::cognitive_complexity,
    clippy::too_many_lines
)]

use std::io::SeekFrom;
use std::io::{Cursor, Read};
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering::Relaxed};

use pbfhogg::Compression;
use pbfhogg::write::{BlockBuilder, MemberData, Metadata, PbfWriter};
use pbfhogg::{
    BlobFilter, BlobReader, BlobType, ByteOffset, Element, ElementReader, Info, MemberId,
};

use crate::common::write_many_block_pbf;

/// Write a multi-block PBF to the given path.
/// Contains: header + 3 data blocks (3 nodes, 2 ways, 1 relation).
fn write_test_pbf(path: &Path) {
    write_test_pbf_with_compression(path, Compression::default());
}

/// Like [`write_test_pbf`] but selects the blob compression, so a test can
/// exercise the Raw / Zlib / Zstd `BlobData` variants of the decode path.
fn write_test_pbf_with_compression(path: &Path, compression: Compression) {
    let file = std::fs::File::create(path).unwrap();
    let mut writer = PbfWriter::new(file, compression);

    let header = pbfhogg::write::HeaderBuilder::new()
        .bbox(9.0, 54.0, 13.0, 58.0)
        .build()
        .unwrap();
    writer.write_header(&header).unwrap();

    let mut bb = BlockBuilder::new();

    // Block 1: 3 nodes
    bb.add_node(100, 550_000_000, 120_000_000, [("name", "A")], None);
    bb.add_node(200, 560_000_000, 130_000_000, [("name", "B")], None);
    bb.add_node(
        300,
        -330_000_000,
        -580_000_000,
        std::iter::empty::<(&str, &str)>(),
        None,
    );
    writer
        .write_primitive_block(bb.take().unwrap().unwrap())
        .unwrap();

    // Block 2: 2 ways
    bb.add_way(1000, [("highway", "primary")], &[100, 200, 300], None);
    bb.add_way(2000, [("building", "yes")], &[200, 300, 200], None);
    writer
        .write_primitive_block(bb.take().unwrap().unwrap())
        .unwrap();

    // Block 3: 1 relation
    bb.add_relation(
        5000,
        [("type", "multipolygon")],
        &[MemberData {
            id: MemberId::Way(1000),
            role: "outer",
        }],
        None,
    );
    writer
        .write_primitive_block(bb.take().unwrap().unwrap())
        .unwrap();

    writer.flush().unwrap();
}

/// Write a PBF with several differently-shaped consecutive blocks carrying full
/// element detail - tags, coordinates, per-element metadata, way references, and
/// relation members with roles - so a decode-path comparison can catch a
/// divergence in ANY materialized field, not just element kind and ID. Selects
/// the blob compression so Raw / Zlib / Zstd are all exercised.
fn write_materialization_pbf(path: &Path, compression: Compression) {
    let file = std::fs::File::create(path).unwrap();
    let mut writer = PbfWriter::new(file, compression);

    let header = pbfhogg::write::HeaderBuilder::new()
        .bbox(9.0, 54.0, 13.0, 58.0)
        .build()
        .unwrap();
    writer.write_header(&header).unwrap();

    let meta_a = Metadata {
        version: 3,
        timestamp: 1_600_000_000,
        changeset: 42,
        uid: 7,
        user: "alice",
        visible: true,
    };
    let meta_b = Metadata {
        version: 1,
        timestamp: 1_500_000_500,
        changeset: 99,
        uid: 12,
        user: "bob",
        visible: true,
    };

    let mut bb = BlockBuilder::new();

    // Block 1: dense nodes, mixed tag shapes, mixed metadata presence.
    bb.add_node(
        100,
        550_000_000,
        120_000_000,
        [("name", "A"), ("place", "city")],
        Some(&meta_a),
    );
    bb.add_node(
        200,
        560_000_000,
        130_000_000,
        std::iter::empty::<(&str, &str)>(),
        Some(&meta_b),
    );
    bb.add_node(300, -330_000_000, -580_000_000, [("amenity", "cafe")], None);
    writer
        .write_primitive_block(bb.take().unwrap().unwrap())
        .unwrap();

    // Block 2: more nodes, a deliberately different shape (no tags, no metadata).
    bb.add_node(
        400,
        570_000_000,
        140_000_000,
        std::iter::empty::<(&str, &str)>(),
        None,
    );
    bb.add_node(
        500,
        580_000_000,
        150_000_000,
        std::iter::empty::<(&str, &str)>(),
        None,
    );
    writer
        .write_primitive_block(bb.take().unwrap().unwrap())
        .unwrap();

    // Block 3: ways with references, tags, and metadata.
    bb.add_way(
        1000,
        [("highway", "primary"), ("name", "Main")],
        &[100, 200, 300, 400],
        Some(&meta_a),
    );
    bb.add_way(2000, [("building", "yes")], &[200, 300, 200], None);
    writer
        .write_primitive_block(bb.take().unwrap().unwrap())
        .unwrap();

    // Block 4: a relation with multiple typed members and distinct roles.
    bb.add_relation(
        5000,
        [("type", "multipolygon"), ("name", "Region")],
        &[
            MemberData {
                id: MemberId::Way(1000),
                role: "outer",
            },
            MemberData {
                id: MemberId::Way(2000),
                role: "inner",
            },
            MemberData {
                id: MemberId::Node(100),
                role: "label",
            },
        ],
        Some(&meta_b),
    );
    writer
        .write_primitive_block(bb.take().unwrap().unwrap())
        .unwrap();

    writer.flush().unwrap();
}

/// A plain `Info` as its accessors show it, every field an `Option` and a
/// user that does not resolve a failure.
fn info_string(info: &Info<'_>) -> String {
    let user = info.user().map(|u| u.expect("user").to_string());
    format!(
        "v={:?} ts={:?} cs={:?} uid={:?} user={user:?} vis={}",
        info.version(),
        info.milli_timestamp(),
        info.changeset(),
        info.uid(),
        info.visible(),
    )
}

/// Fully materialize an element into a stable string: kind, ID, nanodegree
/// coordinates, tags in stored order, metadata, way references and inline
/// locations, and relation members with roles. A decode error fails the
/// test rather than rendering as a value. Two decode paths that agree on
/// every element's `materialize` output are producing identical decoded
/// content, not merely the same (kind, ID) pairs. Deliberately the
/// production accessors, not the shared oracle: the subject is that the
/// reader's paths agree with each other.
fn materialize(element: &Element<'_>) -> String {
    let what = format!("{element:?}");
    match element {
        Element::Node(n) => format!(
            "node id={} nlat={} nlon={} tags={:?} info=[{}]",
            n.id(),
            n.nano_lat().unwrap(),
            n.nano_lon().unwrap(),
            crate::common::checked_tags(n.tags(), &what),
            info_string(&n.info()),
        ),
        Element::DenseNode(dn) => {
            let info = dn.info().map(|i| {
                format!(
                    "v={:?} ts={:?} cs={:?} uid={:?} user={:?} vis={}",
                    i.version(),
                    i.milli_timestamp(),
                    i.changeset(),
                    i.uid(),
                    i.user().expect("dense user"),
                    i.visible(),
                )
            });
            format!(
                "node id={} nlat={} nlon={} tags={:?} info=[{info:?}]",
                dn.id(),
                dn.nano_lat().unwrap(),
                dn.nano_lon().unwrap(),
                crate::common::checked_tags(dn.tags(), &what),
            )
        }
        Element::Way(w) => {
            let refs: Vec<i64> = w.refs().collect();
            let locations: Vec<(i64, i64)> = w
                .node_locations()
                .map(|l| (l.nano_lat().unwrap(), l.nano_lon().unwrap()))
                .collect();
            format!(
                "way id={} tags={:?} refs={refs:?} locations={locations:?} info=[{}]",
                w.id(),
                crate::common::checked_tags(w.tags(), &what),
                info_string(&w.info()),
            )
        }
        Element::Relation(r) => {
            let members: Vec<String> = r
                .members()
                .map(|m| {
                    let role = m.role().expect("role");
                    format!("{:?}:{}:{role:?}", m.id.member_type(), m.id.id())
                })
                .collect();
            format!(
                "rel id={} tags={:?} members={members:?} info=[{}]",
                r.id(),
                crate::common::checked_tags(r.tags(), &what),
                info_string(&r.info()),
            )
        }
        other => panic!("element kind this test does not know: {other:?}"),
    }
}

/// Collect the full materialization of every element via sequential `for_each`.
fn collect_sequential_full(path: &Path) -> Vec<String> {
    let mut result = Vec::new();
    ElementReader::from_path(path)
        .unwrap()
        .for_each(|element| result.push(materialize(&element)))
        .unwrap();
    result
}

#[derive(Clone)]
struct CountingRead {
    inner: Cursor<Vec<u8>>,
    bytes_read: Arc<AtomicUsize>,
}

impl CountingRead {
    fn new(bytes: Vec<u8>, bytes_read: Arc<AtomicUsize>) -> Self {
        Self {
            inner: Cursor::new(bytes),
            bytes_read,
        }
    }
}

impl Read for CountingRead {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        let n = self.inner.read(buf)?;
        self.bytes_read.fetch_add(n, Relaxed);
        Ok(n)
    }
}

/// Extract (type_char, id) from an element.
fn element_id(element: &Element<'_>) -> (char, i64) {
    match element {
        Element::Node(n) => ('n', n.id()),
        Element::DenseNode(dn) => ('n', dn.id()),
        Element::Way(w) => ('w', w.id()),
        Element::Relation(r) => ('r', r.id()),
        _ => ('?', 0),
    }
}

/// Collect all element IDs using sequential for_each.
fn collect_sequential(path: &Path) -> Vec<(char, i64)> {
    let mut result = Vec::new();
    let reader = ElementReader::from_path(path).unwrap();
    reader
        .for_each(|element| {
            result.push(element_id(&element));
        })
        .unwrap();
    result
}

// ---------------------------------------------------------------------------
// Pipeline tests (via ElementReader::for_each_pipelined)
// ---------------------------------------------------------------------------

/// Pipelined reading produces elements in the same order as sequential reading.
#[test]
fn pipelined_matches_sequential() {
    let dir = crate::common::test_scratch();
    let path = dir.path().join("generated.osm.pbf");
    write_test_pbf(&path);

    let sequential = collect_sequential(&path);

    let mut pipelined = Vec::new();
    let reader = ElementReader::from_path(&path).unwrap();
    reader
        .for_each_pipelined(|element| {
            pipelined.push(element_id(&element));
        })
        .unwrap();

    assert_eq!(sequential, pipelined);
}

/// The sequential `for_each` decode route (`decompress_into` +
/// a block built through the reused parse scratch) must yield elements identical to the pipelined
/// route for every blob compression kind. Raw, Zlib, and Zstd exercise the
/// three `BlobData` variants the copy-free decode path handles. The comparison
/// is over the FULL materialization of each element - kind, ID, coordinates,
/// sorted tags, metadata, way references, and relation members with roles -
/// across several differently-shaped consecutive blocks, so a stale
/// string-table range, a wrong coordinate, dropped metadata, or a mangled
/// member role surfaces here as a mismatch rather than slipping past a
/// kind-and-ID-only check. The pipelined path decodes through a genuinely
/// different constructor and reuses per-thread scratch, so a scratch-reuse
/// regression in either route would diverge. (The exact `MAX_BLOB_MESSAGE_SIZE`
/// Raw/Zlib/Zstd boundary is pinned separately, at the decompression-helper
/// level, by `decompress_helpers_agree_at_message_size_boundary` in
/// `crates/lib/src/read/decompress.rs`.)
#[test]
fn for_each_matches_pipelined_across_compressions() {
    for compression in [
        Compression::None,
        Compression::default(),
        Compression::zstd(3).expect("valid zstd level"),
    ] {
        let dir = crate::common::test_scratch();
        let path = dir.path().join("generated.osm.pbf");
        write_materialization_pbf(&path, compression);

        let sequential = collect_sequential_full(&path);

        let mut pipelined = Vec::new();
        ElementReader::from_path(&path)
            .unwrap()
            .for_each_pipelined(|element| pipelined.push(materialize(&element)))
            .unwrap();

        // Sanity: the fixture must actually produce each element kind, or a
        // materialization bug in one branch could hide behind an empty set.
        assert!(
            sequential.iter().any(|s| s.starts_with("node ")),
            "fixture must produce nodes for {compression:?}"
        );
        assert!(
            sequential.iter().any(|s| s.starts_with("way ")),
            "fixture must produce ways for {compression:?}"
        );
        assert!(
            sequential.iter().any(|s| s.starts_with("rel ")),
            "fixture must produce relations for {compression:?}"
        );
        assert_eq!(
            sequential, pipelined,
            "sequential vs pipelined element mismatch for {compression:?}"
        );
    }
}

/// into_blocks_pipelined yields the same elements as for_each_pipelined.
#[test]
fn block_iterator_matches_pipelined() {
    let dir = crate::common::test_scratch();
    let path = dir.path().join("generated.osm.pbf");
    write_test_pbf(&path);

    let sequential = collect_sequential(&path);

    let mut from_iter = Vec::new();
    let reader = ElementReader::from_path(&path).unwrap();
    for block_result in reader.into_blocks_pipelined().unwrap() {
        let block = block_result.unwrap();
        for element in block.elements() {
            from_iter.push(element_id(&element));
        }
    }

    assert_eq!(sequential, from_iter);
}

/// A group carrying several element fields (malformed: the format says one
/// kind per group) is read in kind order - dense nodes, plain nodes, ways,
/// relations - not in its field order, and every element read path agrees.
/// libosmium reads such a group in field order; DEVIATIONS.md records the
/// difference. Each field keeps its own wire order, and groups stay in order.
#[test]
fn mixed_field_group_is_read_in_kind_order_by_every_path() {
    use crate::common::groups::{Field, block, write_unindexed_blocks};

    fn kind_id(element: &Element<'_>) -> (char, i64) {
        match element {
            Element::DenseNode(dn) => ('d', dn.id()),
            Element::Node(n) => ('n', n.id()),
            Element::Way(w) => ('w', w.id()),
            Element::Relation(r) => ('r', r.id()),
            other => panic!("unexpected element {other:?}"),
        }
    }

    let dir = crate::common::test_scratch();
    let path = dir.path().join("mixed-group.osm.pbf");
    let payload = block(&[
        &[
            Field::Ways(&[10]),
            Field::Nodes(&[2, 1]),
            Field::Dense(&[4, 3]),
            Field::Relations(&[20]),
        ],
        &[Field::Nodes(&[5])],
    ]);
    write_unindexed_blocks(&path, std::slice::from_ref(&payload));

    let expected = vec![
        ('d', 4),
        ('d', 3),
        ('n', 2),
        ('n', 1),
        ('w', 10),
        ('r', 20),
        ('n', 5),
    ];

    let block_owned = pbfhogg::PrimitiveBlock::from_vec(payload).unwrap();
    let elements: Vec<_> = block_owned.elements().map(|e| kind_id(&e)).collect();
    assert_eq!(elements, expected, "elements()");
    let skip: Vec<_> = block_owned
        .elements_skip_metadata()
        .map(|e| kind_id(&e))
        .collect();
    assert_eq!(skip, expected, "elements_skip_metadata()");
    let mut callback = Vec::new();
    block_owned.for_each_element(|e| callback.push(kind_id(&e)));
    assert_eq!(callback, expected, "for_each_element");

    let mut sequential = Vec::new();
    ElementReader::from_path(&path)
        .unwrap()
        .for_each(|e| sequential.push(kind_id(&e)))
        .unwrap();
    assert_eq!(sequential, expected, "ElementReader::for_each");

    let mut pipelined = Vec::new();
    ElementReader::from_path(&path)
        .unwrap()
        .for_each_pipelined(|e| pipelined.push(kind_id(&e)))
        .unwrap();
    assert_eq!(pipelined, expected, "ElementReader::for_each_pipelined");
}

/// into_blocks_pipelined handles early drop without hanging.
#[test]
fn block_iterator_early_drop() {
    let dir = crate::common::test_scratch();
    let path = dir.path().join("generated.osm.pbf");
    write_test_pbf(&path);

    let reader = ElementReader::from_path(&path).unwrap();
    let mut blocks = reader.into_blocks_pipelined().unwrap();
    // Take just the first block and drop the iterator
    let _first = blocks.next();
    drop(blocks);
    // If we get here without hanging, the test passes.
}

#[test]
fn block_iterator_early_drop_under_pressure() {
    let dir = crate::common::test_scratch();
    let path = dir.path().join("many.osm.pbf");
    write_many_block_pbf(&path, 64);

    let _bound = pbfhogg_test_scratch::HangBound::arm(
        pbfhogg::TEST_HANG_BOUND,
        pbfhogg::TEST_HANG_REPORT_GRACE,
        "pipeline did not stop after iterator drop",
    );
    let reader = ElementReader::from_path(&path)
        .unwrap()
        .read_ahead(1)
        .decode_ahead(1);
    let mut blocks = reader.into_blocks_pipelined().unwrap();
    let _first = blocks.next();
    drop(blocks);
}

#[test]
fn block_fn_error_stops_pipeline() {
    let dir = crate::common::test_scratch();
    let path = dir.path().join("many.osm.pbf");
    write_many_block_pbf(&path, 64);

    let _bound = pbfhogg_test_scratch::HangBound::arm(
        pbfhogg::TEST_HANG_BOUND,
        pbfhogg::TEST_HANG_REPORT_GRACE,
        "pipeline did not stop after block closure error",
    );
    let result = ElementReader::from_path(&path)
        .unwrap()
        .read_ahead(1)
        .decode_ahead(1)
        .for_each_block_pipelined(|_| Err(std::io::Error::other("stop").into()));
    let err = result.expect_err("the closure's error stops the pipeline");
    assert!(
        matches!(err.kind(), pbfhogg::ErrorKind::Io(e) if e.to_string() == "stop"),
        "expected the closure's own error, got: {err}"
    );
}

/// A mid-file decode failure surfaces from the plain `run_pipeline` in its
/// file-order position: blocks before the corrupt blob are delivered first,
/// then the error returns. Pins the surviving default engine now that the
/// gated batched twin that also covered this was removed.
#[test]
fn decode_error_surfaces_after_prior_blocks() {
    let dir = crate::common::test_scratch();
    let good = dir.path().join("good.osm.pbf");
    let broken = dir.path().join("broken.osm.pbf");
    write_test_pbf(&good);
    let bytes = std::fs::read(&good).unwrap();
    // Frame 0 is the header, frame 1 the first node block; corrupt the
    // following way block (frame 2) so the reader must deliver the preceding
    // block before returning the decode failure.
    std::fs::write(
        &broken,
        crate::common::adversarial::mutate_blob_payload(&bytes, 2, |payload| {
            payload.clear();
            payload.push(0xFF);
        }),
    )
    .unwrap();
    let mut blocks = 0;
    let result = ElementReader::from_path(&broken)
        .unwrap()
        .for_each_block_pipelined(|_| {
            blocks += 1;
            Ok(())
        });
    let err = result.expect_err("decode error must surface");
    assert!(
        matches!(
            err.kind(),
            pbfhogg::ErrorKind::WireFormat {
                msg: "truncated varint"
            }
        ),
        "expected the corrupt blob's wire-format failure, got: {err}"
    );
    assert!(
        blocks > 0,
        "preceding block must be delivered before the error"
    );
}

#[test]
fn pipelined_matches_sequential_tiny_caps() {
    let dir = crate::common::test_scratch();
    let path = dir.path().join("many.osm.pbf");
    write_many_block_pbf(&path, 16);

    let sequential = collect_sequential(&path);

    let mut pipelined = Vec::new();
    ElementReader::from_path(&path)
        .unwrap()
        .read_ahead(1)
        .decode_ahead(1)
        .for_each_pipelined(|element| {
            pipelined.push(element_id(&element));
        })
        .unwrap();

    assert_eq!(sequential, pipelined);
}

#[test]
fn pipelined_block_iterator_matches_sequential_with_tiny_count_bounds() {
    let dir = crate::common::test_scratch();
    let path = dir.path().join("many.osm.pbf");
    write_many_block_pbf(&path, 16);

    let sequential = collect_sequential(&path);
    let mut pipelined = Vec::new();
    for block in ElementReader::from_path(&path)
        .unwrap()
        .read_ahead(1)
        .decode_ahead(1)
        .into_blocks_pipelined()
        .unwrap()
    {
        block
            .unwrap()
            .for_each_element(|element| pipelined.push(element_id(&element)));
    }

    assert_eq!(sequential, pipelined);
}

#[test]
fn early_exit_does_not_read_whole_file() {
    let dir = crate::common::test_scratch();
    let path = dir.path().join("many.osm.pbf");
    write_many_block_pbf(&path, 256);
    let bytes = std::fs::read(&path).unwrap();
    let full_len = bytes.len();
    let bytes_read = Arc::new(AtomicUsize::new(0));

    // Dropping `PipelinedBlocks` joins the background pipeline thread, so a
    // shutdown regression would hang here; the bound ends the binary instead.
    let _bound = pbfhogg_test_scratch::HangBound::arm(
        pbfhogg::TEST_HANG_BOUND,
        pbfhogg::TEST_HANG_REPORT_GRACE,
        "early-drop pipeline did not stop after iterator drop",
    );
    let reader = CountingRead::new(bytes, Arc::clone(&bytes_read));
    let reader = ElementReader::new(reader)
        .unwrap()
        .read_ahead(1)
        .decode_ahead(1);
    let mut blocks = reader.into_blocks_pipelined().unwrap();
    let _first = blocks.next();
    drop(blocks);

    let read = bytes_read.load(Relaxed);
    assert!(
        read < full_len,
        "early drop read the whole file: read {read}, full {full_len}"
    );
}

/// block_type() correctly classifies each block in a sorted PBF.
#[test]
fn block_type_classification() {
    use pbfhogg::BlockType;

    let dir = crate::common::test_scratch();
    let path = dir.path().join("generated.osm.pbf");
    write_test_pbf(&path);

    let reader = ElementReader::from_path(&path).unwrap();
    let mut types = Vec::new();
    for block_result in reader.into_blocks_pipelined().unwrap() {
        let block = block_result.unwrap();
        types.push(block.block_type());
    }

    // write_test_pbf creates 3 blocks: dense nodes, ways, relations
    assert_eq!(
        types,
        vec![BlockType::DenseNodes, BlockType::Ways, BlockType::Relations]
    );

    // Convenience methods
    assert!(BlockType::DenseNodes.is_nodes());
    assert!(BlockType::Nodes.is_nodes());
    assert!(!BlockType::Ways.is_nodes());
    assert!(BlockType::Ways.is_ways());
    assert!(BlockType::Relations.is_relations());
    assert!(!BlockType::Mixed.is_nodes());
}

/// `element_kinds` is the exact kind set where `block_type` is only a label:
/// an empty dense message in front of ways, a way group carrying a relation,
/// and dense beside plain node groups.
#[test]
fn element_kinds_is_exact_where_block_type_is_a_label() {
    use crate::common::groups::{Field, block};
    use pbfhogg::{BlockType, ElementKind};

    let cases: [(&str, Vec<u8>, BlockType, &[ElementKind]); 5] = [
        (
            "empty dense before ways",
            block(&[&[Field::Dense(&[]), Field::Ways(&[10])]]),
            BlockType::DenseNodes,
            &[ElementKind::Way],
        ),
        (
            "way group carrying a relation",
            block(&[&[Field::Ways(&[10]), Field::Relations(&[20])]]),
            BlockType::Ways,
            &[ElementKind::Way, ElementKind::Relation],
        ),
        (
            "dense beside plain nodes",
            block(&[&[Field::Dense(&[1])], &[Field::Nodes(&[2])]]),
            BlockType::Mixed,
            &[ElementKind::Node],
        ),
        (
            "empty dense only",
            block(&[&[Field::Dense(&[])]]),
            BlockType::DenseNodes,
            &[],
        ),
        (
            "relations",
            block(&[&[Field::Relations(&[20, 21])]]),
            BlockType::Relations,
            &[ElementKind::Relation],
        ),
    ];
    for (what, payload, label, expected) in cases {
        let block = pbfhogg::PrimitiveBlock::from_vec(payload).unwrap();
        assert_eq!(block.block_type(), label, "{what}: label");
        let kinds = block.element_kinds();
        assert_eq!(kinds.iter().collect::<Vec<_>>(), expected, "{what}");
        assert_eq!(kinds.len(), expected.len(), "{what}: len");
        assert_eq!(kinds.is_empty(), expected.is_empty(), "{what}: empty");
        let single = if expected.len() == 1 {
            Some(expected[0])
        } else {
            None
        };
        assert_eq!(kinds.single(), single, "{what}: single");
        let walked: Vec<ElementKind> = block
            .elements()
            .map(|e| match e {
                pbfhogg::Element::DenseNode(_) | pbfhogg::Element::Node(_) => ElementKind::Node,
                pbfhogg::Element::Way(_) => ElementKind::Way,
                pbfhogg::Element::Relation(_) => ElementKind::Relation,
                other => panic!("unexpected element {other:?}"),
            })
            .collect();
        for kind in [ElementKind::Node, ElementKind::Way, ElementKind::Relation] {
            assert_eq!(kinds.has(kind), walked.contains(&kind), "{what}: {kind}");
        }
    }
}

/// What a test [`pbfhogg::WayProjection`] records of one way.
#[derive(Debug, PartialEq)]
struct SeenWay {
    id: i64,
    ref_count: usize,
    refs: Vec<i64>,
    has_locations: bool,
    locations: Vec<(i128, i128)>,
    pins: Option<Vec<u8>>,
}

impl SeenWay {
    fn of_projected(way: &pbfhogg::ValidatedWay<'_>) -> Self {
        SeenWay {
            id: way.id(),
            ref_count: way.ref_count(),
            refs: way.refs().collect(),
            has_locations: way.has_node_locations(),
            locations: way
                .node_locations()
                .map(|l| (l.nano_lat_exact(), l.nano_lon_exact()))
                .collect(),
            pins: way.shared_node_pins().map(<[u8]>::to_vec),
        }
    }

    fn of_built(way: &pbfhogg::Way<'_>) -> Self {
        let refs: Vec<i64> = way.refs().collect();
        let locations: Vec<(i128, i128)> = way
            .node_locations()
            .map(|l| (l.nano_lat_exact(), l.nano_lon_exact()))
            .collect();
        SeenWay {
            id: way.id(),
            ref_count: refs.len(),
            has_locations: !locations.is_empty(),
            refs,
            locations,
            pins: way.shared_node_pins().map(<[u8]>::to_vec),
        }
    }
}

#[derive(Default)]
struct Recorder(Vec<SeenWay>);

impl pbfhogg::WayProjection for Recorder {
    fn way(&mut self, way: &pbfhogg::ValidatedWay<'_>) {
        self.0.push(SeenWay::of_projected(way));
    }
}

/// A sink outside the projection, to observe calls on a refused block.
struct Sink<'a>(&'a mut Vec<i64>);

impl pbfhogg::WayProjection for Sink<'_> {
    fn way(&mut self, way: &pbfhogg::ValidatedWay<'_>) {
        self.0.push(way.id());
    }
}

/// The way projection sees every way the built block's way walk yields, in
/// that order, with the same refs, framed locations and pin bytes, and a
/// `ref_count` equal to the decoded count, located or not.
#[test]
fn way_projection_matches_the_built_blocks_way_walk() {
    use crate::common::groups::located_ways_block;

    let payload = located_ways_block(
        &[
            &[
                (
                    10,
                    &[5, 3, 900],
                    &[(1, 2), (-4, 8), (100, -100)],
                    Some(&[0b101]),
                ),
                (11, &[], &[], None),
                (10, &[7; 9], &[], Some(&[])),
            ],
            &[],
            &[(12, &[1, 2], &[(0, 0), (3, 3)], None)],
        ],
        false,
    );
    let (recorder, block) =
        pbfhogg::PrimitiveBlock::from_vec_projecting(payload.clone(), Recorder::default()).unwrap();
    let walked: Vec<SeenWay> = block
        .groups()
        .flat_map(|g| g.ways())
        .map(|w| SeenWay::of_built(&w))
        .collect();
    assert_eq!(recorder.0, walked);
    assert_eq!(
        recorder.0.iter().map(|w| w.ref_count).collect::<Vec<_>>(),
        [3, 0, 9, 2]
    );
    assert_eq!(recorder.0[0].locations[0], (7 + 1000, -3 + 2000));
    assert_eq!(recorder.0[2].pins.as_deref(), Some(&[][..]));
    assert!(!recorder.0[2].has_locations);

    let plain = pbfhogg::PrimitiveBlock::from_vec(payload).unwrap();
    assert_eq!(plain.element_kinds(), block.element_kinds());
}

/// A block refused after some ways were projected returns the error
/// `from_vec` returns and no projection, though the hook already ran on the
/// ways before the refusal: a malformed way, and the string table's UTF-8,
/// judged after every group.
#[test]
fn way_projection_runs_on_a_prefix_of_a_refused_block() {
    use crate::common::groups::located_ways_block;

    let cases: [(&str, Vec<u8>, &[i64]); 2] = [
        (
            "location count disagrees with refs",
            located_ways_block(
                &[&[
                    (20, &[1], &[(0, 0)], None),
                    (21, &[1, 2], &[(0, 0)], None),
                    (22, &[1], &[], None),
                ]],
                false,
            ),
            &[20],
        ),
        (
            "invalid string table",
            located_ways_block(&[&[(30, &[1], &[], None)], &[(31, &[2], &[], None)]], true),
            &[30, 31],
        ),
    ];
    for (what, payload, seen) in cases {
        let expected = pbfhogg::PrimitiveBlock::from_vec(payload.clone())
            .err()
            .unwrap_or_else(|| panic!("{what}: from_vec accepted"));
        let mut ids = Vec::new();
        let err = pbfhogg::PrimitiveBlock::from_vec_projecting(payload, Sink(&mut ids))
            .err()
            .unwrap_or_else(|| panic!("{what}: projecting accepted"));
        assert_eq!(err.to_string(), expected.to_string(), "{what}");
        assert_eq!(ids, seen, "{what}");
    }
}

// ---------------------------------------------------------------------------
// par_map_reduce tests
// ---------------------------------------------------------------------------

/// par_map_reduce counts match sequential counts.
#[test]
fn par_map_reduce_count() {
    let dir = crate::common::test_scratch();
    let path = dir.path().join("generated.osm.pbf");
    write_test_pbf(&path);

    let sequential = collect_sequential(&path);
    let expected_nodes = sequential.iter().filter(|(t, _)| *t == 'n').count() as u64;
    let expected_ways = sequential.iter().filter(|(t, _)| *t == 'w').count() as u64;
    let expected_relations = sequential.iter().filter(|(t, _)| *t == 'r').count() as u64;

    let reader = ElementReader::from_path(&path).unwrap();
    let (nodes, ways, relations) = reader
        .par_map_reduce(
            |element| match element {
                Element::Node(_) | Element::DenseNode(_) => (1u64, 0u64, 0u64),
                Element::Way(_) => (0, 1, 0),
                Element::Relation(_) => (0, 0, 1),
                _ => (0, 0, 0),
            },
            || (0, 0, 0),
            |a, b| (a.0 + b.0, a.1 + b.1, a.2 + b.2),
        )
        .unwrap();

    assert_eq!(nodes, expected_nodes);
    assert_eq!(ways, expected_ways);
    assert_eq!(relations, expected_relations);
}

/// par_map_reduce collects the same set of element IDs as sequential (order may differ).
#[test]
fn par_map_reduce_collect_ids() {
    let dir = crate::common::test_scratch();
    let path = dir.path().join("generated.osm.pbf");
    write_test_pbf(&path);

    let mut expected = collect_sequential(&path);
    expected.sort();

    let reader = ElementReader::from_path(&path).unwrap();
    let mut actual: Vec<(char, i64)> = reader
        .par_map_reduce(
            |element| vec![element_id(&element)],
            Vec::new,
            |mut a, b| {
                a.extend(b);
                a
            },
        )
        .unwrap();
    actual.sort();

    assert_eq!(expected, actual);
}

// ---------------------------------------------------------------------------
// BlobReader seek tests
// ---------------------------------------------------------------------------

/// Seeking back to the start re-reads the first blob.
#[test]
fn blobreader_seek_to_start() {
    let dir = crate::common::test_scratch();
    let path = dir.path().join("generated.osm.pbf");
    write_test_pbf(&path);

    let mut reader = BlobReader::seekable_from_path(&path).unwrap();
    let first = reader.next().unwrap().unwrap();
    assert_eq!(first.get_type(), BlobType::OsmHeader);
    assert_eq!(first.offset(), Some(ByteOffset(0)));

    // Seek back to start
    reader.seek(ByteOffset(0)).unwrap();
    let first_again = reader.next().unwrap().unwrap();
    assert_eq!(first_again.get_type(), BlobType::OsmHeader);
    assert_eq!(first_again.offset(), Some(ByteOffset(0)));
}

/// blob_from_offset can random-access any blob by its recorded offset.
#[test]
fn blobreader_blob_from_offset() {
    let dir = crate::common::test_scratch();
    let path = dir.path().join("generated.osm.pbf");
    write_test_pbf(&path);

    // First pass: collect all blob types (as strings) and offsets
    let mut reader = BlobReader::seekable_from_path(&path).unwrap();
    let mut blobs_info: Vec<(String, ByteOffset)> = Vec::new();
    for blob in reader.by_ref() {
        let blob = blob.unwrap();
        blobs_info.push((blob.get_type().as_str().to_string(), blob.offset().unwrap()));
    }

    // Random access each blob by its offset
    for (expected_type, offset) in &blobs_info {
        let blob = reader.blob_from_offset(*offset).unwrap();
        assert_eq!(blob.get_type().as_str(), expected_type.as_str());
        assert_eq!(blob.offset(), Some(*offset));
    }
}

/// seek_raw with SeekFrom::Start(0) restarts; SeekFrom::End(0) reaches EOF.
#[test]
fn blobreader_seek_raw() {
    let dir = crate::common::test_scratch();
    let path = dir.path().join("generated.osm.pbf");
    write_test_pbf(&path);

    let mut reader = BlobReader::seekable_from_path(&path).unwrap();

    // Read first blob
    let _ = reader.next().unwrap().unwrap();

    // Seek back to start
    let pos = reader.seek_raw(SeekFrom::Start(0)).unwrap();
    assert_eq!(pos, 0);
    let blob = reader.next().unwrap().unwrap();
    assert_eq!(blob.get_type(), BlobType::OsmHeader);

    // Seek to end - next should return None (clean EOF)
    let end_pos = reader.seek_raw(SeekFrom::End(0)).unwrap();
    assert!(end_pos > 0);
    assert!(reader.next().is_none());
}

/// seek_raw success clears the sticky error state left by a previous failing
/// `next()`, so callers that recover by seeking past bad bytes can resume.
#[test]
fn blobreader_seek_raw_clears_error_state() {
    // Bytes layout: [good PBF | oversized blob header length].
    //  - The trailing 4 bytes claim a blob header of ~4 GB, tripping the
    //    MAX_BLOB_HEADER_SIZE guard once the good frames are consumed.
    //  - After the failure, `last_blob_ok = false` makes the reader sticky.
    //  - Seeking back to the start should reset the state and let
    //    iteration resume on the leading OSMHeader (an OSMHeader is only
    //    accepted as the first frame, so the junk cannot come first).
    let dir = crate::common::test_scratch();
    let good_path = dir.path().join("good.osm.pbf");
    write_test_pbf(&good_path);
    let mut bytes = std::fs::read(&good_path).unwrap();
    bytes.extend_from_slice(&[0xFFu8, 0xFF, 0xFF, 0xFF]); // claimed header length = 0xFFFFFFFF

    let mut reader = BlobReader::new(std::io::Cursor::new(bytes));

    // Consume the good frames until the HeaderTooBig error; reader becomes sticky.
    while let Ok(_blob) = reader.next().unwrap() {}
    assert!(reader.next().is_none(), "reader must stay dead until seek");

    // Seek back to the start; state must clear.
    reader.seek_raw(SeekFrom::Start(0)).unwrap();

    // Iteration resumes on the leading header.
    let blob = reader.next().unwrap().unwrap();
    assert_eq!(blob.get_type(), BlobType::OsmHeader);
}

/// Every repositioning method shares one recovery rule: a successful seek
/// after a failure resumes both `next` and `next_header_skip_blob`.
#[test]
fn every_blobreader_seek_resumes_a_failed_reader() {
    let dir = crate::common::test_scratch();
    let good_path = dir.path().join("good.osm.pbf");
    write_test_pbf(&good_path);
    let mut bytes = std::fs::read(&good_path).unwrap();
    bytes.extend_from_slice(&[0xFFu8, 0xFF, 0xFF, 0xFF]);

    let failed = || {
        let mut reader = BlobReader::new_seekable(std::io::Cursor::new(bytes.clone())).unwrap();
        while let Ok(_blob) = reader.next().unwrap() {}
        assert!(
            reader.next().is_none(),
            "reader must stay dead until a seek"
        );
        assert!(reader.next_header_skip_blob().is_none());
        reader
    };

    let mut reader = failed();
    reader.seek(ByteOffset(0)).unwrap();
    assert_eq!(
        reader.next().unwrap().unwrap().get_type(),
        BlobType::OsmHeader
    );

    let mut reader = failed();
    reader.seek(ByteOffset(0)).unwrap();
    let (header, offset) = reader.next_header_skip_blob().unwrap().unwrap();
    assert_eq!(header.blob_type(), BlobType::OsmHeader);
    assert_eq!(offset, Some(ByteOffset(0)));

    let mut reader = failed();
    reader.seek_raw(SeekFrom::Start(0)).unwrap();
    assert!(reader.next_header_skip_blob().unwrap().is_ok());

    let mut reader = failed();
    let blob = reader.blob_from_offset(ByteOffset(0)).unwrap();
    assert_eq!(blob.get_type(), BlobType::OsmHeader);
}

/// next_header_skip_blob scans all headers without decoding blob content.
#[test]
fn blobreader_next_header_skip_blob() {
    let dir = crate::common::test_scratch();
    let path = dir.path().join("generated.osm.pbf");
    write_test_pbf(&path);

    // Normal iteration: collect types (as strings) and offsets
    let reader = BlobReader::from_path(&path).unwrap();
    let mut expected: Vec<(String, Option<ByteOffset>)> = Vec::new();
    for blob in reader {
        let blob = blob.unwrap();
        expected.push((blob.get_type().as_str().to_string(), blob.offset()));
    }

    // Header-skip iteration: should match types and offsets without decoding
    let mut reader = BlobReader::seekable_from_path(&path).unwrap();
    let mut actual: Vec<(String, Option<ByteOffset>)> = Vec::new();
    while let Some(result) = reader.next_header_skip_blob() {
        let (header, offset) = result.unwrap();
        actual.push((header.blob_type().as_str().to_string(), offset));
    }

    assert_eq!(expected.len(), actual.len());
    for (e, a) in expected.iter().zip(actual.iter()) {
        assert_eq!(e.0, a.0, "blob types must match");
        assert_eq!(e.1, a.1, "offsets must match");
    }
}

// ---------------------------------------------------------------------------
// SeekableBlobReader: the seek contract over the positional file reader
// ---------------------------------------------------------------------------

/// A file of a header and four data frames (two of nodes, one of ways, one
/// of relations), and every frame's offset.
fn seekable_fixture(dir: &Path) -> (std::path::PathBuf, Vec<ByteOffset>) {
    let path = dir.join("seekable.osm.pbf");
    crate::common::write_many_block_pbf(&path, 2);
    let mut reader = BlobReader::seekable_from_path(&path).unwrap();
    let mut offsets = Vec::new();
    while let Some(next) = reader.next_header_skip_blob() {
        offsets.push(next.unwrap().1.unwrap());
    }
    assert_eq!(offsets.len(), 5, "the fixture's frames");
    (path, offsets)
}

fn file_len(path: &Path) -> u64 {
    std::fs::metadata(path).unwrap().len()
}

/// Header skips, whole frames and random access mix on one reader, and
/// `position` follows each without moving anything.
#[test]
fn seekable_reader_mixes_skips_reads_and_random_access() {
    let dir = crate::common::test_scratch();
    let (path, offsets) = seekable_fixture(dir.path());
    let mut reader = BlobReader::seekable_from_path(&path).unwrap();

    let (header, at) = reader.next_header_skip_blob().unwrap().unwrap();
    assert_eq!(header.blob_type(), BlobType::OsmHeader);
    assert_eq!(at, Some(offsets[0]));
    assert_eq!(reader.position(), offsets[1]);
    let blob = reader.next().unwrap().unwrap();
    assert_eq!(blob.offset(), Some(offsets[1]));
    assert_eq!(reader.position(), offsets[2]);
    assert_eq!(reader.position(), offsets[2], "position moves nothing");

    let header = reader.blob_from_offset(offsets[0]).unwrap();
    assert_eq!(header.get_type(), BlobType::OsmHeader);
    let (_, at) = reader.next_header_skip_blob().unwrap().unwrap();
    assert_eq!(at, Some(offsets[1]));
    assert_eq!(reader.next().unwrap().unwrap().offset(), Some(offsets[2]));
}

/// A seek whose target no file offset can take is refused and changes
/// nothing: the walk goes on from where it stood.
#[test]
fn a_refused_seek_leaves_the_reader_as_it_was() {
    let dir = crate::common::test_scratch();
    let (path, offsets) = seekable_fixture(dir.path());
    let mut reader = BlobReader::seekable_from_path(&path).unwrap();
    reader.next_header_skip_blob().unwrap().unwrap();
    reader.next_header_skip_blob().unwrap().unwrap();

    let before = i64::try_from(reader.position().0).unwrap();
    for target in [
        SeekFrom::Current(-before - 1),
        SeekFrom::End(i64::MIN),
        SeekFrom::Start(u64::MAX),
    ] {
        let err = reader.seek_raw(target).unwrap_err();
        assert!(
            matches!(err.kind(), pbfhogg::ErrorKind::Io(e) if e.kind() == std::io::ErrorKind::InvalidInput),
            "{target:?}: {err}"
        );
        assert_eq!(reader.position(), offsets[2]);
    }
    let (_, at) = reader.next_header_skip_blob().unwrap().unwrap();
    assert_eq!(at, Some(offsets[2]));
}

/// After a clean end, a rewind reads the file again from its header.
#[test]
fn a_rewind_after_the_clean_end_reads_the_file_again() {
    let dir = crate::common::test_scratch();
    let (path, offsets) = seekable_fixture(dir.path());
    let mut reader = BlobReader::seekable_from_path(&path).unwrap();
    assert_eq!(reader.by_ref().count(), offsets.len());
    assert!(reader.next().is_none());

    reader.seek(ByteOffset(0)).unwrap();
    let again: Vec<_> = reader.by_ref().map(|blob| blob.unwrap().offset()).collect();
    assert_eq!(again, offsets.iter().copied().map(Some).collect::<Vec<_>>());
}

/// A seek past the captured end reads as the end, and `End(0)` lands there.
#[test]
fn a_seek_past_the_end_reads_as_the_end() {
    let dir = crate::common::test_scratch();
    let (path, _) = seekable_fixture(dir.path());
    let len = file_len(&path);
    let mut reader = BlobReader::seekable_from_path(&path).unwrap();

    assert_eq!(
        reader.seek_raw(SeekFrom::Start(len + 100)).unwrap(),
        len + 100
    );
    assert!(reader.next().is_none());
    assert!(reader.next_header_skip_blob().is_none());
    assert_eq!(reader.position(), ByteOffset(len + 100));

    assert_eq!(reader.seek_raw(SeekFrom::End(0)).unwrap(), len);
    assert!(reader.next().is_none());

    // Bytes appended over a target past the captured size are not read
    // there: the target reads as the end. (At the captured end itself the
    // same bytes are the growth refusal, `a_seek_observes_the_end_again`.)
    {
        use std::io::Write as _;
        let mut file = std::fs::OpenOptions::new()
            .append(true)
            .open(&path)
            .unwrap();
        file.write_all(&[0, 0, 0, 9, 1, 2, 3, 4, 5, 6, 7, 8])
            .unwrap();
    }
    reader.seek_raw(SeekFrom::Start(len + 4)).unwrap();
    assert!(
        reader.next().is_none(),
        "nothing past the captured size is read"
    );
}

/// A seek observes the end again, so a file that changed size after the
/// clean end is seen: `End(0)` past a shrink and `Current(0)` before growth
/// are both refused at the input.
#[test]
fn a_seek_observes_the_end_again() {
    let dir = crate::common::test_scratch();
    let (path, _) = seekable_fixture(dir.path());
    let len = file_len(&path);

    let mut reader = BlobReader::seekable_from_path(&path).unwrap();
    while reader.next_header_skip_blob().is_some() {}
    std::fs::OpenOptions::new()
        .write(true)
        .open(&path)
        .unwrap()
        .set_len(len - 10)
        .unwrap();
    assert!(reader.next().is_none(), "the end, once latched, is kept");
    reader.seek_raw(SeekFrom::End(0)).unwrap();
    let shrank = reader.next().unwrap().unwrap_err();
    assert!(
        shrank.to_string().contains("shrank"),
        "a shrink is refused: {shrank}"
    );

    let grown = dir.path().join("grown");
    std::fs::create_dir(&grown).unwrap();
    let (path, _) = seekable_fixture(&grown);
    let mut reader = BlobReader::seekable_from_path(&path).unwrap();
    while reader.next_header_skip_blob().is_some() {}
    {
        use std::io::Write as _;
        let mut file = std::fs::OpenOptions::new()
            .append(true)
            .open(&path)
            .unwrap();
        file.write_all(&[0, 0, 0, 9, 1, 2, 3, 4]).unwrap();
    }
    reader.seek_raw(SeekFrom::Current(0)).unwrap();
    let grew = reader.next().unwrap().unwrap_err();
    assert!(
        grew.to_string().contains("past its reported size"),
        "growth is refused: {grew}"
    );
}

/// A frame whose envelope fails ends the walk; `Current(0)` clears the
/// failure where the read left the reader, past that frame, and the walk
/// goes on with the next one.
#[test]
fn current_after_a_failed_frame_resumes_after_it() {
    let dir = crate::common::test_scratch();
    let (path, offsets) = seekable_fixture(dir.path());
    let mut bytes = std::fs::read(&path).unwrap();
    // The second data frame's payload, garbage from its first byte.
    let start = usize::try_from(offsets[2].0).unwrap();
    let header_len = usize::try_from(u32::from_be_bytes(
        bytes[start..start + 4].try_into().unwrap(),
    ))
    .unwrap();
    let payload = start + 4 + header_len;
    let end = usize::try_from(offsets[3].0).unwrap();
    bytes[payload..end].fill(0xFF);
    std::fs::write(&path, &bytes).unwrap();

    let mut reader = BlobReader::seekable_from_path(&path).unwrap();
    reader.next().unwrap().unwrap();
    reader.next().unwrap().unwrap();
    let failed = reader.next().unwrap().unwrap_err();
    assert!(
        reader.next().is_none(),
        "the walk stays ended after: {failed}"
    );
    assert_eq!(reader.position(), offsets[3]);
    assert_eq!(reader.seek_raw(SeekFrom::Current(0)).unwrap(), offsets[3].0);
    assert_eq!(reader.next().unwrap().unwrap().offset(), Some(offsets[3]));
}

/// Refusing a FIFO never connects to a writer waiting on it: the writer is
/// still waiting after the refusal, so the feeder reports it was never fed.
/// (A feeder that had not reached its open yet passes this too, so the test
/// can miss a regression but never fails spuriously; the deterministic case
/// is the swap in `blob.rs`, `a_path_swapped_after_anchoring_is_not_read`.)
#[cfg(target_os = "linux")]
#[test]
fn refusing_a_fifo_leaves_its_writer_waiting() {
    let dir = crate::common::test_scratch();
    let fifo = crate::common::make_fifo(dir.path(), "fed.pbf");
    let _bound = pbfhogg_test_scratch::HangBound::arm(
        pbfhogg::TEST_HANG_BOUND,
        pbfhogg::TEST_HANG_REPORT_GRACE,
        "the seekable open waited on a FIFO",
    );
    let feeder = crate::common::FifoFeeder::start(&fifo, b"never read".to_vec());
    let err = BlobReader::seekable_from_path(&fifo).unwrap_err();
    assert!(
        matches!(err.kind(), pbfhogg::ErrorKind::InvalidArgument { .. }),
        "{err}"
    );
    assert!(
        matches!(feeder.finish(), crate::common::Fed::Unfed),
        "the refusal connected to the FIFO's writer"
    );
}

/// The seekable constructor reads only a regular file: a FIFO is refused
/// without waiting for a writer, and a directory is refused too.
#[cfg(unix)]
#[test]
fn the_seekable_reader_refuses_what_is_not_a_regular_file() {
    let dir = crate::common::test_scratch();
    let fifo = crate::common::make_fifo(dir.path(), "in.pbf");
    let _bound = pbfhogg_test_scratch::HangBound::arm(
        pbfhogg::TEST_HANG_BOUND,
        pbfhogg::TEST_HANG_REPORT_GRACE,
        "the seekable open waited on a FIFO with no writer",
    );
    for path in [fifo.as_path(), dir.path()] {
        let err = BlobReader::seekable_from_path(path).unwrap_err();
        assert!(
            matches!(err.kind(), pbfhogg::ErrorKind::InvalidArgument { .. }),
            "{}: {err}",
            path.display()
        );
    }
}

// ---------------------------------------------------------------------------
// Header accessor tests
// ---------------------------------------------------------------------------

/// Write a PBF with Sort.Type_then_ID and verify header().is_sorted().
fn write_sorted_pbf(path: &Path) {
    let file = std::fs::File::create(path).unwrap();
    let mut writer = PbfWriter::new(file, Compression::default());

    let header = pbfhogg::write::HeaderBuilder::new()
        .bbox(9.0, 54.0, 13.0, 58.0)
        .sorted()
        .build()
        .unwrap();
    writer.write_header(&header).unwrap();

    let mut bb = BlockBuilder::new();
    bb.add_node(
        1,
        550_000_000,
        120_000_000,
        std::iter::empty::<(&str, &str)>(),
        None,
    );
    bb.add_node(
        2,
        560_000_000,
        130_000_000,
        std::iter::empty::<(&str, &str)>(),
        None,
    );
    bb.add_node(
        3,
        570_000_000,
        140_000_000,
        std::iter::empty::<(&str, &str)>(),
        None,
    );
    writer
        .write_primitive_block(bb.take().unwrap().unwrap())
        .unwrap();

    writer.flush().unwrap();
}

/// ElementReader exposes the parsed header via header().
#[test]
fn header_accessor() {
    let dir = crate::common::test_scratch();
    let path = dir.path().join("generated.osm.pbf");
    write_test_pbf(&path);

    let reader = ElementReader::from_path(&path).unwrap();
    let header = reader.header();

    // write_test_pbf sets bbox to (9.0, 54.0, 13.0, 58.0)
    let bbox = header.bbox().unwrap();
    assert!((bbox.left - 9.0).abs() < 1e-6);
    assert!((bbox.bottom - 54.0).abs() < 1e-6);

    // writing_program is "pbfhogg/<version>"
    assert_eq!(
        header.writing_program(),
        Some(concat!("pbfhogg/", env!("CARGO_PKG_VERSION")))
    );
}

/// header().is_sorted() returns true when Sort.Type_then_ID is set.
#[test]
fn header_is_sorted_true() {
    let dir = crate::common::test_scratch();
    let path = dir.path().join("sorted.osm.pbf");
    write_sorted_pbf(&path);

    let reader = ElementReader::from_path(&path).unwrap();
    assert!(reader.header().is_sorted());
}

/// header().is_sorted() returns false when Sort.Type_then_ID is absent.
#[test]
fn header_is_sorted_false() {
    let dir = crate::common::test_scratch();
    let path = dir.path().join("unsorted.osm.pbf");
    write_test_pbf(&path);

    let reader = ElementReader::from_path(&path).unwrap();
    assert!(!reader.header().is_sorted());
}

/// Elements are still delivered correctly after header is consumed at construction.
#[test]
fn header_consumed_elements_still_work() {
    let dir = crate::common::test_scratch();
    let path = dir.path().join("generated.osm.pbf");
    write_sorted_pbf(&path);

    let reader = ElementReader::from_path(&path).unwrap();
    assert!(reader.header().is_sorted());

    let mut count = 0u64;
    reader
        .for_each(|_element| {
            count += 1;
        })
        .unwrap();

    assert_eq!(count, 3); // 3 nodes from write_sorted_pbf
}

/// Sorted PBF iterates without assertion failure (nodes in ascending ID order).
#[test]
fn sorted_pbf_no_assertion_failure() {
    let dir = crate::common::test_scratch();
    let path = dir.path().join("sorted.osm.pbf");
    write_sorted_pbf(&path);

    // for_each path
    let reader = ElementReader::from_path(&path).unwrap();
    reader.for_each(|_| {}).unwrap();

    // for_each_pipelined path
    let reader = ElementReader::from_path(&path).unwrap();
    reader.for_each_pipelined(|_| {}).unwrap();
}

/// A file whose header declares Sort.Type_then_ID while its nodes are out of
/// order is untrusted input, not a broken invariant: the reader delivers its
/// elements in file order on both paths and leaves the order to the caller
/// whose answer depends on it (time-filter, apply-changes and the others
/// refuse it as `Unsorted`). It used to `debug_assert` on it, which panicked
/// debug builds on a lying file and checked nothing in release.
#[test]
fn sorted_flag_but_unsorted_nodes_is_delivered_in_file_order() {
    let dir = crate::common::test_scratch();
    let path = dir.path().join("liar.osm.pbf");

    // Write a PBF that declares Sort.Type_then_ID but has nodes out of order
    let file = std::fs::File::create(&path).unwrap();
    let mut writer = PbfWriter::new(file, Compression::default());

    let header = pbfhogg::write::HeaderBuilder::new()
        .sorted()
        .build()
        .unwrap();
    writer.write_header(&header).unwrap();

    let mut bb = BlockBuilder::new();
    bb.add_node(
        100,
        550_000_000,
        120_000_000,
        std::iter::empty::<(&str, &str)>(),
        None,
    );
    bb.add_node(
        50,
        560_000_000,
        130_000_000,
        std::iter::empty::<(&str, &str)>(),
        None,
    ); // out of order!
    writer
        .write_primitive_block(bb.take().unwrap().unwrap())
        .unwrap();

    writer.flush().unwrap();

    let id = |e: Element<'_>| match e {
        Element::DenseNode(n) => n.id(),
        Element::Node(n) => n.id(),
        _ => 0,
    };
    let mut sequential = Vec::new();
    ElementReader::from_path(&path)
        .unwrap()
        .for_each(|e| sequential.push(id(e)))
        .unwrap();
    let mut pipelined = Vec::new();
    ElementReader::from_path(&path)
        .unwrap()
        .for_each_pipelined(|e| pipelined.push(id(e)))
        .unwrap();
    assert_eq!(sequential, vec![100, 50]);
    assert_eq!(pipelined, vec![100, 50]);
}

// ---------------------------------------------------------------------------
// BlobFilter conservative pass-through on non-indexed PBFs
// ---------------------------------------------------------------------------
//
// `should_skip_blob` in `crates/lib/src/read/pipeline.rs:20-33` short-circuits to
// `false` (do not skip) when `blob.index()` is `None`. The doc comment
// calls this out: "Blobs without indexdata or tagdata always pass
// through (conservative)." The consequence is that a filter like
// `BlobFilter::only_ways()` skips node blobs on an indexed PBF but
// does NOT on a non-indexed one - every blob is decompressed and every
// element is delivered to the caller's closure.
//
// The element-level delivery path does not apply any element-type
// filter downstream of the pipeline, so on non-indexed input an
// only_ways filter will silently hand the caller every element type.
// That's the contract these tests pin.

#[test]
fn blobfilter_only_ways_skips_node_blobs_on_indexed_input() {
    let dir = crate::common::test_scratch();
    let path = dir.path().join("indexed.osm.pbf");
    crate::common::write_test_pbf_sorted(
        &path,
        &crate::common::generate_nodes(10, 1),
        &crate::common::generate_ways(5, 1_000, 2, 1),
        &[],
    );
    crate::common::assert_indexed(&path);

    let reader = ElementReader::from_path(&path)
        .unwrap()
        .with_blob_filter(BlobFilter::only_ways());

    let mut saw_nodes = 0u64;
    let mut saw_ways = 0u64;
    reader
        .for_each_pipelined(|element| match element {
            Element::Node(_) | Element::DenseNode(_) => saw_nodes += 1,
            Element::Way(_) => saw_ways += 1,
            _ => {}
        })
        .unwrap();

    assert_eq!(
        saw_nodes, 0,
        "only_ways filter must skip node blobs on indexed input"
    );
    assert_eq!(
        saw_ways, 5,
        "only_ways filter must deliver all ways on indexed input"
    );
}

#[test]
fn blobfilter_only_ways_passes_through_on_non_indexed_input() {
    let dir = crate::common::test_scratch();
    let path = dir.path().join("non_indexed.osm.pbf");
    crate::common::write_test_pbf_non_indexed(
        &path,
        &crate::common::generate_nodes(10, 1),
        &crate::common::generate_ways(5, 1_000, 2, 1),
        &[],
    );
    crate::common::assert_non_indexed(&path);

    let reader = ElementReader::from_path(&path)
        .unwrap()
        .with_blob_filter(BlobFilter::only_ways());

    let mut saw_nodes = 0u64;
    let mut saw_ways = 0u64;
    reader
        .for_each_pipelined(|element| match element {
            Element::Node(_) | Element::DenseNode(_) => saw_nodes += 1,
            Element::Way(_) => saw_ways += 1,
            _ => {}
        })
        .unwrap();

    // Node blobs are NOT skipped because the filter's blob-level
    // decision requires indexdata. All 10 nodes reach the closure.
    assert_eq!(
        saw_nodes, 10,
        "BlobFilter on non-indexed input must NOT drop node blobs - callers get every element"
    );
    assert_eq!(saw_ways, 5, "ways still delivered");
}

// ---------------------------------------------------------------------------
// Reader-level tolerance contract (`reference/truncation-handling.md`):
// 0-3 leftover bytes of an incomplete next-frame length prefix after a
// complete previous frame is shape 1 - the reader returns `Ok(None)`,
// equivalent to a clean cut at the frame boundary. The `cli_truncation_sweep`
// integration test only pins no-panic at the command level for shape 1
// because some commands (sort) may legitimately reject a partial-input
// file even when the reader's tolerance contract holds. These unit tests
// pin the reader contract directly.
// ---------------------------------------------------------------------------

#[test]
fn trailing_partial_length_prefix_returns_ok_none() {
    let dir = crate::common::test_scratch();
    let path = dir.path().join("good.osm.pbf");
    write_test_pbf(&path);
    let good_bytes = std::fs::read(&path).unwrap();

    // For each tail byte count in 0..=3, append that many garbage
    // bytes to the complete file and expect the reader to iterate
    // every original blob then return Ok(None). 0 bytes (the
    // unmodified file) establishes the baseline; 1-3 bytes pin the
    // documented tolerance.
    for tail in 0..=3 {
        let mut bytes = good_bytes.clone();
        bytes.extend(std::iter::repeat_n(0xAAu8, tail));

        let mut reader = BlobReader::new(std::io::Cursor::new(bytes));
        let mut blob_count = 0;
        loop {
            match reader.next() {
                Some(Ok(_)) => blob_count += 1,
                Some(Err(e)) => panic!(
                    "reader must tolerate {tail} trailing bytes per the \
                     truncation reference doc; got Err: {e:?}"
                ),
                None => break,
            }
        }
        assert!(
            blob_count >= 1,
            "fixture must contain at least one blob (got {blob_count})"
        );
    }
}

#[test]
fn trailing_partial_length_prefix_4_bytes_is_committed_frame() {
    // 4 bytes is exactly a complete length prefix; that's NOT shape 1
    // anymore - the reader is committed to a frame and must hard-error
    // because the declared header bytes don't follow.
    let dir = crate::common::test_scratch();
    let path = dir.path().join("good.osm.pbf");
    write_test_pbf(&path);
    let good_bytes = std::fs::read(&path).unwrap();

    let mut bytes = good_bytes.clone();
    bytes.extend_from_slice(&[0x00, 0x00, 0x00, 0x10]); // claims 16-byte header

    let mut reader = BlobReader::new(std::io::Cursor::new(bytes));
    let mut errored = false;
    loop {
        match reader.next() {
            Some(Ok(_)) => {}
            Some(Err(_)) => {
                errored = true;
                break;
            }
            None => break,
        }
    }
    assert!(
        errored,
        "4 trailing bytes (a complete length prefix declaring N>0 \
         header bytes that don't follow) is shape 2, must hard-error"
    );
}

/// A second header is refused at framing, including on a non-seekable Read
/// and after seeking. No decoder may silently discard its feature claims.
#[test]
fn non_leading_headers_are_refused_by_all_streaming_read_paths() {
    let dir = crate::common::test_scratch();
    let good = dir.path().join("good.osm.pbf");
    write_test_pbf(&good);
    let bytes = std::fs::read(&good).unwrap();
    let frames = crate::common::adversarial::locate_blobs(&bytes);
    let header = &bytes[..frames[0].blob_end];
    for insertion in [frames[0].blob_end, bytes.len()] {
        let mut doubled = bytes[..insertion].to_vec();
        doubled.extend_from_slice(header);
        doubled.extend_from_slice(&bytes[insertion..]);
        let bad = dir.path().join(format!("header-at-{insertion}.osm.pbf"));
        std::fs::write(&bad, &doubled).unwrap();
        let expected = "a second OSMHeader blob";

        let mut raw = BlobReader::new(Cursor::new(doubled.clone()));
        let err = raw.try_for_each(|blob| blob.map(|_| ())).unwrap_err();
        assert!(err.to_string().contains(expected));
        assert!(raw.next().is_none());

        let mut seekable = BlobReader::new_seekable(Cursor::new(doubled)).unwrap();
        seekable
            .seek_raw(SeekFrom::Start(insertion as u64))
            .unwrap();
        let err = seekable.next_header_skip_blob().unwrap().unwrap_err();
        assert!(err.to_string().contains(expected));
        seekable.seek_raw(SeekFrom::Start(0)).unwrap();
        assert_eq!(
            seekable.next().unwrap().unwrap().get_type(),
            BlobType::OsmHeader
        );

        let err = ElementReader::from_path(&bad)
            .unwrap()
            .for_each(|_| {})
            .unwrap_err();
        assert!(err.to_string().contains(expected));
        let err = ElementReader::from_path(&bad)
            .unwrap()
            .for_each_pipelined(|_| {})
            .unwrap_err();
        assert!(err.to_string().contains(expected));
        let err = ElementReader::from_path(&bad)
            .unwrap()
            .par_map_reduce(|_| 1_usize, || 0_usize, |a, b| a + b)
            .unwrap_err();
        assert!(err.to_string().contains(expected));
    }
}

/// The construction position leads an embedded stream; later seeks retain it.
#[test]
fn seekable_reader_accepts_a_header_at_its_nonzero_construction_position() {
    let dir = crate::common::test_scratch();
    let good = dir.path().join("embedded.osm.pbf");
    write_test_pbf(&good);
    let bytes = std::fs::read(&good).unwrap();
    let frames = crate::common::adversarial::locate_blobs(&bytes);
    let header = &bytes[..frames[0].blob_end];
    let origin = header.len() as u64;
    let later_header = origin + bytes.len() as u64;
    let mut embedded = header.to_vec();
    embedded.extend_from_slice(&bytes);
    embedded.extend_from_slice(header);

    for header_only in [false, true] {
        let mut cursor = Cursor::new(embedded.clone());
        cursor.set_position(origin);
        let mut reader = BlobReader::new_seekable(cursor).unwrap();
        let mut count = 0;
        loop {
            let result = if header_only {
                reader.next_header_skip_blob().map(|r| r.map(|_| ()))
            } else {
                reader.next().map(|r| {
                    r.map(|blob| {
                        if count == 0 {
                            assert_eq!(blob.get_type(), BlobType::OsmHeader);
                            assert_eq!(blob.offset(), Some(ByteOffset(origin)));
                        }
                    })
                })
            };
            match result.unwrap() {
                Ok(()) => count += 1,
                Err(err) => {
                    assert_eq!(count, frames.len());
                    assert!(err.to_string().contains("a second OSMHeader blob"));
                    break;
                }
            }
        }
        assert!(reader.next().is_none());
        reader.seek_raw(SeekFrom::Start(origin)).unwrap();
        assert_eq!(
            reader.next().unwrap().unwrap().get_type(),
            BlobType::OsmHeader
        );
        reader.seek_raw(SeekFrom::Start(later_header)).unwrap();
        let err = reader.next_header_skip_blob().unwrap().unwrap_err();
        assert!(err.to_string().contains("a second OSMHeader blob"));
        // Even an earlier header at absolute zero is outside this PBF stream.
        reader.seek_raw(SeekFrom::Start(0)).unwrap();
        let err = reader.next().unwrap().unwrap_err();
        assert!(err.to_string().contains("a second OSMHeader blob"));
    }
}
