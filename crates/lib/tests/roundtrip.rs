//! Round-trip tests: write PBF → read back → verify.
#![allow(
    clippy::unwrap_used,
    clippy::cognitive_complexity,
    clippy::too_many_lines
)]

use pbfhogg::write::{BlockBuilder, MemberData, Metadata, PbfWriter};
use pbfhogg::{BlobDecode, BlobReader, Compression, Element, MemberId};
use std::io::Cursor;

/// Write a PBF with known nodes (all with metadata), read back, verify every field.
#[test]
fn roundtrip_dense_nodes_with_metadata() {
    let mut buf = Vec::new();

    // Write
    {
        let mut writer = PbfWriter::new(&mut buf, Compression::default());

        let header_bytes = pbfhogg::write::HeaderBuilder::new()
            .bbox(9.0, 54.0, 13.0, 58.0)
            .replication_timestamp(1_700_000_000)
            .replication_sequence_number(42)
            .replication_base_url("https://example.com/replication")
            .build()
            .unwrap();
        writer.write_header(&header_bytes).unwrap();

        let mut bb = BlockBuilder::new();

        // Node 1: with tags and metadata
        bb.add_node(
            1001,
            556_789_000, // 55.6789°
            126_543_000, // 12.6543°
            [("name", "TestNode"), ("highway", "bus_stop")],
            Some(&Metadata {
                version: 3,
                timestamp: 1_700_000_000,
                changeset: 12345,
                uid: 42,
                user: "testuser",
                visible: true,
            }),
        );

        // Node 2: tagless, with metadata
        bb.add_node(
            2002,
            570_000_000,
            100_000_000,
            std::iter::empty::<(&str, &str)>(),
            Some(&Metadata {
                version: 1,
                timestamp: 1_600_000_000,
                changeset: 9999,
                uid: 7,
                user: "mapper",
                visible: true,
            }),
        );

        // Node 3: southern/western hemisphere, with metadata
        bb.add_node(
            3003,
            -335_000_000,
            -580_000_000,
            [("natural", "tree")],
            Some(&Metadata {
                version: 2,
                timestamp: 1_500_000_000,
                changeset: 5555,
                uid: 100,
                user: "botanist",
                visible: true,
            }),
        );

        let block_bytes = bb.take().unwrap().unwrap();
        writer.write_primitive_block(block_bytes).unwrap();
        writer.flush().unwrap();
    }

    // Read back
    let reader = BlobReader::new(Cursor::new(&buf));
    let blobs: Vec<_> = reader.map(|b| b.unwrap()).collect();
    assert_eq!(blobs.len(), 2, "expected header + 1 data blob");

    // Verify header
    let header = match blobs[0].decode().unwrap() {
        BlobDecode::OsmHeader(h) => h,
        _ => panic!("expected OsmHeader"),
    };

    let bbox = header.bbox().unwrap();
    assert!((bbox.left - 9.0).abs() < 1e-6);
    assert!((bbox.bottom - 54.0).abs() < 1e-6);
    assert!((bbox.right - 13.0).abs() < 1e-6);
    assert!((bbox.top - 58.0).abs() < 1e-6);
    assert_eq!(header.osmosis_replication_timestamp(), Some(1_700_000_000));
    assert_eq!(header.osmosis_replication_sequence_number(), Some(42));
    assert_eq!(
        header.osmosis_replication_base_url(),
        Some("https://example.com/replication")
    );
    assert_eq!(
        header.writing_program(),
        Some(concat!("pbfhogg/", env!("CARGO_PKG_VERSION")))
    );

    let features: Vec<&str> = header
        .required_features()
        .iter()
        .map(String::as_str)
        .collect();
    assert!(features.contains(&"OsmSchema-V0.6"));
    assert!(features.contains(&"DenseNodes"));

    // Verify data block
    let prim = match blobs[1].decode().unwrap() {
        BlobDecode::OsmData(p) => p,
        _ => panic!("expected OsmData"),
    };

    let elements: Vec<_> = prim.elements().collect();
    assert_eq!(elements.len(), 3, "expected 3 dense nodes");

    // Node 1
    match &elements[0] {
        Element::DenseNode(dn) => {
            assert_eq!(dn.id(), 1001);
            assert_eq!(dn.decimicro_lat().unwrap(), 556_789_000);
            assert_eq!(dn.decimicro_lon().unwrap(), 126_543_000);
            let tags: Vec<_> = dn.tags().collect();
            assert_eq!(tags.len(), 2);
            assert_eq!(tags[0], ("name", "TestNode"));
            assert_eq!(tags[1], ("highway", "bus_stop"));
            let info = dn.info().unwrap();
            assert_eq!(info.version(), 3);
            assert_eq!(info.uid(), 42);
            assert_eq!(info.user().unwrap(), "testuser");
        }
        _ => panic!("expected DenseNode"),
    }

    // Node 2 - tagless
    match &elements[1] {
        Element::DenseNode(dn) => {
            assert_eq!(dn.id(), 2002);
            assert_eq!(dn.decimicro_lat().unwrap(), 570_000_000);
            assert_eq!(dn.decimicro_lon().unwrap(), 100_000_000);
            let tags: Vec<_> = dn.tags().collect();
            assert_eq!(tags.len(), 0);
            let info = dn.info().unwrap();
            assert_eq!(info.version(), 1);
            assert_eq!(info.uid(), 7);
        }
        _ => panic!("expected DenseNode"),
    }

    // Node 3 - southern/western hemisphere
    match &elements[2] {
        Element::DenseNode(dn) => {
            assert_eq!(dn.id(), 3003);
            assert_eq!(dn.decimicro_lat().unwrap(), -335_000_000);
            assert_eq!(dn.decimicro_lon().unwrap(), -580_000_000);
            let tags: Vec<_> = dn.tags().collect();
            assert_eq!(tags.len(), 1);
            assert_eq!(tags[0], ("natural", "tree"));
            let info = dn.info().unwrap();
            assert_eq!(info.version(), 2);
            assert_eq!(info.uid(), 100);
        }
        _ => panic!("expected DenseNode"),
    }
}

/// Write nodes without any metadata, read back, verify.
#[test]
fn roundtrip_dense_nodes_no_metadata() {
    let mut buf = Vec::new();
    {
        let mut writer = PbfWriter::new(&mut buf, Compression::default());
        let header = pbfhogg::write::HeaderBuilder::new().build().unwrap();
        writer.write_header(&header).unwrap();

        let mut bb = BlockBuilder::new();
        bb.add_node(1, 100_000_000, 200_000_000, [("k", "v")], None);
        bb.add_node(
            2,
            -100_000_000,
            -200_000_000,
            std::iter::empty::<(&str, &str)>(),
            None,
        );
        let bytes = bb.take().unwrap().unwrap();
        writer.write_primitive_block(bytes).unwrap();
        writer.flush().unwrap();
    }

    let reader = BlobReader::new(Cursor::new(&buf));
    let blobs: Vec<_> = reader.map(|b| b.unwrap()).collect();

    let prim = match blobs[1].decode().unwrap() {
        BlobDecode::OsmData(p) => p,
        _ => panic!("expected OsmData"),
    };

    let elements: Vec<_> = prim.elements().collect();
    assert_eq!(elements.len(), 2);

    match &elements[0] {
        Element::DenseNode(dn) => {
            assert_eq!(dn.id(), 1);
            assert_eq!(dn.decimicro_lat().unwrap(), 100_000_000);
            assert_eq!(dn.decimicro_lon().unwrap(), 200_000_000);
            let tags: Vec<_> = dn.tags().collect();
            assert_eq!(tags[0], ("k", "v"));
        }
        _ => panic!("expected DenseNode"),
    }

    match &elements[1] {
        Element::DenseNode(dn) => {
            assert_eq!(dn.id(), 2);
            assert_eq!(dn.decimicro_lat().unwrap(), -100_000_000);
            assert_eq!(dn.decimicro_lon().unwrap(), -200_000_000);
            let tags: Vec<_> = dn.tags().collect();
            assert_eq!(tags.len(), 0);
        }
        _ => panic!("expected DenseNode"),
    }
}

/// Write a PBF with ways, read it back, verify.
#[test]
fn roundtrip_ways() {
    let mut buf = Vec::new();
    {
        let mut writer = PbfWriter::new(&mut buf, Compression::default());
        let header = pbfhogg::write::HeaderBuilder::new().build().unwrap();
        writer.write_header(&header).unwrap();

        let mut bb = BlockBuilder::new();
        bb.add_way(
            5001,
            [("highway", "residential"), ("name", "Main St")],
            &[100, 200, 300, 400],
            Some(&Metadata {
                version: 1,
                timestamp: 1_600_000_000,
                changeset: 9999,
                uid: 7,
                user: "mapper",
                visible: true,
            }),
        );
        bb.add_way(
            5002,
            [("building", "yes")],
            &[500, 501, 502, 500], // closed way
            None,
        );

        let block_bytes = bb.take().unwrap().unwrap();
        writer.write_primitive_block(block_bytes).unwrap();
        writer.flush().unwrap();
    }

    let reader = BlobReader::new(Cursor::new(&buf));
    let blobs: Vec<_> = reader.map(|b| b.unwrap()).collect();
    assert_eq!(blobs.len(), 2);

    let prim = match blobs[1].decode().unwrap() {
        BlobDecode::OsmData(p) => p,
        _ => panic!("expected OsmData"),
    };

    let elements: Vec<_> = prim.elements().collect();
    assert_eq!(elements.len(), 2);

    match &elements[0] {
        Element::Way(w) => {
            assert_eq!(w.id(), 5001);
            let tags: Vec<_> = w.tags().collect();
            assert_eq!(tags.len(), 2);
            assert_eq!(tags[0], ("highway", "residential"));
            assert_eq!(tags[1], ("name", "Main St"));
            let refs: Vec<_> = w.refs().collect();
            assert_eq!(refs, vec![100, 200, 300, 400]);
            let info = w.info();
            assert_eq!(info.version(), Some(1));
            assert_eq!(info.changeset(), Some(9999));
            assert_eq!(info.uid(), Some(7));
            assert_eq!(info.user().unwrap().unwrap(), "mapper");
        }
        _ => panic!("expected Way"),
    }

    match &elements[1] {
        Element::Way(w) => {
            assert_eq!(w.id(), 5002);
            let tags: Vec<_> = w.tags().collect();
            assert_eq!(tags[0], ("building", "yes"));
            let refs: Vec<_> = w.refs().collect();
            assert_eq!(refs, vec![500, 501, 502, 500]);
        }
        _ => panic!("expected Way"),
    }
}

/// Write a PBF with relations, read it back, verify.
#[test]
fn roundtrip_relations() {
    let mut buf = Vec::new();
    {
        let mut writer = PbfWriter::new(&mut buf, Compression::None);
        let header = pbfhogg::write::HeaderBuilder::new().build().unwrap();
        writer.write_header(&header).unwrap();

        let mut bb = BlockBuilder::new();
        bb.add_relation(
            9001,
            [("type", "multipolygon"), ("natural", "water")],
            &[
                MemberData {
                    id: MemberId::Way(100),
                    role: "outer",
                },
                MemberData {
                    id: MemberId::Way(200),
                    role: "inner",
                },
                MemberData {
                    id: MemberId::Node(300),
                    role: "admin_centre",
                },
            ],
            Some(&Metadata {
                version: 5,
                timestamp: 1_650_000_000,
                changeset: 77777,
                uid: 99,
                user: "relbuilder",
                visible: true,
            }),
        );

        let block_bytes = bb.take().unwrap().unwrap();
        writer.write_primitive_block(block_bytes).unwrap();
        writer.flush().unwrap();
    }

    let reader = BlobReader::new(Cursor::new(&buf));
    let blobs: Vec<_> = reader.map(|b| b.unwrap()).collect();
    assert_eq!(blobs.len(), 2);

    let prim = match blobs[1].decode().unwrap() {
        BlobDecode::OsmData(p) => p,
        _ => panic!("expected OsmData"),
    };

    let elements: Vec<_> = prim.elements().collect();
    assert_eq!(elements.len(), 1);

    match &elements[0] {
        Element::Relation(r) => {
            assert_eq!(r.id(), 9001);
            let tags: Vec<_> = r.tags().collect();
            assert_eq!(tags.len(), 2);
            assert_eq!(tags[0], ("type", "multipolygon"));
            assert_eq!(tags[1], ("natural", "water"));

            let members: Vec<_> = r.members().collect();
            assert_eq!(members.len(), 3);

            assert_eq!(members[0].id, MemberId::Way(100));
            assert_eq!(members[0].role().unwrap(), "outer");

            assert_eq!(members[1].id, MemberId::Way(200));
            assert_eq!(members[1].role().unwrap(), "inner");

            assert_eq!(members[2].id, MemberId::Node(300));
            assert_eq!(members[2].role().unwrap(), "admin_centre");

            let info = r.info();
            assert_eq!(info.version(), Some(5));
            assert_eq!(info.uid(), Some(99));
            assert_eq!(info.user().unwrap().unwrap(), "relbuilder");
        }
        _ => panic!("expected Relation"),
    }
}

/// Verify that should_flush triggers at 8000 entities and take() resets the builder.
#[test]
fn block_builder_flush_at_8000() {
    let mut bb = BlockBuilder::new();

    for i in 0..8000 {
        assert!(!bb.should_flush(), "should not flush at {i}");
        bb.add_node(i as i64, 0, 0, std::iter::empty::<(&str, &str)>(), None);
    }
    assert!(bb.should_flush());
    assert!(!bb.can_add_node());

    let block_bytes = bb.take().unwrap().unwrap();
    assert!(!block_bytes.is_empty());

    // After take(), builder should be empty and ready for more
    assert!(bb.is_empty());
    assert!(bb.can_add_node());
    assert!(bb.can_add_way());

    // take() on empty returns None
    assert!(bb.take().unwrap().is_none());
}

/// Multiple blocks: nodes then ways in separate blocks.
#[test]
fn roundtrip_multi_block() {
    let mut buf = Vec::new();
    {
        let mut writer = PbfWriter::new(&mut buf, Compression::default());
        let header = pbfhogg::write::HeaderBuilder::new().build().unwrap();
        writer.write_header(&header).unwrap();

        // Block 1: nodes
        let mut bb = BlockBuilder::new();
        bb.add_node(1, 100_000_000, 200_000_000, [("k", "v")], None);
        let bytes = bb.take().unwrap().unwrap();
        writer.write_primitive_block(bytes).unwrap();

        // Block 2: ways
        bb.add_way(10, [("highway", "path")], &[1, 2, 3], None);
        let bytes = bb.take().unwrap().unwrap();
        writer.write_primitive_block(bytes).unwrap();

        writer.flush().unwrap();
    }

    let reader = BlobReader::new(Cursor::new(&buf));
    let blobs: Vec<_> = reader.map(|b| b.unwrap()).collect();
    assert_eq!(blobs.len(), 3, "header + 2 data blobs");

    // Block 1: one node
    let prim1 = match blobs[1].decode().unwrap() {
        BlobDecode::OsmData(p) => p,
        _ => panic!("expected OsmData"),
    };
    let elems1: Vec<_> = prim1.elements().collect();
    assert_eq!(elems1.len(), 1);
    match &elems1[0] {
        Element::DenseNode(dn) => assert_eq!(dn.id(), 1),
        _ => panic!("expected DenseNode"),
    }

    // Block 2: one way
    let prim2 = match blobs[2].decode().unwrap() {
        BlobDecode::OsmData(p) => p,
        _ => panic!("expected OsmData"),
    };
    let elems2: Vec<_> = prim2.elements().collect();
    assert_eq!(elems2.len(), 1);
    match &elems2[0] {
        Element::Way(w) => {
            assert_eq!(w.id(), 10);
            let refs: Vec<_> = w.refs().collect();
            assert_eq!(refs, vec![1, 2, 3]);
        }
        _ => panic!("expected Way"),
    }
}

/// Round-trip ways with node locations (LocationsOnWays feature).
#[test]
fn roundtrip_way_with_locations() {
    let mut buf = Vec::new();
    {
        let mut writer = PbfWriter::new(&mut buf, Compression::default());
        let header = pbfhogg::write::HeaderBuilder::new()
            .optional_feature("LocationsOnWays")
            .build()
            .unwrap();
        writer.write_header(&header).unwrap();

        let mut bb = BlockBuilder::new();
        bb.add_way_with_locations(
            100,
            [("highway", "primary")],
            &[1, 2, 3],
            &[
                (550_000_000, 120_000_000),
                (551_000_000, 121_000_000),
                (552_000_000, 122_000_000),
            ],
            None,
        );
        let bytes = bb.take().unwrap().unwrap();
        writer.write_primitive_block(bytes).unwrap();
        writer.flush().unwrap();
    }

    let reader = BlobReader::new(Cursor::new(&buf));
    let blobs: Vec<_> = reader.map(|b| b.unwrap()).collect();
    assert_eq!(blobs.len(), 2);

    // Verify header has LocationsOnWays feature
    match blobs[0].decode().unwrap() {
        BlobDecode::OsmHeader(header) => {
            let features: Vec<&str> = header
                .optional_features()
                .iter()
                .map(String::as_str)
                .collect();
            assert!(features.contains(&"LocationsOnWays"));
        }
        _ => panic!("expected OsmHeader"),
    }

    // Verify way has locations
    let prim = match blobs[1].decode().unwrap() {
        BlobDecode::OsmData(p) => p,
        _ => panic!("expected OsmData"),
    };
    let elements: Vec<_> = prim.elements().collect();
    assert_eq!(elements.len(), 1);
    match &elements[0] {
        Element::Way(w) => {
            assert_eq!(w.id(), 100);
            let refs: Vec<i64> = w.refs().collect();
            assert_eq!(refs, vec![1, 2, 3]);
            let locs: Vec<(i32, i32)> = w
                .node_locations()
                .map(|loc| (loc.decimicro_lat().unwrap(), loc.decimicro_lon().unwrap()))
                .collect();
            assert_eq!(
                locs,
                vec![
                    (550_000_000, 120_000_000),
                    (551_000_000, 121_000_000),
                    (552_000_000, 122_000_000),
                ]
            );
        }
        _ => panic!("expected Way"),
    }
}

/// Uncompressed round-trip to test Compression::None path.
#[test]
fn roundtrip_uncompressed() {
    let mut buf = Vec::new();
    {
        let mut writer = PbfWriter::new(&mut buf, Compression::None);
        let header = pbfhogg::write::HeaderBuilder::new().build().unwrap();
        writer.write_header(&header).unwrap();

        let mut bb = BlockBuilder::new();
        bb.add_node(42, 123_456_789, -987_654_321, [("foo", "bar")], None);
        let bytes = bb.take().unwrap().unwrap();
        writer.write_primitive_block(bytes).unwrap();
        writer.flush().unwrap();
    }

    let reader = BlobReader::new(Cursor::new(&buf));
    let blobs: Vec<_> = reader.map(|b| b.unwrap()).collect();
    assert_eq!(blobs.len(), 2);

    let prim = match blobs[1].decode().unwrap() {
        BlobDecode::OsmData(p) => p,
        _ => panic!("expected OsmData"),
    };
    let elements: Vec<_> = prim.elements().collect();
    assert_eq!(elements.len(), 1);
    match &elements[0] {
        Element::DenseNode(dn) => {
            assert_eq!(dn.id(), 42);
            assert_eq!(dn.decimicro_lat().unwrap(), 123_456_789);
            assert_eq!(dn.decimicro_lon().unwrap(), -987_654_321);
        }
        _ => panic!("expected DenseNode"),
    }
}

/// Write a PBF with O_DIRECT, read it back, verify data integrity.
/// Skips gracefully if O_DIRECT is not supported on the current filesystem (e.g. tmpfs).
#[cfg(feature = "linux-direct-io")]
#[test]
fn roundtrip_direct_io() {
    let dir = crate::common::test_scratch();
    let path = dir.path().join("direct_io.osm.pbf");

    // Write with O_DIRECT (pipelined)
    let header = pbfhogg::write::HeaderBuilder::new()
        .bbox(9.0, 54.0, 13.0, 58.0)
        .build()
        .unwrap();
    let write_result = PbfWriter::to_path_direct(
        &path,
        Compression::default(),
        &header,
        crate::common::test_executor(),
    );
    let mut writer = match write_result {
        Ok(w) => w,
        Err(e) if crate::common::direct_io_unavailable(&e) => {
            crate::common::skip(format!("O_DIRECT not supported on this filesystem: {e}"));
            return;
        }
        Err(e) => panic!("unexpected error opening with O_DIRECT: {e}"),
    };

    let mut bb = BlockBuilder::new();
    bb.add_node(1, 100_000_000, 200_000_000, [("k", "v")], None);
    bb.add_node(
        2,
        -100_000_000,
        -200_000_000,
        std::iter::empty::<(&str, &str)>(),
        None,
    );
    let nodes = bb.take().unwrap().unwrap().to_vec();
    writer.write_primitive_block(&nodes).unwrap();

    bb.add_way(10, [("highway", "path")], &[1, 2, 3], None);
    let ways = bb.take().unwrap().unwrap();
    writer.write_primitive_block(ways).unwrap();

    writer.flush().unwrap();
    crate::common::assert_direct_opened(writer.invocation(), "write", "to_path_direct");

    let mut expected = Vec::new();
    let mut buffered = PbfWriter::new(&mut expected, Compression::default());
    buffered.write_header(&header).unwrap();
    for block in [nodes.as_slice(), ways] {
        buffered.write_primitive_block(block).unwrap();
    }
    buffered.flush().unwrap();
    drop(buffered);

    // The fixture must require padding for this comparison to test truncation.
    assert!(expected.len() < 4096);
    assert_eq!(std::fs::read(&path).unwrap(), expected);

    let sync_path = dir.path().join("sync_direct_io.osm.pbf");
    let mut sync = PbfWriter::to_path_direct_sync(&sync_path, Compression::default()).unwrap();
    crate::common::assert_direct_opened(sync.invocation(), "write", "to_path_direct_sync");
    sync.write_header(&header).unwrap();
    for block in [nodes.as_slice(), ways] {
        sync.write_primitive_block(block).unwrap();
    }
    sync.flush().unwrap();
    assert_eq!(std::fs::read(&sync_path).unwrap(), expected);
    sync.flush().unwrap();
    assert_eq!(std::fs::read(&sync_path).unwrap(), expected);
    // The file has been cut to size, so it takes nothing more, and the error
    // names it.
    let refused = sync.write_primitive_block(&nodes).unwrap_err();
    assert!(
        refused.report().contains("write after flush"),
        "{refused:?}"
    );
    assert!(refused.report().contains("sync_direct_io"), "{refused:?}");
    let invocation = sync.invocation().clone();
    assert!(matches!(
        invocation.seal(),
        pbfhogg::host::SealOutcome::Outstanding(census) if census.writer == 1
    ));
    // The file alone belongs to no invocation.
    let file = sync.into_inner().unwrap();
    assert!(matches!(
        invocation.seal(),
        pbfhogg::host::SealOutcome::Sealed(_)
    ));
    drop(file);
    assert_eq!(std::fs::read(&sync_path).unwrap(), expected);

    // Read back with standard reader
    let reader = BlobReader::from_path(&path).unwrap();
    let blobs: Vec<_> = reader.map(|b| b.unwrap()).collect();
    assert_eq!(blobs.len(), 3, "header + nodes block + ways block");

    // Verify header
    match blobs[0].decode().unwrap() {
        BlobDecode::OsmHeader(h) => {
            let bbox = h.bbox().unwrap();
            assert!((bbox.left - 9.0).abs() < 1e-6);
        }
        _ => panic!("expected OsmHeader"),
    }

    // Verify nodes
    let prim = match blobs[1].decode().unwrap() {
        BlobDecode::OsmData(p) => p,
        _ => panic!("expected OsmData"),
    };
    let elements: Vec<_> = prim.elements().collect();
    assert_eq!(elements.len(), 2);
    match &elements[0] {
        Element::DenseNode(dn) => {
            assert_eq!(dn.id(), 1);
            assert_eq!(dn.decimicro_lat().unwrap(), 100_000_000);
            let tags: Vec<_> = dn.tags().collect();
            assert_eq!(tags[0], ("k", "v"));
        }
        _ => panic!("expected DenseNode"),
    }

    // Verify ways
    let prim2 = match blobs[2].decode().unwrap() {
        BlobDecode::OsmData(p) => p,
        _ => panic!("expected OsmData"),
    };
    let elements2: Vec<_> = prim2.elements().collect();
    assert_eq!(elements2.len(), 1);
    match &elements2[0] {
        Element::Way(w) => {
            assert_eq!(w.id(), 10);
            let refs: Vec<_> = w.refs().collect();
            assert_eq!(refs, vec![1, 2, 3]);
        }
        _ => panic!("expected Way"),
    }
}

/// Write a PBF through the pipelined O_DIRECT path, read back, verify ordering.
#[cfg(feature = "linux-direct-io")]
#[test]
fn roundtrip_pipelined_direct_io() {
    let dir = crate::common::test_scratch();
    let path = dir.path().join("pipelined_direct_io.osm.pbf");

    let header = pbfhogg::write::HeaderBuilder::new().build().unwrap();

    let write_result = PbfWriter::to_path_direct(
        &path,
        Compression::default(),
        &header,
        crate::common::test_executor(),
    );
    let mut writer = match write_result {
        Ok(w) => w,
        Err(e) if crate::common::direct_io_unavailable(&e) => {
            crate::common::skip(format!("O_DIRECT not supported on this filesystem: {e}"));
            return;
        }
        Err(e) => panic!("unexpected error opening with O_DIRECT: {e}"),
    };

    // Write 5 blocks to exercise the pipeline + reorder buffer
    for i in 0..5 {
        let mut bb = BlockBuilder::new();
        for j in 0..100 {
            let id = i * 100 + j + 1;
            #[allow(clippy::cast_possible_truncation)]
            let id32 = id as i32;
            bb.add_node(
                id,
                id32 * 1_000_000,
                id32 * 2_000_000,
                std::iter::empty::<(&str, &str)>(),
                None,
            );
        }
        let bytes = bb.take().unwrap().unwrap();
        writer.write_primitive_block(bytes).unwrap();
    }

    writer.flush().unwrap();
    crate::common::assert_direct_opened(writer.invocation(), "write", "to_path_direct");

    // Read back and verify all 500 nodes in order
    let reader = BlobReader::from_path(&path).unwrap();
    let blobs: Vec<_> = reader.map(|b| b.unwrap()).collect();
    assert_eq!(blobs.len(), 6, "header + 5 data blobs");

    let mut all_ids = Vec::new();
    for blob in &blobs[1..] {
        let prim = match blob.decode().unwrap() {
            BlobDecode::OsmData(p) => p,
            _ => panic!("expected OsmData"),
        };
        for element in prim.elements() {
            match element {
                Element::DenseNode(dn) => all_ids.push(dn.id()),
                _ => panic!("expected DenseNode"),
            }
        }
    }

    assert_eq!(all_ids.len(), 500);
    assert_eq!(all_ids[0], 1);
    assert_eq!(all_ids[499], 500);
    // Verify monotonically increasing
    for pair in all_ids.windows(2) {
        assert!(
            pair[1] > pair[0],
            "IDs should be increasing: {} > {}",
            pair[1],
            pair[0]
        );
    }
}

/// Uncompressed blocks whose frames straddle the 256 KiB write slabs at
/// unaligned offsets. Pipelined framing hands each one to the backend as an
/// envelope plus the block itself, which every backend gathers in order; the
/// output must be byte-identical to the synchronous writer's whole frames.
fn uncompressed_slab_blocks() -> Vec<Vec<u8>> {
    let value = "v".repeat(997);
    (0..12_i64)
        .map(|i| {
            let mut bb = BlockBuilder::new();
            let count = 90 + i * 37;
            for j in 0..count {
                let id = i * 1_000 + j + 1;
                // Distinct per node, so the string table cannot share it.
                let value = format!("{id}{value}");
                bb.add_node(id, 1, 2, [("k", value.as_str())], None);
            }
            bb.take().unwrap().unwrap().to_vec()
        })
        .collect()
}

#[test]
fn uncompressed_segments_match_sync_frames_on_every_backend() {
    let dir = crate::common::test_scratch();
    let header = pbfhogg::write::HeaderBuilder::new().build().unwrap();
    let blocks = uncompressed_slab_blocks();

    let mut expected = Vec::new();
    let mut sync = PbfWriter::new(&mut expected, Compression::None);
    sync.write_header(&header).unwrap();
    for block in &blocks {
        sync.write_primitive_block(block).unwrap();
    }
    sync.flush().unwrap();
    drop(sync);
    assert!(expected.len() > 3 * 256 * 1024, "frames must cross slabs");

    let check = |name: &str, path: &std::path::Path, opened| {
        let mut writer: PbfWriter<_> = match opened {
            Ok(writer) => writer,
            Err(e) => {
                let e: pbfhogg::Error = e;
                #[cfg(feature = "linux-direct-io")]
                if name == "direct" && crate::common::direct_io_unavailable(&e) {
                    crate::common::skip(format!("O_DIRECT not supported: {e}"));
                    return;
                }
                #[cfg(feature = "linux-io-uring")]
                if name == "uring" && crate::common::is_uring_unavailable(&e) {
                    crate::common::skip(format!("io_uring not available: {e}"));
                    return;
                }
                panic!("{name}: open failed: {e}");
            }
        };
        for block in &blocks {
            writer.write_primitive_block(block).unwrap();
        }
        writer.flush().unwrap();
        assert!(
            std::fs::read(path).unwrap() == expected,
            "{name}: segmented output differs from the sync writer's frames"
        );
    };
    let path = |name: &str| dir.path().join(format!("segments-{name}.osm.pbf"));
    let executor = crate::common::test_executor;

    let p = path("buffered");
    check(
        "buffered",
        &p,
        PbfWriter::to_path(&p, Compression::None, &header, executor()),
    );
    let p = path("parallel");
    check(
        "parallel",
        &p,
        PbfWriter::to_path_parallel(&p, Compression::None, &header, executor()),
    );
    #[cfg(feature = "linux-direct-io")]
    {
        let p = path("direct");
        check(
            "direct",
            &p,
            PbfWriter::to_path_direct(&p, Compression::None, &header, executor()),
        );
        // The synchronous direct writer is another type, and its header is
        // written like any blob.
        let p = path("direct-sync");
        match PbfWriter::to_path_direct_sync(&p, Compression::None) {
            Ok(mut writer) => {
                writer.write_header(&header).unwrap();
                for block in &blocks {
                    writer.write_primitive_block(block).unwrap();
                }
                writer.flush().unwrap();
                assert!(
                    std::fs::read(&p).unwrap() == expected,
                    "direct-sync: output differs from the sync writer's frames"
                );
            }
            Err(e) if crate::common::direct_io_unavailable(&e) => {
                crate::common::skip(format!("O_DIRECT not supported: {e}"));
            }
            Err(e) => panic!("direct-sync: open failed: {e}"),
        }
    }
    #[cfg(feature = "linux-io-uring")]
    {
        let _lease = pbfhogg_test_scratch::locked_memory_lease();
        let p = path("uring");
        check(
            "uring",
            &p,
            PbfWriter::to_path_uring(&p, Compression::None, &header, executor()),
        );
    }
}

/// Write a tiny PBF (single node) via io_uring, read back, verify content.
/// The file will be well under one PAGE_SIZE, so this exercises the
/// `flush_final` padding + `set_len` truncation code path.
#[cfg(feature = "linux-io-uring")]
#[test]
fn roundtrip_uring_tiny_output() {
    let _bound = pbfhogg_test_scratch::HangBound::arm(
        pbfhogg::TEST_HANG_BOUND,
        pbfhogg::TEST_HANG_REPORT_GRACE,
        "io_uring tiny output",
    );
    let _lease = pbfhogg_test_scratch::locked_memory_lease();
    let dir = crate::common::test_scratch();
    let path = dir.path().join("uring_tiny.osm.pbf");

    let header = pbfhogg::write::HeaderBuilder::new().build().unwrap();
    let mut writer = match PbfWriter::to_path_uring(
        &path,
        Compression::default(),
        &header,
        crate::common::test_executor(),
    ) {
        Ok(w) => w,
        Err(e) if crate::common::is_uring_unavailable(&e) => {
            crate::common::skip(format!("io_uring not available: {e}"));
            return;
        }
        Err(e) => panic!("unexpected io_uring open error: {e}"),
    };

    let mut bb = BlockBuilder::new();
    bb.add_node(
        42,
        123_456_789,
        -987_654_321,
        std::iter::empty::<(&str, &str)>(),
        None,
    );
    let bytes = bb.take().unwrap().unwrap();
    writer.write_primitive_block(bytes).unwrap();

    writer.flush().unwrap();
    // In every build, release included: the ring was set up
    // (its fixed pool registered, its output opened O_DIRECT). That is
    // setup, not proof the block went through it.
    let mut registered = None;
    writer.invocation().for_each_counter(|name, value| {
        if name == "writer_uring_registered_buffers" {
            registered = Some(value);
        }
    });
    assert!(
        registered.is_some_and(|n| n > 0),
        "no io_uring pool registered: {registered:?}"
    );
    crate::common::assert_direct_opened(writer.invocation(), "write", "to_path_uring");
    // The witness that the io_uring sink ran (hook builds only): the block
    // was dispatched through it.
    #[cfg(pbfhogg_test_hooks)]
    assert_eq!(
        writer
            .test_faults()
            .uring_dispatch_count
            .load(std::sync::atomic::Ordering::Relaxed),
        1,
        "the data block went through the io_uring sink"
    );

    // File must be strictly smaller than PAGE_SIZE to exercise the
    // sub-page set_len truncation path.
    let meta = std::fs::metadata(&path).unwrap();
    assert!(meta.len() > 0, "file should not be empty");
    assert!(
        meta.len() < 4096,
        "tiny output should fit under PAGE_SIZE, got {} bytes",
        meta.len(),
    );

    let reader = BlobReader::from_path(&path).unwrap();
    let blobs: Vec<_> = reader.map(|b| b.unwrap()).collect();
    assert_eq!(blobs.len(), 2, "header + data");

    let prim = match blobs[1].decode().unwrap() {
        BlobDecode::OsmData(p) => p,
        _ => panic!("expected OsmData"),
    };
    let elements: Vec<_> = prim.elements().collect();
    assert_eq!(elements.len(), 1);
    match &elements[0] {
        Element::DenseNode(dn) => {
            assert_eq!(dn.id(), 42);
            assert_eq!(dn.decimicro_lat().unwrap(), 123_456_789);
            assert_eq!(dn.decimicro_lon().unwrap(), -987_654_321);
        }
        _ => panic!("expected DenseNode"),
    }
}

/// The non-regular targets an `O_DIRECT` writer must refuse before opening:
/// a FIFO with no reader (whose open would block), a character device (whose
/// `O_DIRECT` open fails `EINVAL`, once misreported as direct I/O being
/// unavailable) and a directory.
#[cfg(any(feature = "linux-direct-io", feature = "linux-io-uring"))]
fn non_regular_targets(dir: &std::path::Path) -> Vec<std::path::PathBuf> {
    vec![
        crate::common::make_fifo(dir, "fifo.osm.pbf"),
        std::path::PathBuf::from("/dev/null"),
        dir.to_path_buf(),
    ]
}

#[cfg(any(feature = "linux-direct-io", feature = "linux-io-uring"))]
fn is_not_a_file(err: &pbfhogg::Error) -> bool {
    matches!(
        err.kind(),
        pbfhogg::ErrorKind::Output(pbfhogg::OutputError::NotAFile { .. })
    )
}

/// `to_path_direct` refuses a non-regular target as not a regular file,
/// before any `O_DIRECT` open, so the refusal holds on every host.
#[cfg(feature = "linux-direct-io")]
#[test]
fn direct_writer_refuses_non_regular_targets() {
    let dir = crate::common::test_scratch();
    let header = pbfhogg::write::HeaderBuilder::new().build().unwrap();
    for target in non_regular_targets(dir.path()) {
        let result = PbfWriter::to_path_direct(
            &target,
            Compression::default(),
            &header,
            crate::common::test_executor(),
        );
        match result {
            Ok(_) => panic!("{}: accepted as a direct output", target.display()),
            Err(e) => assert!(is_not_a_file(&e), "{}: {e}", target.display()),
        }
    }
}

/// `to_path_uring` refuses a non-regular target the same way. Ring creation
/// and the fixed-write probe run before the output is opened, so a typed
/// `io-uring` refusal from either skips. The registered-buffer pool is
/// registered after the open, so a host whose `RLIMIT_MEMLOCK` refuses only
/// that registration reaches the target check and asserts here.
///
/// The skip deliberately does not use `common::is_uring_unavailable`, which
/// also accepts `direct-io` because the writer opens its output `O_DIRECT`:
/// for these targets a `direct-io` label is the misclassification this test
/// pins (an `O_DIRECT` open of a character device or FIFO fails `EINVAL`), so
/// the broad predicate would turn that regression into a passing skip.
#[cfg(feature = "linux-io-uring")]
#[test]
fn uring_writer_refuses_non_regular_targets() {
    let dir = crate::common::test_scratch();
    let header = pbfhogg::write::HeaderBuilder::new().build().unwrap();
    for target in non_regular_targets(dir.path()) {
        let result = PbfWriter::to_path_uring(
            &target,
            Compression::default(),
            &header,
            crate::common::test_executor(),
        );
        match result {
            Ok(_) => panic!("{}: accepted as an io_uring output", target.display()),
            Err(e) if is_not_a_file(&e) => {}
            Err(e)
                if matches!(
                    e.kind(),
                    pbfhogg::ErrorKind::PlatformUnsupported {
                        feature: "io-uring",
                        ..
                    }
                ) =>
            {
                crate::common::backend_unavailable(crate::common::Backend::IoUring, &e);
                return;
            }
            Err(e) => panic!("{}: {e}", target.display()),
        }
    }
}

/// Write a PBF with zstd compression, read it back, verify the data survives the roundtrip.
#[test]
fn roundtrip_zstd() {
    let mut buf = Vec::new();
    {
        let mut writer = PbfWriter::new(&mut buf, Compression::zstd(3).expect("valid zstd level"));
        let header = pbfhogg::write::HeaderBuilder::new().build().unwrap();
        writer.write_header(&header).unwrap();

        let mut bb = BlockBuilder::new();
        bb.add_node(100, 556_789_000, 126_543_000, [("name", "ZstdNode")], None);
        bb.add_node(200, -335_000_000, -580_000_000, [("natural", "tree")], None);
        let bytes = bb.take().unwrap().unwrap();
        writer.write_primitive_block(bytes).unwrap();

        let mut bb2 = BlockBuilder::new();
        bb2.add_way(300, [("highway", "residential")], &[100, 200], None);
        let bytes2 = bb2.take().unwrap().unwrap();
        writer.write_primitive_block(bytes2).unwrap();
        writer.flush().unwrap();
    }

    // Read back and verify
    let reader = BlobReader::new(Cursor::new(&buf));
    let blobs: Vec<_> = reader.map(|b| b.unwrap()).collect();
    assert_eq!(blobs.len(), 3); // header + nodes block + ways block

    // Verify nodes
    let prim = match blobs[1].decode().unwrap() {
        BlobDecode::OsmData(p) => p,
        _ => panic!("expected OsmData"),
    };
    let elements: Vec<_> = prim.elements().collect();
    assert_eq!(elements.len(), 2);
    match &elements[0] {
        Element::DenseNode(dn) => {
            assert_eq!(dn.id(), 100);
            assert_eq!(dn.decimicro_lat().unwrap(), 556_789_000);
            let tags: Vec<_> = dn.tags().collect();
            assert_eq!(tags, vec![("name", "ZstdNode")]);
        }
        _ => panic!("expected DenseNode"),
    }

    // Verify way
    let prim2 = match blobs[2].decode().unwrap() {
        BlobDecode::OsmData(p) => p,
        _ => panic!("expected OsmData"),
    };
    let elements2: Vec<_> = prim2.elements().collect();
    assert_eq!(elements2.len(), 1);
    match &elements2[0] {
        Element::Way(w) => {
            assert_eq!(w.id(), 300);
            let refs: Vec<_> = w.refs().collect();
            assert_eq!(refs, vec![100, 200]);
        }
        _ => panic!("expected Way"),
    }
}

/// Adding a way to a node block without take() is refused, not encoded:
/// BlockBuilder holds one element type per block, and a caller that skipped
/// `can_add_way` gets an error from the next take() instead of a panic.
#[test]
fn block_builder_mixed_type_is_an_error_at_take() {
    let mut bb = BlockBuilder::new();
    bb.add_node(1, 0, 0, std::iter::empty::<(&str, &str)>(), None);
    bb.add_way(10, std::iter::empty::<(&str, &str)>(), &[1, 2], None);
    let msg = match bb.take() {
        Ok(_) => panic!("a node block with a way added must not encode"),
        Err(e) => e.to_string(),
    };
    assert!(
        msg.contains("way 10") && msg.contains("holding nodes"),
        "the error must name the way and the kind the block holds, got: {msg}"
    );
}

/// Mixed metadata: some nodes have metadata, others don't (like merge OSC replacements).
/// Tests that DenseInfo parallel arrays stay aligned with dense_ids.
#[test]
fn roundtrip_mixed_metadata() {
    let mut buf = Vec::new();
    {
        let mut writer = PbfWriter::new(&mut buf, Compression::default());
        let header = pbfhogg::write::HeaderBuilder::new().build().unwrap();
        writer.write_header(&header).unwrap();

        let mut bb = BlockBuilder::new();

        // Node 1: with metadata (like a base PBF node)
        bb.add_node(
            1,
            100_000_000,
            200_000_000,
            [("name", "base")],
            Some(&Metadata {
                version: 5,
                timestamp: 1_700_000_000,
                changeset: 100,
                uid: 42,
                user: "mapper",
                visible: true,
            }),
        );

        // Node 2: NO metadata (like an OSC replacement)
        bb.add_node(2, 110_000_000, 210_000_000, [("name", "osc")], None);

        // Node 3: with metadata again (back to base)
        bb.add_node(
            3,
            120_000_000,
            220_000_000,
            [("name", "base2")],
            Some(&Metadata {
                version: 2,
                timestamp: 1_600_000_000,
                changeset: 200,
                uid: 7,
                user: "editor",
                visible: true,
            }),
        );

        let bytes = bb.take().unwrap().unwrap();
        writer.write_primitive_block(bytes).unwrap();
        writer.flush().unwrap();
    }

    // Read back - all 3 nodes must decode without panic
    let reader = BlobReader::new(Cursor::new(&buf));
    let blobs: Vec<_> = reader.map(|b| b.unwrap()).collect();
    let prim = match blobs[1].decode().unwrap() {
        BlobDecode::OsmData(p) => p,
        _ => panic!("expected OsmData"),
    };
    let elements: Vec<_> = prim.elements().collect();
    assert_eq!(elements.len(), 3);

    // Node 1: has metadata
    match &elements[0] {
        Element::DenseNode(dn) => {
            assert_eq!(dn.id(), 1);
            let tags: Vec<_> = dn.tags().collect();
            assert_eq!(tags, vec![("name", "base")]);
            let info = dn.info().unwrap();
            assert_eq!(info.version(), 5);
            assert_eq!(info.uid(), 42);
            assert_eq!(info.user().unwrap(), "mapper");
        }
        _ => panic!("expected DenseNode"),
    }

    // Node 2: no metadata (its own dense group, no fabricated zeros)
    match &elements[1] {
        Element::DenseNode(dn) => {
            assert_eq!(dn.id(), 2);
            let tags: Vec<_> = dn.tags().collect();
            assert_eq!(tags, vec![("name", "osc")]);
            assert!(dn.info().is_none());
        }
        _ => panic!("expected DenseNode"),
    }

    // Node 3: has metadata
    match &elements[2] {
        Element::DenseNode(dn) => {
            assert_eq!(dn.id(), 3);
            let tags: Vec<_> = dn.tags().collect();
            assert_eq!(tags, vec![("name", "base2")]);
            let info = dn.info().unwrap();
            assert_eq!(info.version(), 2);
            assert_eq!(info.uid(), 7);
            assert_eq!(info.user().unwrap(), "editor");
        }
        _ => panic!("expected DenseNode"),
    }
}

/// Reverse mixed metadata: first node has no metadata, later ones do.
/// The metadata-less nodes keep no metadata: BlockBuilder gives them their
/// own dense group rather than fabricating zero DenseInfo entries.
#[test]
fn roundtrip_backfill_metadata() {
    let mut buf = Vec::new();
    {
        let mut writer = PbfWriter::new(&mut buf, Compression::default());
        let header = pbfhogg::write::HeaderBuilder::new().build().unwrap();
        writer.write_header(&header).unwrap();

        let mut bb = BlockBuilder::new();

        // Node 1: NO metadata
        bb.add_node(
            1,
            100_000_000,
            200_000_000,
            std::iter::empty::<(&str, &str)>(),
            None,
        );

        // Node 2: NO metadata
        bb.add_node(
            2,
            110_000_000,
            210_000_000,
            std::iter::empty::<(&str, &str)>(),
            None,
        );

        // Node 3: WITH metadata (triggers backfill of nodes 1 and 2)
        bb.add_node(
            3,
            120_000_000,
            220_000_000,
            [("name", "first_with_meta")],
            Some(&Metadata {
                version: 1,
                timestamp: 1_700_000_000,
                changeset: 300,
                uid: 99,
                user: "late_meta",
                visible: true,
            }),
        );

        let bytes = bb.take().unwrap().unwrap();
        writer.write_primitive_block(bytes).unwrap();
        writer.flush().unwrap();
    }

    let reader = BlobReader::new(Cursor::new(&buf));
    let blobs: Vec<_> = reader.map(|b| b.unwrap()).collect();
    let prim = match blobs[1].decode().unwrap() {
        BlobDecode::OsmData(p) => p,
        _ => panic!("expected OsmData"),
    };
    let elements: Vec<_> = prim.elements().collect();
    assert_eq!(elements.len(), 3);

    // Nodes 1 and 2: no metadata, not fabricated zeros
    for (i, elem) in elements[..2].iter().enumerate() {
        match elem {
            Element::DenseNode(dn) => {
                assert!(dn.info().is_none(), "node {i} must carry no metadata");
            }
            _ => panic!("expected DenseNode"),
        }
    }

    // Node 3: real metadata
    match &elements[2] {
        Element::DenseNode(dn) => {
            assert_eq!(dn.id(), 3);
            let info = dn.info().unwrap();
            assert_eq!(info.version(), 1);
            assert_eq!(info.uid(), 99);
            assert_eq!(info.user().unwrap(), "late_meta");
        }
        _ => panic!("expected DenseNode"),
    }
}
