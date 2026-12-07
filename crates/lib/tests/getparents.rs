//! getparents correctness tests.

use crate::common::{
    TestMember, TestNode, TestRelation, TestWay, node_ids_id_only as node_ids,
    read_all_elements_id_only as read_all_elements, relation_ids_id_only as relation_ids,
    way_ids_id_only as way_ids, write_test_pbf,
};
use pbfhogg::MemberId;
use pbfhogg::getid::parse_ids;
use pbfhogg::getparents::{GetparentsOptions, getparents};
use pbfhogg::write::WriteOptions;

fn ids(strs: &[&str]) -> Vec<String> {
    strs.iter().map(ToString::to_string).collect()
}

fn default_opts() -> GetparentsOptions {
    GetparentsOptions { add_self: false }
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[test]
fn ways_referencing_node() {
    let dir = crate::common::test_scratch();
    let input = dir.path().join("input.osm.pbf");
    let output = dir.path().join("output.osm.pbf");

    write_test_pbf(
        &input,
        &[
            TestNode {
                id: 1,
                lat: 100_000_000,
                lon: 200_000_000,
                tags: vec![],
                meta: None,
            },
            TestNode {
                id: 2,
                lat: 110_000_000,
                lon: 210_000_000,
                tags: vec![],
                meta: None,
            },
            TestNode {
                id: 3,
                lat: 120_000_000,
                lon: 220_000_000,
                tags: vec![],
                meta: None,
            },
        ],
        &[
            TestWay {
                id: 10,
                refs: vec![1, 2],
                tags: vec![("highway", "primary")],
                meta: None,
            },
            TestWay {
                id: 11,
                refs: vec![2, 3],
                tags: vec![("highway", "secondary")],
                meta: None,
            },
            TestWay {
                id: 12,
                refs: vec![3],
                tags: vec![],
                meta: None,
            },
        ],
        &[],
    );

    // Find ways referencing node 2
    let id_set = parse_ids(&ids(&["n2"])).expect("parse ids");
    let stats = getparents(
        &input,
        crate::common::out(&output),
        &id_set,
        &default_opts(),
        &WriteOptions::default(),
        &pbfhogg::HeaderOverrides::default(),
        &crate::common::test_host(),
    )
    .expect("getparents");
    let c = read_all_elements(&output);

    // Ways 10 and 11 reference node 2
    assert_eq!(way_ids(&c), vec![10, 11]);
    assert!(node_ids(&c).is_empty(), "no nodes without --add-self");
    assert_eq!(stats.ways_written, 2);
    assert_eq!(stats.nodes_written, 0);
}

#[test]
fn relations_referencing_way() {
    let dir = crate::common::test_scratch();
    let input = dir.path().join("input.osm.pbf");
    let output = dir.path().join("output.osm.pbf");

    write_test_pbf(
        &input,
        &[],
        &[
            TestWay {
                id: 10,
                refs: vec![1, 2],
                tags: vec![],
                meta: None,
            },
            TestWay {
                id: 11,
                refs: vec![2, 3],
                tags: vec![],
                meta: None,
            },
        ],
        &[
            TestRelation {
                id: 100,
                members: vec![TestMember {
                    id: MemberId::Way(10),
                    role: "outer",
                }],
                tags: vec![("type", "multipolygon")],
                meta: None,
            },
            TestRelation {
                id: 101,
                members: vec![TestMember {
                    id: MemberId::Way(11),
                    role: "inner",
                }],
                tags: vec![("type", "multipolygon")],
                meta: None,
            },
        ],
    );

    // Find relations referencing way 10
    let id_set = parse_ids(&ids(&["w10"])).expect("parse ids");
    let stats = getparents(
        &input,
        crate::common::out(&output),
        &id_set,
        &default_opts(),
        &WriteOptions::default(),
        &pbfhogg::HeaderOverrides::default(),
        &crate::common::test_host(),
    )
    .expect("getparents");
    let c = read_all_elements(&output);

    assert_eq!(relation_ids(&c), vec![100]);
    assert!(way_ids(&c).is_empty());
    assert_eq!(stats.relations_written, 1);
}

#[test]
fn add_self_includes_queried_objects() {
    let dir = crate::common::test_scratch();
    let input = dir.path().join("input.osm.pbf");
    let output = dir.path().join("output.osm.pbf");

    write_test_pbf(
        &input,
        &[
            TestNode {
                id: 1,
                lat: 100_000_000,
                lon: 200_000_000,
                tags: vec![("name", "test")],
                meta: None,
            },
            TestNode {
                id: 2,
                lat: 110_000_000,
                lon: 210_000_000,
                tags: vec![],
                meta: None,
            },
        ],
        &[TestWay {
            id: 10,
            refs: vec![1, 2],
            tags: vec![("highway", "primary")],
            meta: None,
        }],
        &[],
    );

    // Find parents of node 1 WITH --add-self
    let id_set = parse_ids(&ids(&["n1"])).expect("parse ids");
    let opts = GetparentsOptions { add_self: true };
    let stats = getparents(
        &input,
        crate::common::out(&output),
        &id_set,
        &opts,
        &WriteOptions::default(),
        &pbfhogg::HeaderOverrides::default(),
        &crate::common::test_host(),
    )
    .expect("getparents");
    let c = read_all_elements(&output);

    // Node 1 itself + way 10 (references node 1)
    assert_eq!(node_ids(&c), vec![1]);
    assert_eq!(way_ids(&c), vec![10]);
    assert_eq!(stats.nodes_written, 1);
    assert_eq!(stats.ways_written, 1);
}

#[test]
fn no_transitive_relations() {
    let dir = crate::common::test_scratch();
    let input = dir.path().join("input.osm.pbf");
    let output = dir.path().join("output.osm.pbf");

    write_test_pbf(
        &input,
        &[TestNode {
            id: 1,
            lat: 100_000_000,
            lon: 200_000_000,
            tags: vec![],
            meta: None,
        }],
        &[TestWay {
            id: 10,
            refs: vec![1],
            tags: vec![],
            meta: None,
        }],
        &[TestRelation {
            id: 100,
            members: vec![TestMember {
                id: MemberId::Way(10),
                role: "outer",
            }],
            tags: vec![("type", "multipolygon")],
            meta: None,
        }],
    );

    // Find parents of node 1: should find way 10 but NOT relation 100
    // (relation references way, not node directly)
    let id_set = parse_ids(&ids(&["n1"])).expect("parse ids");
    let stats = getparents(
        &input,
        crate::common::out(&output),
        &id_set,
        &default_opts(),
        &WriteOptions::default(),
        &pbfhogg::HeaderOverrides::default(),
        &crate::common::test_host(),
    )
    .expect("getparents");
    let c = read_all_elements(&output);

    assert_eq!(way_ids(&c), vec![10]);
    assert!(relation_ids(&c).is_empty(), "no transitive relations");
    assert_eq!(stats.ways_written, 1);
    assert_eq!(stats.relations_written, 0);
}

#[test]
fn empty_result() {
    let dir = crate::common::test_scratch();
    let input = dir.path().join("input.osm.pbf");
    let output = dir.path().join("output.osm.pbf");

    write_test_pbf(
        &input,
        &[TestNode {
            id: 1,
            lat: 100_000_000,
            lon: 200_000_000,
            tags: vec![],
            meta: None,
        }],
        &[TestWay {
            id: 10,
            refs: vec![1],
            tags: vec![],
            meta: None,
        }],
        &[],
    );

    // Node 999 doesn't exist - no parents found
    let id_set = parse_ids(&ids(&["n999"])).expect("parse ids");
    let stats = getparents(
        &input,
        crate::common::out(&output),
        &id_set,
        &default_opts(),
        &WriteOptions::default(),
        &pbfhogg::HeaderOverrides::default(),
        &crate::common::test_host(),
    )
    .expect("getparents");

    assert_eq!(stats.nodes_written, 0);
    assert_eq!(stats.ways_written, 0);
    assert_eq!(stats.relations_written, 0);
}

// ---------------------------------------------------------------------------
// Kind-claim refusal
// ---------------------------------------------------------------------------

/// Frame ordinal of the way blob: header, nodes, ways, relations.
const WAY_BLOB: usize = 2;

/// A sorted, indexed file with one blob per kind: nodes 1 and 2, way 10
/// over them, relation 30 over the way.
fn write_claim_fixture(path: &std::path::Path) {
    let node = |id| TestNode {
        id,
        lat: 100_000_000,
        lon: 100_000_000,
        tags: vec![],
        meta: None,
    };
    crate::common::write_test_pbf_sorted(
        path,
        &[node(1), node(2)],
        &[TestWay {
            id: 10,
            refs: vec![1, 2],
            tags: vec![],
            meta: None,
        }],
        &[TestRelation {
            id: 30,
            members: vec![TestMember {
                id: MemberId::Way(10),
                role: "",
            }],
            tags: vec![],
            meta: None,
        }],
    );
}

fn run_getparents(input: &std::path::Path, output: &std::path::Path) -> pbfhogg::Result<()> {
    let id_set = parse_ids(&ids(&["n1"]))?;
    getparents(
        input,
        crate::common::out(output),
        &id_set,
        &default_opts(),
        &WriteOptions::default(),
        &pbfhogg::HeaderOverrides::default(),
        &crate::common::test_host(),
    )
    .map(|_| ())
}

const NODE_BLOB: usize = 1;

/// `query` over `input`, every element of the output as (kind, id) in file
/// order, or the run's error.
#[expect(
    clippy::unwrap_in_result,
    reason = "test helper: the command's result is what is under test, the fixture I/O \
              around it is not"
)]
fn parents(
    input: &std::path::Path,
    query: &[&str],
    add_self: bool,
) -> pbfhogg::Result<Vec<(char, i64)>> {
    let id_set = parse_ids(&ids(query)).expect("parse ids");
    let dir = crate::common::test_scratch();
    let output = dir.path().join("out.osm.pbf");
    getparents(
        input,
        crate::common::out(&output),
        &id_set,
        &GetparentsOptions { add_self },
        &WriteOptions::default(),
        &pbfhogg::HeaderOverrides::default(),
        &crate::common::test_host(),
    )?;
    let mut out = Vec::new();
    pbfhogg::ElementReader::open(&output, false)
        .expect("open output")
        .for_each(|element| match element {
            pbfhogg::Element::DenseNode(node) => out.push(('n', node.id())),
            pbfhogg::Element::Node(node) => out.push(('n', node.id())),
            pbfhogg::Element::Way(way) => out.push(('w', way.id())),
            pbfhogg::Element::Relation(relation) => out.push(('r', relation.id())),
            // No other kind exists today; one that did would fail the
            // comparison.
            _ => out.push(('?', 0)),
        })
        .expect("read output");
    Ok(out)
}

/// `query` with `--add-self` over `input`, as [`parents`] gives it.
fn add_self(input: &std::path::Path, query: &[&str]) -> Vec<(char, i64)> {
    parents(input, query, true).expect("getparents")
}

/// The claim fixture with `frame` spliced in before the way blob.
fn with_frame_before_the_way_blob(dir: &std::path::Path, frame: &[u8]) -> std::path::PathBuf {
    let honest = dir.join("honest-for-splice.osm.pbf");
    write_claim_fixture(&honest);
    let bytes = std::fs::read(&honest).expect("read the fixture");
    let split = crate::common::adversarial::locate_blobs(&bytes)[WAY_BLOB].frame_start;
    let mut spliced = bytes[..split].to_vec();
    spliced.extend_from_slice(frame);
    spliced.extend_from_slice(&bytes[split..]);
    let path = dir.join("spliced.osm.pbf");
    std::fs::write(&path, spliced).expect("write the spliced file");
    path
}

/// The payload bytes the positional reader delivered for an `n1` query
/// over `input` (`pipeline_positional_body_bytes`: logical payload bytes of
/// the frames it acquired, whether a body read, a header probe's window or a
/// helper supplied them; zero if the read streamed).
fn payload_bytes_read(input: &std::path::Path) -> u64 {
    let id_set = parse_ids(&ids(&["n1"])).expect("parse ids");
    let dir = crate::common::test_scratch();
    let host = crate::common::test_host();
    getparents(
        input,
        crate::common::out(dir.path().join("out.osm.pbf")),
        &id_set,
        &GetparentsOptions { add_self: false },
        &WriteOptions::default(),
        &pbfhogg::HeaderOverrides::default(),
        &host,
    )
    .expect("getparents");
    let mut bytes = None;
    host.invocation.for_each_counter(|name, value| {
        if name == "pipeline_positional_body_bytes" {
            bytes = Some(value);
        }
    });
    bytes.expect("the read ran positionally")
}

/// The claim fixture's relation blob, after the way blob.
const RELATION_BLOB: usize = 3;

/// A frame of a type this reader does not know is passed over by its
/// extent: an opaque body that is no `Blob` message fails nothing, the
/// parent after it is found, and the read acquires exactly the payloads of
/// the blobs it keeps (the way and relation blobs, for `n1`), so the opaque
/// body never goes through positional payload acquisition. Whether a header
/// probe incidentally touched its bytes is not what this pins.
#[test]
fn an_unknown_frame_is_passed_over_by_its_extent() {
    let dir = crate::common::test_scratch();
    let frame = crate::common::adversarial::raw_frame("x-vendor", &[0xff, 0xff, 0xff, 0xff]);
    let input = with_frame_before_the_way_blob(dir.path(), &frame);
    assert_eq!(
        parents(&input, &["n1"], false).expect("getparents"),
        [('w', 10)]
    );
    let honest = dir.path().join("honest-for-splice.osm.pbf");
    let blobs =
        crate::common::adversarial::locate_blobs(&std::fs::read(&honest).expect("read fixture"));
    let kept: u64 = [WAY_BLOB, RELATION_BLOB]
        .iter()
        .map(|&i| u64::try_from(blobs[i].blob_end - blobs[i].blob_start).expect("fits"))
        .sum();
    assert!(kept > 0);
    assert_eq!(payload_bytes_read(&honest), kept, "honest file");
    assert_eq!(
        payload_bytes_read(&input),
        kept,
        "the unknown frame's body must not be acquired"
    );
}

/// A file that opens with a data frame is header-less whatever its body
/// holds or lacks: a first `OSMData` frame cut short is the missing-header
/// error, judged from its header, not a truncation.
#[test]
fn a_truncated_leading_data_frame_is_header_less() {
    let dir = crate::common::test_scratch();
    let frame = crate::common::adversarial::raw_frame("OSMData", &[0xff; 16]);
    let input = dir.path().join("headless.osm.pbf");
    std::fs::write(&input, &frame[..frame.len() - 4]).expect("write the headless file");
    let err = parents(&input, &["n1"], false).expect_err("a header-less file must be refused");
    assert!(
        matches!(err.kind(), pbfhogg::ErrorKind::MissingHeader),
        "{err:?}"
    );
}

/// An unknown frame still owes its declared extent: one cut short at the end
/// of the file fails the run.
#[test]
fn a_truncated_unknown_frame_fails_the_run() {
    let dir = crate::common::test_scratch();
    let honest = dir.path().join("honest.osm.pbf");
    write_claim_fixture(&honest);
    let mut bytes = std::fs::read(&honest).expect("read the fixture");
    let frame = crate::common::adversarial::raw_frame("x-vendor", &[0xff; 16]);
    bytes.extend_from_slice(&frame[..frame.len() - 4]);
    let input = dir.path().join("truncated.osm.pbf");
    std::fs::write(&input, bytes).expect("write the truncated file");
    let err = parents(&input, &["n1"], false).expect_err("a short frame must fail the run");
    assert!(
        matches!(err.kind(), pbfhogg::ErrorKind::Io(e) if e.kind() == std::io::ErrorKind::UnexpectedEof),
        "{err:?}"
    );
}

/// `--add-self` selects node blobs, and way blobs when no node is queried,
/// by their claimed ID range, believing it (`reference/indexdata-trust.md`):
/// a blob whose claimed range misses the queried ID is not read, so a
/// forged range hides the queried element itself. That a forged range
/// changes the output is the proof the blob was skipped. A way blob is
/// still read whole when a node is queried, whatever its range.
#[test]
fn add_self_selects_node_and_way_blobs_by_claimed_range() {
    let dir = crate::common::test_scratch();
    let honest = dir.path().join("honest.osm.pbf");
    write_claim_fixture(&honest);
    let bytes = std::fs::read(&honest).expect("read the fixture");
    let forge = |blob: usize, kind: u8| {
        let lying =
            crate::common::adversarial::mutate_blob_header_indexdata(&bytes, blob, |index| {
                assert_eq!(index[1], kind, "frame {blob} holds the expected kind");
                index[2..10].copy_from_slice(&100i64.to_le_bytes());
                index[10..18].copy_from_slice(&200i64.to_le_bytes());
            });
        let path = dir.path().join(format!("forged-{blob}.osm.pbf"));
        std::fs::write(&path, lying).expect("write the forged file");
        path
    };
    let nodes_forged = forge(NODE_BLOB, 0);
    let ways_forged = forge(WAY_BLOB, 1);

    let all = |input: &std::path::Path, query: &[&str], expected: &[(char, i64)]| {
        assert_eq!(
            add_self(input, query),
            expected,
            "{query:?} on {}",
            input.display()
        );
    };
    all(&honest, &["n1"], &[('n', 1), ('w', 10)]);
    all(&nodes_forged, &["n1"], &[('w', 10)]);
    all(&honest, &["w10"], &[('w', 10), ('r', 30)]);
    all(&ways_forged, &["w10"], &[('r', 30)]);
    // With a node queried every way blob is read: the forged way range
    // hides nothing.
    all(
        &ways_forged,
        &["n1", "w10"],
        &[('n', 1), ('w', 10), ('r', 30)],
    );
}

/// A blob the selection rejects by its claim owes its framing and declared
/// extent, not a readable payload: the read passes over a node blob whose
/// `Blob` envelope is garbage when no node is queried.
#[test]
fn a_rejected_blob_with_a_malformed_envelope_is_passed_over() {
    let dir = crate::common::test_scratch();
    let honest = dir.path().join("honest.osm.pbf");
    write_claim_fixture(&honest);
    let mut bytes = std::fs::read(&honest).expect("read the fixture");
    let node_blob = crate::common::adversarial::locate_blobs(&bytes)[NODE_BLOB];
    bytes[node_blob.blob_start..node_blob.blob_end].fill(0);
    let garbled = dir.path().join("garbled-nodes.osm.pbf");
    std::fs::write(&garbled, &bytes).expect("write the garbled file");
    assert_eq!(add_self(&garbled, &["w10"]), [('w', 10), ('r', 30)]);
}

/// A way blob claiming relations is scheduled for a node query (any
/// relation may reference the node) and refused after decoding. Before
/// the refusal the way holding the parent of node 1 was dropped from the
/// output with exit 0.
#[test]
fn getparents_refuses_a_way_blob_claiming_relations() {
    let dir = crate::common::test_scratch();
    let honest = dir.path().join("honest.osm.pbf");
    write_claim_fixture(&honest);

    // The honest file finds way 10.
    let ok_output = dir.path().join("ok.osm.pbf");
    run_getparents(&honest, &ok_output).expect("honest claims run");
    assert_eq!(way_ids(&read_all_elements(&ok_output)), vec![10]);

    let bytes = std::fs::read(&honest).expect("read the fixture");
    let lying =
        crate::common::adversarial::mutate_blob_header_indexdata(&bytes, WAY_BLOB, |index| {
            assert_eq!(index[1], 1, "frame {WAY_BLOB} is the way blob");
            index[1] = 2;
        });
    let forged = dir.path().join("forged.osm.pbf");
    std::fs::write(&forged, lying).expect("write the forged file");

    let output = dir.path().join("out.osm.pbf");
    let err = run_getparents(&forged, &output).expect_err("a lying claim must be refused");
    assert!(
        matches!(err.kind(), pbfhogg::ErrorKind::IndexdataMismatch { .. }),
        "{err:?}"
    );
    assert_eq!(
        err.kind_contradiction(),
        Some(pbfhogg::KindContradiction {
            claimed: pbfhogg::ElementKind::Relation,
            found: pbfhogg::ElementKind::Way,
        })
    );
    assert_eq!(err.blob_index(), Some(WAY_BLOB as u64));
    assert!(!output.exists(), "nothing is published on a refusal");
}
