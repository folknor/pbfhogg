//! Extraction refusal tests use the production writer cleanup path.

use std::path::Path;

use pbfhogg::geo::Bbox;
use pbfhogg::subset::{
    ExtractManyOptions, ExtractOptions, ExtractStats, ExtractStrategy, Polygon, PolygonRings,
    Region, extract, extract_many,
};
use pbfhogg::write::PbfWriter;
use pbfhogg::write::{BlockBuilder, HeaderBuilder, MemberData};
use pbfhogg::{
    Compression, Element, ErrorKind, MemberId, Output, OutputSet, Overwrite, PrimitiveBlock,
};
use protohoggr::encode_bytes_field_always;

use crate::common::adversarial::{
    blob_indexdata, locate_blobs, mutate_blob_payload, read_bytes_field, without_fields,
    write_varint,
};
use crate::common::{out, test_host, test_scratch};

const STRATEGIES: [ExtractStrategy; 3] = [
    ExtractStrategy::Simple,
    ExtractStrategy::CompleteWays,
    ExtractStrategy::Smart,
];

fn bbox(text: &str) -> Region {
    text.parse::<Bbox>().expect("parse bbox").into()
}

fn valid_blocks() -> [Vec<u8>; 3] {
    let mut builder = BlockBuilder::new();
    builder.add_node(1, 0, 0, [("name", "fixture")], None);
    // Spanning the region boundary makes simple extract rebuild the blob.
    builder.add_node(2, 20_000_000, 20_000_000, std::iter::empty(), None);
    let nodes = builder
        .take()
        .expect("encode nodes")
        .expect("node block")
        .to_vec();
    builder.add_way(10, [("name", "fixture")], &[1], None);
    let ways = builder
        .take()
        .expect("encode ways")
        .expect("way block")
        .to_vec();
    builder.add_relation(
        20,
        [("type", "multipolygon")],
        &[MemberData {
            id: MemberId::Way(10),
            role: "",
        }],
        None,
    );
    let relations = builder
        .take()
        .expect("encode relations")
        .expect("relation block")
        .to_vec();
    [nodes, ways, relations]
}

fn indexed_pbf(blocks: &[Vec<u8>]) -> Vec<u8> {
    let mut pbf = Vec::new();
    let mut writer = PbfWriter::new(&mut pbf, Compression::None);
    writer
        .write_header(&HeaderBuilder::new().sorted().build().expect("build header"))
        .expect("write header");
    for block in blocks {
        writer
            .write_primitive_block(block)
            .expect("write indexed fixture block");
    }
    writer.flush().expect("flush fixture");
    drop(writer);

    let frames = locate_blobs(&pbf);
    assert_eq!(frames.len(), blocks.len() + 1);
    for frame in &frames[1..] {
        assert!(
            blob_indexdata(&pbf[frame.header_start..frame.header_end]).is_some(),
            "every data blob must carry indexdata"
        );
    }
    pbf
}

/// Each fixture blob contains one group with one element message. Replace
/// a field while leaving IDs, coordinates, and dependency arrays intact.
fn replace_record_field(
    payload: &[u8],
    record_field: u32,
    field: u32,
    replacement: &[u8],
) -> Vec<u8> {
    let group = read_bytes_field(payload, 2).expect("fixture group");
    let record = read_bytes_field(&group, u64::from(record_field)).expect("fixture record");
    let mut record = without_fields(&record, &[u64::from(field)]);
    encode_bytes_field_always(&mut record, field, replacement);
    let mut group = without_fields(&group, &[u64::from(record_field)]);
    encode_bytes_field_always(&mut group, record_field, &record);
    let mut payload = without_fields(payload, &[2]);
    encode_bytes_field_always(&mut payload, 2, &group);
    payload
}

fn assert_refusal<T>(result: pbfhogg::Result<T>, expected: &ErrorKind) {
    let error = result
        .map(drop)
        .expect_err("extract must refuse the fixture");
    match (expected, error.kind()) {
        (ErrorKind::WireFormat { msg: expected }, ErrorKind::WireFormat { msg }) => {
            assert_eq!(msg, expected);
        }
        (
            ErrorKind::StringtableIndexOutOfBounds { index: expected },
            ErrorKind::StringtableIndexOutOfBounds { index },
        ) => assert_eq!(index, expected),
        _ => panic!("expected {expected:?}, got {}", error.report()),
    }
}

fn assert_extract_refusal(input: &Path, region: &Region, expected: &ErrorKind) {
    let dir = input.parent().expect("fixture directory");
    for strategy in STRATEGIES {
        let single = dir.join(format!("single-{strategy:?}.pbf"));
        let multi = [dir.join(format!("multi-{strategy:?}.pbf"))];
        assert_refusal(
            extract(
                input,
                out(&single),
                region,
                &ExtractOptions {
                    strategy,
                    ..ExtractOptions::default()
                },
                &test_host(),
            ),
            expected,
        );
        let outputs = OutputSet::files(
            &multi,
            Overwrite::Refuse,
            &pbfhogg::host::Diagnostics::discard(),
        )
        .expect("stage multi output");
        assert_refusal(
            extract_many(
                input,
                std::slice::from_ref(region),
                outputs,
                &ExtractManyOptions {
                    strategy,
                    ..ExtractManyOptions::default()
                },
                &test_host(),
            ),
            expected,
        );
        assert!(!single.exists() && !multi[0].exists());
        assert_eq!(
            dir.read_dir().expect("inspect fixture directory").count(),
            1,
            "refusal removes staging for {strategy:?}"
        );
    }
}

#[test]
fn extract_refuses_malformed_retained_fields() {
    let scratch = test_scratch();
    let input = scratch.path().join("retained.pbf");
    let region = bbox("-1,-1,1,1");
    let blocks = valid_blocks();
    let pbf = indexed_pbf(&blocks);
    let faults: [(usize, u32, u32, &[u8]); 4] = [
        (0, 2, 10, &[1, 127, 0, 0]), // DenseNodes.keys_vals
        (1, 3, 4, &[0x08]),          // Way.info with a truncated version
        (2, 4, 8, &[127]),           // Relation.roles_sid
        (2, 4, 3, &[127]),           // Relation.vals for the type tag
    ];
    for (block, record, field, replacement) in faults {
        let payload = replace_record_field(&blocks[block], record, field, replacement);
        let full = PrimitiveBlock::from_vec(payload.clone())
            .and_then(|block| {
                // Full construction checks the other three fields. A relation
                // role is only resolved when the full decoder re-encodes it.
                if let Some(Element::Relation(relation)) = block.elements().next() {
                    relation.members_into(&mut Vec::new())?;
                }
                Ok(())
            })
            .expect_err("full decode or retained field resolution must refuse the fixture");
        match (block, full.kind()) {
            (
                1,
                ErrorKind::WireFormat {
                    msg: "truncated varint",
                },
            ) => {}
            (0 | 2, ErrorKind::StringtableIndexOutOfBounds { index: 127 }) => {}
            _ => panic!(
                "unexpected full-decoder error for block {block}: {}",
                full.report()
            ),
        }
        let malformed = mutate_blob_payload(&pbf, block + 1, |bytes| *bytes = payload);
        std::fs::write(&input, malformed).expect("write malformed fixture");
        assert_extract_refusal(&input, &region, full.kind());
    }
}

#[test]
fn extract_classification_refuses_a_wrapping_dense_coordinate() {
    let scratch = test_scratch();
    let input = scratch.path().join("wrapping-dense.pbf");
    let [mut nodes, ..] = valid_blocks();
    // This narrows to 0 with a cast. Index the fixture before damaging
    // its tags so it carries an exact node claim without a spatial bbox.
    write_varint(&mut nodes, 19 << 3);
    write_varint(&mut nodes, 429_496_729_600);
    let pbf = indexed_pbf(&[nodes]);
    let malformed = mutate_blob_payload(&pbf, 1, |bytes| {
        // If classification accepted the wrapped value, the writer would
        // report this tag's invalid index before reaching the coordinate.
        *bytes = replace_record_field(bytes, 2, 10, &[1, 127, 0, 0]);
    });
    std::fs::write(&input, malformed).expect("write wrapping-coordinate fixture");
    let regions = [
        bbox("-1,-1,1,1"),
        Region::Polygon(
            Polygon::new(&[vec![PolygonRings {
                exterior: vec![
                    (-1.0, -1.0),
                    (1.0, -1.0),
                    (1.0, 1.0),
                    (-1.0, 1.0),
                    (-1.0, -1.0),
                ],
                holes: Vec::new(),
            }]])
            .expect("build polygon"),
        ),
    ];
    let expected = ErrorKind::WireFormat {
        msg: "node coordinate does not fit in an i32 decimicrodegree; \
              the blob's granularity, offset, or deltas are corrupt",
    };
    for region in &regions {
        assert_extract_refusal(&input, region, &expected);
    }
}

/// `Region::validate` and both entry points agree on a box whose fields were
/// set by hand: refused for an inverted edge, accepted for equal ones.
#[test]
fn a_region_is_judged_alike_before_and_in_a_run() {
    let scratch = test_scratch();
    let input = scratch.path().join("input.pbf");
    std::fs::write(&input, indexed_pbf(&valid_blocks())).expect("write fixture");
    let column = |min_lon, max_lon| {
        Region::Bbox(Bbox {
            min_lon,
            min_lat: -1.0,
            max_lon,
            max_lat: 1.0,
        })
    };
    for (name, region, valid) in [
        ("equal", column(0.0, 0.0), true),
        ("inverted", column(1.0, -1.0), false),
        ("nan", column(f64::NAN, 1.0), false),
    ] {
        let judge = |result: pbfhogg::Result<()>| match result {
            Ok(()) => assert!(valid, "{name}"),
            Err(e) => assert!(
                !valid && matches!(e.kind(), ErrorKind::InvalidArgument { .. }),
                "{name}: {}",
                e.report()
            ),
        };
        judge(region.validate());
        // The fixture has a node on longitude 0.
        let taken = |stats: ExtractStats| assert_eq!(stats.nodes_in_region, 1, "{name}");
        let single = scratch.path().join(format!("{name}-single.pbf"));
        judge(
            extract(
                &input,
                out(&single),
                &region,
                &ExtractOptions::default(),
                &test_host(),
            )
            .map(taken),
        );
        let outputs = OutputSet::files(
            [scratch.path().join(format!("{name}-many.pbf"))],
            Overwrite::Refuse,
            &pbfhogg::host::Diagnostics::discard(),
        )
        .expect("stage output");
        judge(
            extract_many(
                &input,
                std::slice::from_ref(&region),
                outputs,
                &ExtractManyOptions::default(),
                &test_host(),
            )
            .map(|stats| taken(stats[0])),
        );
    }
}

/// An extract may take the place of its own input, single or in a set, and
/// writes what it writes elsewhere.
#[test]
fn an_extract_can_replace_its_input() {
    let scratch = test_scratch();
    let pbf = indexed_pbf(&valid_blocks());
    let discard = pbfhogg::host::Diagnostics::discard();
    let source = scratch.path().join("source.pbf");
    std::fs::write(&source, &pbf).expect("write fixture");
    let read = |path: &Path| std::fs::read(path).expect("read output");

    let region = bbox("-1,-1,1,1");
    let options = ExtractOptions::default();
    let apart = scratch.path().join("apart.pbf");
    let stats = extract(&source, out(&apart), &region, &options, &test_host()).expect("extract");
    assert_eq!(
        (stats.nodes_in_region, stats.ways_matched, stats.relations),
        (1, 1, 1)
    );
    assert_ne!(read(&apart), pbf);
    let input = scratch.path().join("single.pbf");
    std::fs::write(&input, &pbf).expect("write fixture");
    let output = Output::new(&input, Overwrite::Replace, &discard).expect("stage output");
    extract(&input, output, &region, &options, &test_host()).expect("extract in place");
    assert!(read(&input) == read(&apart));

    // The second region holds the other node, and nothing else.
    let regions = [region, bbox("1.5,1.5,2.5,2.5")];
    let many = |input: &Path, outputs: [&Path; 2]| {
        let outputs =
            OutputSet::files(outputs, Overwrite::Replace, &discard).expect("stage outputs");
        let options = ExtractManyOptions::default();
        extract_many(input, &regions, outputs, &options, &test_host()).expect("extract")
    };
    let [first, second] = ["first.pbf", "second.pbf"].map(|name| scratch.path().join(name));
    let stats = many(&source, [&first, &second]);
    assert_eq!((stats[0].total_ways(), stats[1].total_ways()), (1, 0));
    assert_eq!(stats[1].nodes_in_region, 1);
    let input = scratch.path().join("many.pbf");
    let other = scratch.path().join("other.pbf");
    std::fs::write(&input, &pbf).expect("write fixture");
    assert_eq!(many(&input, [&other, &input]), stats);
    assert!(read(&other) == read(&first));
    assert!(read(&input) == read(&second));
}

/// `contains_decimicro`, given what a node's `decimicro_*` accessors return,
/// answers as the extract does where the node's coordinate in degrees would
/// round to another place.
#[test]
fn a_region_and_an_extract_place_a_fine_coordinate_alike() {
    let scratch = test_scratch();
    let input = scratch.path().join("fine.pbf");
    let mut builder = BlockBuilder::new();
    builder.add_node(1, 0, 0, std::iter::empty(), None);
    let mut nodes = builder
        .take()
        .expect("encode nodes")
        .expect("node block")
        .to_vec();
    // PrimitiveBlock.lon_offset: 90 nanodegrees, nine tenths of a unit.
    write_varint(&mut nodes, 20 << 3);
    write_varint(&mut nodes, 90);
    std::fs::write(&input, indexed_pbf(&[nodes])).expect("write fixture");

    let region = bbox("-1,-1,0,1");
    let mut seen = 0;
    pbfhogg::ElementReader::open_with(&input, false, &test_host())
        .expect("open fixture")
        .for_each(|element| {
            let Element::DenseNode(node) = element else {
                panic!("a dense node");
            };
            let (lat, lon) = (
                node.decimicro_lat().expect("latitude"),
                node.decimicro_lon().expect("longitude"),
            );
            assert!((node.lon() * 1e7).round() > f64::from(lon));
            assert!(region.contains_decimicro(lat, lon));
            assert!(!region.contains_decimicro(lat, lon + 1));
            seen += 1;
        })
        .expect("read fixture");
    assert_eq!(seen, 1);
    let output = out(scratch.path().join("out.pbf"));
    let options = ExtractOptions::default();
    let stats = extract(&input, output, &region, &options, &test_host()).expect("extract");
    assert_eq!(stats.nodes_in_region, 1);
}

/// Rings that make no region are the caller's fault when built and the
/// input's when read, in the same words. A polygon from GeoJSON is closed,
/// ignores altitudes and has longitude first.
#[test]
fn rings_are_judged_by_where_they_come_from() {
    let line = PolygonRings {
        exterior: vec![(0.0, 0.0), (1.0, 1.0), (2.0, 2.0)],
        holes: Vec::new(),
    };
    let built = Polygon::new(&[vec![line]]).expect_err("a line has no area");
    assert!(matches!(built.kind(), ErrorKind::InvalidArgument { .. }));
    let read =
        Polygon::from_geojson(r#"{"type": "Polygon", "coordinates": [[[0, 0], [1, 1], [2, 2]]]}"#)
            .expect_err("a line has no area");
    assert!(matches!(read.kind(), ErrorKind::InvalidData { .. }));
    assert_eq!(built.to_string(), read.to_string());

    let triangle: Region = Polygon::from_geojson(
        r#"{"type": "Polygon", "coordinates": [[[0, 0, 7], [2, 0, 7], [0, 1, 7]]]}"#,
    )
    .expect("an open triangle with altitudes")
    .into();
    // Latitude first here: the other way round the point is outside.
    assert!(triangle.contains_decimicro(1_000_000, 15_000_000));
    assert!(!triangle.contains_decimicro(15_000_000, 1_000_000));
}
