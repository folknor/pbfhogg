//! `pbfhogg::geojson` as an application calls it, with no other feature on.
//! What the text of a feature looks like in every case is tested where it is
//! formatted, and through the command line.

use std::cell::RefCell;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::rc::Rc;

use pbfhogg::geo::Bbox;
use pbfhogg::geojson::{
    ExportFormat, ExportKinds, ExportOptions, LocateAndExportWaysOptions, LocateAndExportWaysStats,
    export, locate_and_export_ways,
};
use pbfhogg::write::PbfWriter;
use pbfhogg::write::{BlockBuilder, HeaderBuilder};
use pbfhogg::{Compression, ErrorKind, HeaderBlock};

use crate::common::{
    TestNode, TestWay, scratch_in, test_host, test_scratch, write_multi_block_test_pbf,
};

/// A writer that no other thread could be given.
#[derive(Clone, Default)]
struct Shared(Rc<RefCell<Vec<u8>>>);

impl Shared {
    fn text(&self) -> String {
        String::from_utf8(self.0.borrow().clone()).expect("UTF-8")
    }
}

impl Write for Shared {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        self.0.borrow_mut().write(buf)
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

type Tags = &'static [(&'static str, &'static str)];

/// A writer that fails once it would take more than `room` bytes.
struct Full {
    room: usize,
    taken: Vec<u8>,
}

impl Write for Full {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        if self.taken.len() + buf.len() > self.room {
            return Err(std::io::ErrorKind::StorageFull.into());
        }
        self.taken.write(buf)
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

/// Nodes 1 to 3 without tags, city 4, and `ways` in blobs of two, without
/// locations.
fn plain_pbf(dir: &Path, ways: &[(i64, &[i64], Tags)]) -> PathBuf {
    let node = |id, lat, lon, tags: Tags| TestNode {
        id,
        lat,
        lon,
        tags: tags.to_vec(),
        meta: None,
    };
    let nodes = [
        node(1, 0, 0, &[]),
        node(2, 0, 10_000_000, &[]),
        node(3, 5_000_000, 0, &[]),
        node(4, 5, 7, &[("place", "city"), ("name", "Null")]),
    ];
    let ways: Vec<_> = ways
        .iter()
        .map(|(id, refs, tags)| TestWay {
            id: *id,
            refs: refs.to_vec(),
            tags: tags.to_vec(),
            meta: None,
        })
        .collect();
    let path = dir.join("plain.osm.pbf");
    write_multi_block_test_pbf(&path, &nodes, &ways, &[], 2);
    path
}

/// A node with a name and a way with its locations, each in a blob of its own.
fn located_pbf(dir: &Path) -> PathBuf {
    let path = dir.join("located.osm.pbf");
    let file = std::fs::File::create(&path).expect("create");
    let mut writer = PbfWriter::new(file, Compression::default());
    let header = HeaderBuilder::new()
        .sorted()
        .optional_feature(HeaderBlock::LOCATIONS_ON_WAYS)
        .build()
        .expect("header");
    writer.write_header(&header).expect("write header");
    let mut builder = BlockBuilder::new();
    builder.add_node(1, 0, 0, [("name", "one")], None);
    let block = builder.take().expect("take").expect("block").to_vec();
    writer.write_primitive_block(&block).expect("write nodes");
    builder.add_way_with_locations(
        10,
        [("highway", "path")],
        &[1, 2],
        &[(0, 0), (0, 10_000_000)],
        None,
    );
    let block = builder.take().expect("take").expect("block").to_vec();
    writer.write_primitive_block(&block).expect("write ways");
    writer.flush().expect("flush");
    path
}

const PATH: Tags = &[("highway", "path")];

#[test]
fn nodes_of_a_file_without_way_locations() {
    let dir = test_scratch();
    let input = plain_pbf(dir.path(), &[(10, &[1, 2], PATH)]);
    let mut output = Shared::default();
    let options = ExportOptions {
        kinds: ExportKinds::Nodes,
        expressions: vec!["n/place".parse().expect("expression")],
        properties: Some(["name".to_owned()].into()),
        ..ExportOptions::default()
    };
    let stats = export(&input, &mut output, &options, &test_host()).expect("export");
    assert_eq!(stats.nodes_written, 1);
    assert_eq!(stats.features_written(), 1);
    assert_eq!(stats.nodes_without_tag_properties, 3);
    assert_eq!(
        output.text(),
        "{\"type\":\"Feature\",\
         \"geometry\":{\"type\":\"Point\",\"coordinates\":[0.0000007,0.0000005]},\
         \"properties\":{\"@id\":4,\"@type\":\"node\",\"name\":\"Null\"}}\n"
    );

    // Selected or not, ways are refused by what the header says, and an element
    // is judged by the tags that are written.
    let mut output = Vec::new();
    let error = export(
        &input,
        &mut output,
        &ExportOptions {
            expressions: options.expressions.clone(),
            ..ExportOptions::default()
        },
        &test_host(),
    )
    .expect_err("the ways have no locations");
    assert!(
        matches!(error.kind(), ErrorKind::MissingFeature(_)),
        "{error:?}"
    );
    assert!(output.is_empty());
    let none = ExportOptions {
        properties: Some(Default::default()),
        ..options
    };
    let stats = export(&input, &mut output, &none, &test_host()).expect("export");
    assert_eq!(stats.features_written(), 0);
    assert_eq!(stats.nodes_without_tag_properties, 4);
}

#[test]
fn nodes_and_ways_of_a_file_with_way_locations() {
    let dir = test_scratch();
    let input = located_pbf(dir.path());
    let mut output = Vec::new();
    let options = ExportOptions {
        format: ExportFormat::FeatureCollection,
        ..ExportOptions::default()
    };
    let stats = export(&input, &mut output, &options, &test_host()).expect("export");
    assert_eq!((stats.nodes_written, stats.ways_written), (1, 1));
    assert_eq!(
        String::from_utf8(output).expect("UTF-8"),
        "{\"type\":\"FeatureCollection\",\"features\":[\
         {\"type\":\"Feature\",\"geometry\":{\"type\":\"Point\",\"coordinates\":[0,0]},\
         \"properties\":{\"@id\":1,\"@type\":\"node\",\"name\":\"one\"}},\
         {\"type\":\"Feature\",\"geometry\":{\"type\":\"LineString\",\
         \"coordinates\":[[0,0],[1,0]]},\
         \"properties\":{\"@id\":10,\"@type\":\"way\",\"highway\":\"path\"}}]}\n"
    );
}

/// A blob of ways that claims to hold relations is skipped, and its ways are
/// missing without an error. One that claims nodes is refused. Both are exported
/// if the indexdata is distrusted, but a file with indexdata on only some of its
/// blobs never is. The join refuses a false kind.
#[test]
fn a_false_claim_hides_ways_unless_it_is_distrusted() {
    let dir = test_scratch();
    let forge = |input: &Path, change: &dyn Fn(&mut Vec<u8>)| {
        let bytes = std::fs::read(input).expect("read");
        // The header is frame 0, the ways are the last frame.
        let frames = pbfhogg::BlobReader::from_path(input).expect("open").count();
        let forged =
            crate::common::adversarial::mutate_blob_header_indexdata(&bytes, frames - 1, |index| {
                assert_eq!(index[1], 1, "the blob claims ways");
                change(index);
            });
        std::fs::write(input, forged).expect("write");
    };
    let run = |input: &Path, distrust_blob_indexes| {
        let options = ExportOptions {
            distrust_blob_indexes,
            ..ExportOptions::default()
        };
        export(input, &mut Vec::new(), &options, &test_host())
            .map(|stats| (stats.nodes_written, stats.ways_written))
    };

    let input = located_pbf(dir.path());
    forge(&input, &|index| index[1] = 2);
    assert_eq!(run(&input, false).expect("export"), (1, 0));
    assert_eq!(run(&input, true).expect("export"), (1, 1));

    let input = located_pbf(dir.path());
    forge(&input, &|index| index[1] = 0);
    let error = run(&input, false).expect_err("the claim is false");
    assert!(
        matches!(error.kind(), ErrorKind::IndexdataMismatch { .. }),
        "{error:?}"
    );
    assert_eq!(run(&input, true).expect("export"), (1, 1));

    let input = located_pbf(dir.path());
    // No version has a first byte of 0, so the blob counts as one without.
    forge(&input, &|index| index[0] = 0);
    for distrust in [false, true] {
        let error = run(&input, distrust).expect_err("partially indexed");
        assert!(
            matches!(
                error.kind(),
                ErrorKind::MissingIndexdata { partial: true, .. }
            ),
            "{error:?}"
        );
    }

    let input = plain_pbf(dir.path(), &[(10, &[1, 2], PATH)]);
    forge(&input, &|index| index[1] = 2);
    let error = locate(dir.path(), &input, &mut Vec::new(), &Default::default())
        .expect_err("the claim is false");
    assert!(
        matches!(error.kind(), ErrorKind::IndexdataMismatch { .. }),
        "{error:?}"
    );
}

#[allow(
    clippy::unwrap_in_result,
    reason = "the result is what is tested, the rest is its scratch"
)]
fn locate(
    dir: &Path,
    input: &Path,
    output: &mut impl Write,
    options: &LocateAndExportWaysOptions,
) -> pbfhogg::Result<LocateAndExportWaysStats> {
    let parent = dir.join("scratch");
    std::fs::create_dir_all(&parent).expect("scratch parent");
    let result = locate_and_export_ways(input, output, scratch_in(&parent), options, &test_host());
    let left = std::fs::read_dir(&parent).expect("scratch parent").count();
    assert_eq!(left, 0, "the scratch directory is removed");
    result
}

#[test]
fn ways_get_the_locations_of_their_nodes() {
    let dir = test_scratch();
    let area: Tags = &[("building", "yes")];
    let input = plain_pbf(
        dir.path(),
        &[
            (10, &[1, 2], PATH),
            (11, &[1, 3, 2, 1], area),
            (12, &[1, 2], &[]),
            (13, &[1, 1, 1, 1], area),
        ],
    );
    let mut output = Shared::default();
    let stats = locate(dir.path(), &input, &mut output, &Default::default()).expect("export");
    assert_eq!(
        (
            stats.ways_written,
            stats.ways_without_tag_properties,
            stats.ways_with_invalid_geometry,
            stats.missing_locations,
        ),
        (2, 1, 1, 0)
    );
    assert_eq!(
        output.text(),
        "{\"type\":\"Feature\",\"geometry\":{\"type\":\"LineString\",\
         \"coordinates\":[[0,0],[1,0]]},\
         \"properties\":{\"@id\":10,\"@type\":\"way\",\"highway\":\"path\"}}\n\
         {\"type\":\"Feature\",\"geometry\":{\"type\":\"Polygon\",\
         \"coordinates\":[[[0,0],[1,0],[0,0.5],[0,0]]]},\
         \"properties\":{\"@id\":11,\"@type\":\"way\",\"building\":\"yes\"}}\n"
    );
}

/// The number of missing locations is known only at the end, but no feature with
/// one is written before that, and none after the first. Way 31 is not
/// chosen, so its missing node does not count.
#[test]
fn no_missing_location_reaches_the_writer_unless_they_are_ignored() {
    let dir = test_scratch();
    // Two ways to a blob.
    let input = plain_pbf(
        dir.path(),
        &[
            (10, &[1, 2], PATH),
            (11, &[1, 3], PATH),
            (20, &[1, 2], PATH),
            (21, &[1, 98, 98], PATH),
            (30, &[1, 2], PATH),
            (31, &[1, 99], &[]),
            (40, &[1, 2], PATH),
        ],
    );
    let path = |id, locations: &str| {
        format!(
            "{{\"type\":\"Feature\",\"geometry\":{{\"type\":\"LineString\",\"coordinates\":\
             [{locations}]}},\"properties\":{{\"@id\":{id},\"@type\":\"way\",\
             \"highway\":\"path\"}}}}"
        )
    };
    let good = [path(10, "[0,0],[1,0]"), path(11, "[0,0],[0,0.5]")];
    let rest = [
        path(20, "[0,0],[1,0]"),
        path(21, "[0,0],[0,0],[0,0]"),
        path(30, "[0,0],[1,0]"),
        path(40, "[0,0],[1,0]"),
    ];
    for (format, start, between, end) in [
        (ExportFormat::NewlineDelimited, "", "\n", "\n"),
        (
            ExportFormat::FeatureCollection,
            "{\"type\":\"FeatureCollection\",\"features\":[",
            ",",
            "]}\n",
        ),
    ] {
        let mut options = LocateAndExportWaysOptions {
            format,
            ..LocateAndExportWaysOptions::default()
        };
        let mut withheld = format!("{start}{}", good.join(between));
        if format == ExportFormat::NewlineDelimited {
            withheld.push('\n');
        }
        // A writer that takes the good features and fails at one byte more is
        // never asked to: the error is that of the missing nodes.
        for room in [usize::MAX, withheld.len()] {
            let mut output = Full {
                room,
                taken: Vec::new(),
            };
            let error =
                locate(dir.path(), &input, &mut output, &options).expect_err("nodes are missing");
            assert!(
                matches!(
                    error.kind(),
                    ErrorKind::MissingNodeLocations { count: 2, .. }
                ),
                "{error:?}"
            );
            assert_eq!(String::from_utf8_lossy(&output.taken), withheld);
        }
        // One that fails before that is what the run fails for.
        let mut output = Full {
            room: withheld.len() - 1,
            taken: Vec::new(),
        };
        let error =
            locate(dir.path(), &input, &mut output, &options).expect_err("the writer is full");
        assert!(matches!(error.kind(), ErrorKind::Io(_)), "{error:?}");

        options.ignore_missing_nodes = true;
        let mut output = Shared::default();
        let stats = locate(dir.path(), &input, &mut output, &options).expect("export");
        assert_eq!((stats.ways_written, stats.missing_locations), (6, 2));
        let all = [&good[..], &rest[..]].concat().join(between);
        assert_eq!(output.text(), format!("{start}{all}{end}"));
    }
}

/// What the export does not write cannot fail it, whichever table the memory
/// allows: a node that no way refers to and whose time has no PBF form, a
/// relation blob with a false count, and nodes of ways that are not chosen, be
/// they missing, in two places or off the globe.
#[allow(clippy::too_many_lines)] // one input, told once
#[test]
fn what_is_not_exported_does_not_fail_the_export() {
    use crate::common::{FixtureFraming, encode_fixture_blocks, frame_fixture_blocks};

    let dir = test_scratch();
    let input = dir.path().join("in.osm.pbf");
    let node = |id, lat, tags: Tags, timestamp: Option<i64>| TestNode {
        id,
        lat,
        lon: 0,
        tags: tags.to_vec(),
        meta: timestamp.map(|timestamp| crate::common::TestMeta {
            timestamp,
            ..Default::default()
        }),
    };
    let nodes = [
        node(1, 0, &[], None),
        node(2, 10_000_000, &[], None),
        // In units of two seconds, not a number of seconds that fits.
        node(5, 0, &[("place", "city")], Some(i64::MAX)),
        node(6, 1, &[], None),
        node(6, 2, &[], None),
        node(7, 910_000_000, &[], None),
    ];
    let way = |id, refs: &[i64], tags: Tags| TestWay {
        id,
        refs: refs.to_vec(),
        tags: tags.to_vec(),
        meta: None,
    };
    let area: Tags = &[("building", "yes")];
    let unchosen = [
        way(20, &[1, 99], area),
        way(21, &[1, 6], area),
        way(22, &[1, 7], area),
        way(23, &[98], &[]),
    ];
    let relation = crate::common::TestRelation {
        id: 1,
        members: vec![],
        tags: vec![],
        meta: None,
    };
    let options = LocateAndExportWaysOptions {
        expressions: vec!["w/highway".parse().expect("expression")],
        bbox: Some(Bbox::try_new(-1.0, -1.0, 1.0, 1.0).expect("box")),
        ..Default::default()
    };
    let mut wrong = Vec::new();
    for memory_available in [Some(8 << 30), None] {
        let mut host = test_host();
        host.resources = std::sync::Arc::new(pbfhogg::host::Fixed {
            memory_available,
            ..crate::common::fixed_resources()
        });
        let run = || {
            let mut output = Vec::new();
            let scratch = scratch_in(dir.path());
            locate_and_export_ways(&input, &mut output, scratch, &options, &host)
                .map(|stats| (stats, String::from_utf8(output).expect("UTF-8")))
        };
        // The time of node 5, the count of the relations, each way, all of them.
        for cause in [
            "node 5", "count", "way 20", "way 21", "way 22", "way 23", "all",
        ] {
            let has = |name: &str| cause == name || cause == "all";
            let mut nodes = nodes.to_vec();
            nodes.retain(|node| node.id != 5 || has("node 5"));
            let mut ways = vec![way(10, &[1, 2], PATH)];
            ways.extend(
                unchosen
                    .iter()
                    .filter(|w| has(&format!("way {}", w.id)))
                    .cloned(),
            );
            let relations = [relation.clone()];
            let mut blocks = encode_fixture_blocks(&nodes, &ways, &relations, Some(100));
            if has("node 5") {
                // PrimitiveBlock.date_granularity, a varint: 2000 ms.
                blocks[0].extend_from_slice(&[0x90, 0x01, 0xd0, 0x0f]);
            }
            frame_fixture_blocks(&input, &blocks, FixtureFraming::INDEXED);
            if has("count") {
                let bytes = std::fs::read(&input).expect("read");
                let bytes =
                    crate::common::adversarial::mutate_blob_header_indexdata(&bytes, 3, |index| {
                        assert_eq!(index[1], 2, "the last blob claims relations");
                        index[18] += 1;
                    });
                std::fs::write(&input, bytes).expect("write");
            }
            match run() {
                Ok((stats, text)) => {
                    assert_eq!((stats.ways_written, stats.missing_locations), (1, 0));
                    assert!(text.contains("[[0,0],[0,1]]"), "{text}");
                }
                Err(error) => wrong.push(format!("{cause}, {memory_available:?}: {error}")),
            }
        }

        // Each of the nodes does fail an export of the way that needs it.
        for (way, want) in unchosen
            .iter()
            .zip(["way node references", "different", "domain"])
        {
            let mut way = way.clone();
            way.tags = PATH.to_vec();
            write_multi_block_test_pbf(&input, &nodes, &[way], &[], 100);
            let error = run().expect_err("the way needs the node");
            assert!(error.to_string().contains(want), "{error}");
        }
    }
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
}

/// Input that is refused by its header or its first blob leaves the writer
/// untouched, also for a format that starts with something.
#[test]
fn nothing_is_written_for_input_that_is_refused_at_once() {
    use crate::common::{FixtureFraming, encode_fixture_blocks, frame_fixture_blocks};

    let dir = test_scratch();
    let input = dir.path().join("in.osm.pbf");
    let blocks = encode_fixture_blocks(&crate::common::generate_nodes(3, 1), &[], &[], None);
    let options = LocateAndExportWaysOptions {
        format: ExportFormat::FeatureCollection,
        ..LocateAndExportWaysOptions::default()
    };
    for framing in [
        FixtureFraming::INDEXED.unsorted(),
        FixtureFraming::NON_INDEXED,
    ] {
        frame_fixture_blocks(&input, &blocks, framing);
        let mut output = Vec::new();
        let error = locate(dir.path(), &input, &mut output, &options).expect_err("refused");
        let refused = if framing.sorted {
            matches!(error.kind(), ErrorKind::MissingIndexdata { .. })
        } else {
            matches!(error.kind(), ErrorKind::Unsorted { .. })
        };
        assert!(refused, "{error:?}");
        assert!(output.is_empty());
    }
}

/// A box is checked before the input is looked for, by the rule for every
/// operation: equal edges are fine.
#[test]
fn an_invalid_box_is_refused() {
    let dir = test_scratch();
    let missing = dir.path().join("missing.osm.pbf");
    let point = Bbox {
        min_lon: 0.0,
        min_lat: 0.0,
        max_lon: 0.0,
        max_lat: 0.0,
    };
    for bbox in [
        Bbox {
            max_lat: f64::NAN,
            ..point
        },
        Bbox {
            max_lon: -1.0,
            ..point
        },
        Bbox {
            max_lon: 181.0,
            ..point
        },
    ] {
        let bbox = Some(bbox);
        let options = ExportOptions {
            format: ExportFormat::FeatureCollection,
            bbox,
            ..ExportOptions::default()
        };
        let located = LocateAndExportWaysOptions {
            format: ExportFormat::FeatureCollection,
            bbox,
            ..LocateAndExportWaysOptions::default()
        };
        let mut output = Vec::new();
        for error in [
            export(&missing, &mut output, &options, &test_host()).err(),
            locate(dir.path(), &missing, &mut output, &located).err(),
        ] {
            let error = error.expect("refused");
            assert!(
                matches!(error.kind(), ErrorKind::InvalidArgument { .. }),
                "{error:?}"
            );
        }
        assert!(output.is_empty());
    }
    let options = ExportOptions {
        bbox: Some(point),
        ..ExportOptions::default()
    };
    let input = located_pbf(dir.path());
    let stats = export(&input, &mut Vec::new(), &options, &test_host()).expect("export");
    assert_eq!((stats.nodes_written, stats.ways_written), (1, 1));
}

/// The writer is flushed, and a failure to is an error though every byte has been
/// written.
#[test]
fn a_failed_flush_is_an_error() {
    struct NoFlush(Vec<u8>);
    impl Write for NoFlush {
        fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
            self.0.write(buf)
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Err(std::io::ErrorKind::StorageFull.into())
        }
    }
    let dir = test_scratch();
    let input = located_pbf(dir.path());
    let mut output = NoFlush(Vec::new());
    let error = export(&input, &mut output, &ExportOptions::default(), &test_host())
        .expect_err("the flush fails");
    assert!(matches!(error.kind(), ErrorKind::Io(_)), "{error:?}");
    assert_eq!(output.0.iter().filter(|&&byte| byte == b'\n').count(), 2);

    let input = plain_pbf(dir.path(), &[(10, &[1, 2], PATH)]);
    let mut output = NoFlush(Vec::new());
    let error =
        locate(dir.path(), &input, &mut output, &Default::default()).expect_err("the flush fails");
    assert!(matches!(error.kind(), ErrorKind::Io(_)), "{error:?}");
    assert_eq!(output.0.last(), Some(&b'\n'));
}

/// A write that fails does not interrupt a read that the pipe of the input
/// leaves waiting. The run ends as soon as that read returns, with the error of
/// the write.
#[cfg(unix)]
#[test]
fn a_failed_write_ends_the_run_once_the_pipe_gives_way() {
    use std::sync::mpsc;

    struct Failing(mpsc::Sender<()>);
    impl Write for Failing {
        fn write(&mut self, _: &[u8]) -> std::io::Result<usize> {
            self.0.send(()).ok();
            Err(std::io::ErrorKind::StorageFull.into())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }

    let _bound = pbfhogg_test_scratch::HangBound::arm(
        pbfhogg::TEST_HANG_BOUND,
        pbfhogg::TEST_HANG_REPORT_GRACE,
        "the export or the feeder of its pipe did not end",
    );
    let dir = test_scratch();
    let bytes = std::fs::read(located_pbf(dir.path())).expect("read");
    let fifo = crate::common::make_fifo(dir.path(), "in.fifo");
    let (failed, seen) = mpsc::channel();
    let result = std::thread::scope(|scope| {
        let (fifo, bytes) = (&fifo, &bytes);
        scope.spawn(move || {
            let mut pipe = std::fs::OpenOptions::new()
                .write(true)
                .open(fifo)
                .expect("open the pipe");
            // All but the end of the last blob: the read waits for that.
            pipe.write_all(&bytes[..bytes.len() - 1]).expect("feed");
            seen.recv().expect("the write of the node failed");
        });
        export(
            fifo,
            &mut Failing(failed),
            &ExportOptions::default(),
            &test_host(),
        )
    });
    let error = result.expect_err("the write failed");
    assert!(
        matches!(error.kind(), ErrorKind::Io(io) if io.kind() == std::io::ErrorKind::StorageFull),
        "{error:?}"
    );
}

/// A cancellation from inside the caller's writer, in any of its writes or in
/// the flush after the last, fails the export as cancelled. What has been
/// written by then is the start of the whole output.
#[test]
fn a_cancellation_from_the_writer_ends_the_export() {
    use pbfhogg::host::Invocation;

    /// Cancels in the call numbered `at`, writes and flushes counted alike.
    struct Cancelling {
        invocation: Invocation,
        at: usize,
        calls: usize,
        /// The number of the call, and the bytes taken before it.
        flushes: Vec<(usize, usize)>,
        taken: Vec<u8>,
    }
    impl Cancelling {
        fn call(&mut self) {
            if self.calls == self.at {
                let outcome = self.invocation.cancel();
                assert!(
                    !matches!(outcome, pbfhogg::CancelOutcome::Ended),
                    "the run is still going: {outcome:?}"
                );
            }
            self.calls += 1;
        }
    }
    impl Write for Cancelling {
        fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
            self.call();
            self.taken.write(buf)
        }
        fn flush(&mut self) -> std::io::Result<()> {
            self.flushes.push((self.calls, self.taken.len()));
            self.call();
            Ok(())
        }
    }

    let dir = test_scratch();
    let located = located_pbf(dir.path());
    let plain = plain_pbf(
        dir.path(),
        &[
            (10, &[1, 2], PATH),
            (11, &[1, 3], PATH),
            (20, &[2, 3], PATH),
        ],
    );
    for format in [
        ExportFormat::NewlineDelimited,
        ExportFormat::FeatureCollection,
    ] {
        for locates in [false, true] {
            let run = |at| {
                let host = test_host();
                let mut output = Cancelling {
                    invocation: host.invocation.clone(),
                    at,
                    calls: 0,
                    flushes: Vec::new(),
                    taken: Vec::new(),
                };
                let result = if locates {
                    let options = LocateAndExportWaysOptions {
                        format,
                        ..LocateAndExportWaysOptions::default()
                    };
                    let scratch = scratch_in(dir.path());
                    locate_and_export_ways(&plain, &mut output, scratch, &options, &host).map(drop)
                } else {
                    let options = ExportOptions {
                        format,
                        ..ExportOptions::default()
                    };
                    export(&located, &mut output, &options, &host).map(drop)
                };
                (result, output)
            };
            let what = format!("{format:?}, locating {locates}");
            let (result, whole) = run(usize::MAX);
            result.unwrap_or_else(|e| panic!("{what}: {}", e.report()));
            assert!(whole.calls > 2, "{what}: {} calls", whole.calls);
            assert_eq!(
                whole.flushes,
                [(whole.calls - 1, whole.taken.len())],
                "{what}: one flush, after every byte"
            );
            for at in 0..whole.calls {
                let (result, output) = run(at);
                let Err(error) = result else {
                    panic!("{what}: cancelled in call {at} and not failed");
                };
                assert!(error.is_cancelled(), "{what}, call {at}: {error:?}");
                assert!(output.calls > at, "{what}: call {at} was made");
                if at == whole.calls - 1 {
                    assert_eq!(output.taken, whole.taken, "{what}: cancelled in the flush");
                }
                assert!(
                    whole.taken.starts_with(&output.taken),
                    "{what}, call {at}: {}",
                    String::from_utf8_lossy(&output.taken)
                );
            }
        }
    }
}
