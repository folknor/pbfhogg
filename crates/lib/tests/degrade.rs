//! degrade's library surface where the command line cannot reach it: a
//! `Reencode` with none of its transformations set, and the block cap that
//! only a re-encode carries.
//!
//! The command line asks for a re-encode only through a decode-path flag,
//! so an empty `Reencode` is the library's alone. It is the decode route
//! all the same: the indexdata precondition, ways written without inline
//! coordinates, and the warning a re-encode owes a `LocationsOnWays` input
//! unless `strip_locations` declares the loss intended.

use std::path::Path;
use std::sync::Arc;

use pbfhogg::block_builder::{BlockBuilder, HeaderBuilder};
use pbfhogg::transform::{DegradeFlags, DegradeOptions, Reencode};
use pbfhogg::writer::{Compression, PbfWriter};

/// Nodes 1..=10 and three ways with inline coordinates, under a sorted
/// header declaring `LocationsOnWays`; indexed when `indexed`.
fn write_located(path: &Path, indexed: bool) {
    let header = HeaderBuilder::new()
        .sorted()
        .optional_feature("LocationsOnWays")
        .build()
        .expect("build header");
    let file = std::fs::File::create(path).expect("create fixture");
    let mut writer = PbfWriter::new(std::io::BufWriter::new(file), Compression::default());
    writer.write_header(&header).expect("write header");
    let write = |bb: &mut BlockBuilder, writer: &mut PbfWriter<_>| {
        let bytes = bb.take().expect("take").expect("a block");
        if indexed {
            writer.write_primitive_block(bytes).expect("write block");
        } else {
            writer
                .write_primitive_block_no_indexdata(bytes)
                .expect("write block");
        }
    };
    let mut bb = BlockBuilder::new();
    for id in 1..=10_i64 {
        let at = i32::try_from(id).expect("small") * 1_000;
        bb.add_node(id, at, at, [("n", "v")], None);
    }
    write(&mut bb, &mut writer);
    for id in 1..=3_i64 {
        let refs = [id, id + 1, id + 2];
        let locations: Vec<(i32, i32)> = refs
            .iter()
            .map(|r| {
                let at = i32::try_from(*r).expect("small") * 1_000;
                (at, at)
            })
            .collect();
        bb.add_way_with_locations(id, [("w", "v")], &refs, &locations, None);
    }
    write(&mut bb, &mut writer);
    writer.flush().expect("flush fixture");
}

/// Records the key of every diagnostic the run emits.
#[derive(Default)]
struct Keys(std::sync::Mutex<Vec<String>>);
impl pbfhogg::host::DiagnosticSink for Keys {
    fn event(&self, event: &pbfhogg::host::Event<'_>) {
        self.0.lock().expect("sink").push(event.key.to_owned());
    }
}

/// Records every counter the run emits.
#[derive(Default)]
struct Counters(std::sync::Mutex<Vec<(String, i64)>>);
impl pbfhogg::debug::InstrumentSink for Counters {
    fn marker(&self, _name: &str) {}
    fn counter(&self, name: &str, value: i64) {
        self.0.lock().expect("sink").push((name.to_owned(), value));
    }
}

struct Run {
    result: pbfhogg::Result<pbfhogg::transform::DegradeStats>,
    diagnostics: Vec<String>,
    counters: Vec<(String, i64)>,
}

fn run(input: &Path, output: &Path, flags: DegradeFlags, force: bool) -> Run {
    let keys = Arc::new(Keys::default());
    let counters = Arc::new(Counters::default());
    let mut host = crate::common::test_host();
    host.diagnostics = pbfhogg::host::Diagnostics::new(
        Arc::clone(&keys) as Arc<dyn pbfhogg::host::DiagnosticSink>
    );
    host.invocation = pbfhogg::host::Invocation::with_sink(
        Arc::clone(&counters) as Arc<dyn pbfhogg::debug::InstrumentSink>
    );
    let result = pbfhogg::transform::degrade(
        input,
        crate::common::out_replace(output),
        flags,
        &DegradeOptions {
            allow_unindexed: force,
            ..DegradeOptions::default()
        },
        &host,
    );
    let diagnostics = keys.0.lock().expect("sink").clone();
    let counters = counters.0.lock().expect("sink").clone();
    Run {
        result,
        diagnostics,
        counters,
    }
}

fn reencode(reencode: Reencode) -> DegradeFlags {
    DegradeFlags {
        reencode: Some(reencode),
        ..DegradeFlags::default()
    }
}

const LOSS: &str = "header.way_metadata_loss";

/// `(kind, id)` of every element in `path`, sorted, and how many ways carry
/// inline coordinates.
fn elements(path: &Path) -> (Vec<(u8, i64)>, usize) {
    let mut ids = Vec::new();
    let mut located = 0;
    for blob in pbfhogg::BlobReader::from_path(path).expect("open") {
        let pbfhogg::BlobDecode::OsmData(block) = blob.expect("blob").decode().expect("decode")
        else {
            continue;
        };
        for element in block.elements() {
            match element {
                pbfhogg::Element::DenseNode(n) => ids.push((0, n.id())),
                pbfhogg::Element::Node(n) => ids.push((0, n.id())),
                pbfhogg::Element::Way(w) => {
                    ids.push((1, w.id()));
                    located += usize::from(w.node_locations().next().is_some());
                }
                pbfhogg::Element::Relation(r) => ids.push((2, r.id())),
                _ => {}
            }
        }
    }
    ids.sort_unstable();
    (ids, located)
}

/// An empty `Reencode` re-encodes: every element survives, the ways lose
/// their inline coordinates and the header its `LocationsOnWays`, with the
/// loss warned about; the summary names the operation.
#[test]
fn an_empty_reencode_reencodes_and_warns_of_the_lost_locations() {
    let dir = crate::common::test_scratch();
    let input = dir.path().join("in.osm.pbf");
    let output = dir.path().join("out.osm.pbf");
    write_located(&input, true);

    let (input_ids, input_located) = elements(&input);
    assert_eq!(input_located, 3, "the fixture's ways carry coordinates");

    let done = run(&input, &output, reencode(Reencode::default()), false);
    let stats = done.result.expect("an empty reencode runs");
    assert_eq!(stats.elements_reencoded, 13);
    let (output_ids, output_located) = elements(&output);
    assert_eq!(output_ids, input_ids, "every element survives");
    assert_eq!(
        output_located, 0,
        "a re-encode writes ways without inline coordinates"
    );
    assert!(!crate::common::read_header(&output).has_locations_on_ways());
    assert!(
        done.diagnostics.iter().any(|k| k == LOSS),
        "the lost LocationsOnWays is warned about: {:?}",
        done.diagnostics
    );
    let mut summary = Vec::new();
    stats
        .write_summary(reencode(Reencode::default()), &mut summary)
        .expect("summary");
    let summary = String::from_utf8(summary).expect("utf-8");
    assert!(summary.contains("(applied: reencode)"), "{summary}");
}

/// A run that only edits headers copies its blobs without counting what is in
/// them, and its summary does not say that there was nothing.
#[test]
fn a_header_only_run_reports_blobs_and_no_elements() {
    let dir = crate::common::test_scratch();
    let input = dir.path().join("in.osm.pbf");
    let output = dir.path().join("out.osm.pbf");
    write_located(&input, true);
    let flags = DegradeFlags {
        strip_indexdata: true,
        ..DegradeFlags::default()
    };
    let stats = run(&input, &output, flags, false).result.expect("strip");
    assert_eq!(stats.elements_reencoded, 0);
    assert_eq!(elements(&output).0, elements(&input).0);
    let mut summary = Vec::new();
    stats.write_summary(flags, &mut summary).expect("summary");
    assert_eq!(
        String::from_utf8(summary).expect("utf-8"),
        format!(
            "Degraded {} blobs (applied: strip_indexdata)\n",
            stats.blobs_written
        )
    );
}

/// `strip_locations` asks for the loss, so it is not warned about.
#[test]
fn strip_locations_declares_the_loss_intended() {
    let dir = crate::common::test_scratch();
    let input = dir.path().join("in.osm.pbf");
    let output = dir.path().join("out.osm.pbf");
    write_located(&input, true);

    let done = run(
        &input,
        &output,
        reencode(Reencode {
            strip_locations: true,
            ..Reencode::default()
        }),
        false,
    );
    done.result.expect("strip_locations runs");
    assert!(!crate::common::read_header(&output).has_locations_on_ways());
    assert!(
        !done.diagnostics.iter().any(|k| k == LOSS),
        "{:?}",
        done.diagnostics
    );
}

/// An empty `Reencode` is the decode route, so it refuses unindexed input
/// unless forced, as every re-encode does.
#[test]
fn an_empty_reencode_needs_indexdata_unless_forced() {
    let dir = crate::common::test_scratch();
    let input = dir.path().join("in.osm.pbf");
    let output = dir.path().join("out.osm.pbf");
    write_located(&input, false);

    let refused = run(&input, &output, reencode(Reencode::default()), false);
    let err = refused.result.expect_err("unindexed input is refused");
    assert!(
        matches!(err.kind(), pbfhogg::ErrorKind::MissingIndexdata { .. }),
        "{err:?}"
    );
    assert!(!output.exists(), "a refused run publishes nothing");

    let forced = run(&input, &output, reencode(Reencode::default()), true);
    assert_eq!(forced.result.expect("forced").elements_reencoded, 13);
}

/// A re-encode's node phase starts on the header walk's stream, so node
/// workers run before the walk reaches an unindexed blob past them. The
/// walk's partial-index refusal still decides the run, at that blob, and the
/// staged output the node phase wrote to is never published.
#[test]
fn a_reencode_refuses_a_late_partial_index_after_node_workers_start() {
    let dir = crate::common::test_scratch();
    let input = dir.path().join("late-unindexed.osm.pbf");
    let output = dir.path().join("out.osm.pbf");
    let header = HeaderBuilder::new().sorted().build().expect("build header");
    let mut writer = PbfWriter::new(Vec::new(), Compression::None);
    writer.write_header(&header).expect("write header");
    let mut nodes = BlockBuilder::new();
    nodes.add_node(1, 0, 0, [], None);
    let node = nodes.take().expect("take").expect("a block");
    // The tail lies beyond the scanner queue and the reorder window.
    for _ in 0..2_048 {
        writer.write_primitive_block(node).expect("node");
    }
    let prefix = writer.into_inner().expect("bytes");
    let refuse = |prefix: Vec<u8>| {
        let tail = prefix.len() as u64;
        let mut ways = BlockBuilder::new();
        ways.add_way(1, [], &[1], None);
        let mut writer = PbfWriter::new(prefix, Compression::None);
        writer
            .write_primitive_block_no_indexdata(ways.take().expect("take").expect("a block"))
            .expect("unindexed way");
        std::fs::write(&input, writer.into_inner().expect("bytes")).expect("write fixture");

        let refused = run(&input, &output, reencode(Reencode::default()), false);
        assert!(
            refused
                .counters
                .iter()
                .any(|(name, _)| name == "ordered_pool_result_recv_wait_ns"),
            "the node phase's ordered pool ran"
        );
        let err = refused.result.expect_err("a late partial index is refused");
        assert!(
            matches!(
                err.kind(),
                pbfhogg::ErrorKind::MissingIndexdata { partial: true, .. }
            ),
            "{err:?}"
        );
        assert_eq!(err.blob_index(), Some(2_049));
        assert_eq!(err.byte_offset(), Some(pbfhogg::ByteOffset(tail)));
        assert!(!output.exists(), "a refused run publishes nothing");
    };
    // Valid nodes, and a node payload the workers refuse long before the
    // walk reaches the tail: the walk's refusal wins either way.
    refuse(prefix.clone());
    refuse(crate::common::adversarial::mutate_blob_payload(
        &prefix,
        2,
        |payload| *payload = vec![0xff],
    ));
}

#[test]
fn forced_drop_ids_matches_indexed_output_with_signed_and_repeated_ids() {
    let dir = crate::common::test_scratch();
    let indexed = dir.path().join("indexed.osm.pbf");
    let unindexed = dir.path().join("unindexed.osm.pbf");
    let header = HeaderBuilder::new().build().expect("fixture");
    for (path, indexed) in [(&indexed, true), (&unindexed, false)] {
        let mut writer = PbfWriter::new(
            std::fs::File::create(path).expect("fixture"),
            Compression::None,
        );
        writer.write_header(&header).expect("fixture");
        let write_block = |builder: &mut BlockBuilder, writer: &mut PbfWriter<_>| {
            let block = builder.take().expect("fixture").expect("fixture");
            if indexed {
                writer.write_primitive_block(block).expect("fixture");
            } else {
                writer
                    .write_primitive_block_no_indexdata(block)
                    .expect("fixture");
            }
        };
        let mut builder = BlockBuilder::new();
        for id in [-7, 1] {
            builder.add_node(id, 0, 0, [("n", "v")], None);
        }
        write_block(&mut builder, &mut writer);
        builder.add_way(-7, [("w", "v")], &[-7], None);
        write_block(&mut builder, &mut writer);
        for id in [-7, 2] {
            builder.add_way(id, [("w", "v")], &[-7], None);
        }
        write_block(&mut builder, &mut writer);
        writer.flush().expect("fixture");
    }

    let flags = reencode(Reencode {
        drop_ids: Some(pbfhogg::transform::DropSpec {
            n: std::num::NonZeroU64::new(3).expect("not zero"),
            seed: 42,
        }),
        ..Reencode::default()
    });
    let expected = dir.path().join("expected.osm.pbf");
    let actual = dir.path().join("actual.osm.pbf");
    for (input, output, force) in [(&indexed, &expected, false), (&unindexed, &actual, true)] {
        let stats = run(input, output, flags, force).result.expect("fixture");
        assert_eq!(stats.dropped, 4);
        assert_eq!(stats.elements_reencoded, 1);
        assert_eq!(elements(output).0, [(0, -7)]);
    }
    assert_eq!(
        std::fs::read(expected).expect("fixture"),
        std::fs::read(actual).expect("fixture")
    );
}

/// Forced unindexed blobs that mix kinds, on both decode routes: the first
/// phase that reads every blob (the node phase, or the drop selection)
/// records the kinds each holds, and each later phase reads the blobs
/// holding its kind. Every element of every kind is written once, the mixed
/// blobs' included; a blob holding no element (an empty dense message)
/// writes nothing.
#[test]
fn forced_reencode_routes_mixed_unindexed_blobs_by_their_kinds() {
    use crate::common::groups::{Field, block};
    let dir = crate::common::test_scratch();
    let input = dir.path().join("mixed.osm.pbf");
    crate::common::frame_fixture_blocks(
        &input,
        &[
            block(&[&[Field::Dense(&[])]]),
            block(&[&[Field::Dense(&[1, 2]), Field::Ways(&[10])]]),
            block(&[&[Field::Ways(&[11]), Field::Relations(&[20])]]),
            block(&[&[Field::Dense(&[3])], &[Field::Relations(&[21])]]),
        ],
        crate::common::FixtureFraming::NON_INDEXED,
    );
    let all = [(0, 1), (0, 2), (0, 3), (1, 10), (1, 11), (2, 20), (2, 21)];

    let output = dir.path().join("reencoded.osm.pbf");
    let stats = run(&input, &output, reencode(Reencode::default()), true)
        .result
        .expect("forced re-encode");
    assert_eq!(stats.elements_reencoded, 7);
    assert_eq!(elements(&output).0, all);

    let output = dir.path().join("dropped.osm.pbf");
    let flags = reencode(Reencode {
        drop_ids: Some(pbfhogg::transform::DropSpec {
            n: std::num::NonZeroU64::new(2).expect("not zero"),
            seed: 7,
        }),
        ..Reencode::default()
    });
    let stats = run(&input, &output, flags, true)
        .result
        .expect("forced drop-ids");
    assert_eq!(stats.dropped, 2);
    assert_eq!(stats.elements_reencoded, 5);
    let kept = elements(&output).0;
    assert_eq!(kept.len(), 5);
    assert!(kept.iter().all(|e| all.contains(e)), "{kept:?}");
}

/// On a forced unindexed input the drop selection records the kinds each
/// blob holds and the output phases read only the blobs holding theirs; a
/// blob holding no element at all still goes through the node phase, which
/// validates it whole. Here that blob is an empty dense message whose tag
/// run names a key past the string table: the selection, which checks IDs
/// and framing only, accepts it, and the rewrite refuses it.
#[test]
fn forced_drop_ids_still_validates_a_blob_holding_no_element() {
    use crate::common::groups::{Field, block};
    let dir = crate::common::test_scratch();
    let input = dir.path().join("in.osm.pbf");
    let output = dir.path().join("out.osm.pbf");
    // String table [""], one group whose dense message holds no ID and only
    // a `keys_vals` run (field 10): key 5, then the delimiter.
    let empty_dense_bad_tags = vec![
        0x0a, 2, 0x0a, 0, // stringtable { s: "" }
        0x12, 6, 0x12, 4, 0x52, 2, 5, 0, // primitivegroup { dense { keys_vals } }
    ];
    let flags = reencode(Reencode {
        drop_ids: Some(pbfhogg::transform::DropSpec {
            n: std::num::NonZeroU64::new(1).expect("not zero"),
            seed: 42,
        }),
        ..Reencode::default()
    });
    crate::common::frame_fixture_blocks(
        &input,
        &[block(&[&[Field::Dense(&[1, 2])]])],
        crate::common::FixtureFraming::NON_INDEXED,
    );
    let stats = run(&input, &output, flags, true).result.expect("fixture");
    assert_eq!(stats.elements_reencoded, 1);
    std::fs::remove_file(&output).expect("fixture");

    crate::common::frame_fixture_blocks(
        &input,
        &[block(&[&[Field::Dense(&[1, 2])]]), empty_dense_bad_tags],
        crate::common::FixtureFraming::NON_INDEXED,
    );
    let err = run(&input, &output, flags, true)
        .result
        .expect_err("the rewrite validates the element-free blob");
    assert!(
        err.to_string().contains("stringtable index out of bounds"),
        "a tag index past the string table: {err}"
    );
    assert!(!output.exists(), "a refused run publishes nothing");
}

/// Selecting the IDs to drop does not check tags. The output phase reads the
/// blob again and does, even when every element in it is dropped.
#[test]
fn drop_ids_refuses_a_bad_tag_in_a_blob_dropped_whole() {
    let dir = crate::common::test_scratch();
    let input = dir.path().join("in.osm.pbf");
    let output = dir.path().join("out.osm.pbf");
    let header = HeaderBuilder::new().build().expect("fixture");
    let mut writer = PbfWriter::new(Vec::new(), Compression::None);
    writer.write_header(&header).expect("fixture");
    let mut nodes = BlockBuilder::new();
    nodes.add_node(1, 0, 0, [("n", "v")], None);
    writer
        .write_primitive_block(nodes.take().expect("fixture").expect("fixture"))
        .expect("fixture");
    let honest = writer.into_inner().expect("fixture");
    // The dense `keys_vals` column: field 10, three bytes, key 1, value 2 and
    // the delimiter. The value becomes an index past the string table.
    let column = [0x52, 3, 1, 2, 0];
    let mut found = false;
    let bad = crate::common::adversarial::mutate_blob_payload(&honest, 1, |payload| {
        if let Some(at) = payload.windows(column.len()).position(|w| w == column) {
            payload[at + 3] = 99;
            found = true;
        }
    });
    assert!(found, "the fixture's tag column");

    let flags = reencode(Reencode {
        drop_ids: Some(pbfhogg::transform::DropSpec {
            n: std::num::NonZeroU64::new(1).expect("not zero"),
            seed: 42,
        }),
        ..Reencode::default()
    });
    std::fs::write(&input, honest).expect("fixture");
    let stats = run(&input, &output, flags, false).result.expect("fixture");
    assert_eq!(stats.elements_reencoded, 0);
    std::fs::remove_file(&output).expect("fixture");

    std::fs::write(&input, bad).expect("fixture");
    let err = run(&input, &output, flags, false)
        .result
        .expect_err("a tag index past the string table is refused");
    assert!(
        matches!(
            err.kind(),
            pbfhogg::ErrorKind::StringtableIndexOutOfBounds { index: 99 }
        ),
        "{err:?}"
    );
    assert!(!output.exists(), "a refused run publishes nothing");
}

/// Neither unsort shape exists at a block cap of 1: one element per blob
/// leaves no room for an intra-blob inversion, and single-element blobs of
/// distinct IDs never overlap. Both modes refuse before writing anything.
#[test]
fn both_unsort_modes_refuse_a_block_cap_of_one() {
    let dir = crate::common::test_scratch();
    let input = dir.path().join("in.osm.pbf");
    let output = dir.path().join("out.osm.pbf");
    write_located(&input, true);

    for mode in [
        pbfhogg::transform::Unsort::CrossBlob,
        pbfhogg::transform::Unsort::IntraBlob,
    ] {
        let refused = run(
            &input,
            &output,
            reencode(Reencode {
                unsort: Some(mode),
                block_cap: std::num::NonZeroUsize::MIN,
                ..Reencode::default()
            }),
            false,
        );
        let err = refused.result.expect_err("a cap of 1 is refused");
        assert!(
            matches!(err.kind(), pbfhogg::ErrorKind::InvalidArgument { .. }),
            "{mode:?}: {err:?}"
        );
        assert!(
            !output.exists(),
            "{mode:?}: a refused run publishes nothing"
        );
    }
}

/// The block cap is a re-encode setting: a re-encode reports the one it
/// used, the header-only passthrough reports none.
#[test]
fn only_a_reencode_reports_a_block_cap() {
    let dir = crate::common::test_scratch();
    let input = dir.path().join("in.osm.pbf");
    let output = dir.path().join("out.osm.pbf");
    write_located(&input, true);
    let cap = |counters: &[(String, i64)]| -> Vec<i64> {
        counters
            .iter()
            .filter(|(name, _)| name == "degrade_block_cap")
            .map(|(_, value)| *value)
            .collect()
    };

    let reencoded = run(
        &input,
        &output,
        reencode(Reencode {
            block_cap: std::num::NonZeroUsize::new(4).expect("non-zero"),
            ..Reencode::default()
        }),
        false,
    );
    reencoded.result.expect("reencode");
    assert_eq!(cap(&reencoded.counters), [4]);

    let passthrough = run(
        &input,
        &output,
        DegradeFlags {
            strip_indexdata: true,
            ..DegradeFlags::default()
        },
        false,
    );
    passthrough.result.expect("passthrough");
    assert_eq!(cap(&passthrough.counters), Vec::<i64>::new());
}
