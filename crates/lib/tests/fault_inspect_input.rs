//! inspect against an input renamed over mid-run, through the fault plan on
//! the run's token (`arm_input_replacement`, see `pbfhogg::test_hooks`).
//!
//! Each library entry decides for itself whether it pins:
//!
//! - `inspect_report` pins when its walk over the claims may do, since a data
//!   blob without indexdata sends it back to the start for a full decode:
//!   one open (the header walk) on indexed input, two (the walk, then the
//!   decode) on unindexed input. A run that only decodes (`--extended`,
//!   `--locations`, `--distrust-metadata`) opens once and takes no pin, so a
//!   path is opened plainly and a FIFO serves it; through a caller's pin its
//!   one open is observable. It is `summarize_blob_indexes` and `summarize`
//!   under one pin, so what holds for its opens holds for theirs.
//! - `measure_node_coordinates` pins and opens twice: the indexdata probe, then the
//!   schedule walk whose descriptor the classify pool preads. Told to distrust
//!   the indexdata, it has nothing to probe and opens once.
//! - `find_element` opens once and takes no pin.
//! - `inspect_header` opens once and takes no pin; the file size comes from
//!   that open's descriptor.
//!
//! Every open is taken on the calling thread, one at a time, so the counts
//! are exact. The replacement differs from the input in its element counts,
//! node coordinates and size, so a read of it shows in any report.

use crate::pinned_cell::{self, Arm, Cell, Judged};

use std::path::Path;

use pbfhogg::InputSource;
use pbfhogg::inspect::InspectRequest;

use crate::common::{TestNode, TestRelation, TestWay, generate_nodes};

fn ways(node_start: i64) -> Vec<TestWay<'static>> {
    vec![
        TestWay {
            id: 10,
            refs: vec![node_start, node_start + 1, node_start + 2],
            tags: vec![("highway", "residential")],
            meta: None,
        },
        TestWay {
            id: 11,
            refs: vec![node_start + 1, node_start + 3],
            tags: vec![],
            meta: None,
        },
    ]
}

fn relations() -> Vec<TestRelation<'static>> {
    vec![TestRelation {
        id: 100,
        members: vec![],
        tags: vec![("type", "route")],
        meta: None,
    }]
}

/// The input: 30 nodes from ID 1, two ways, one relation.
fn write_input(path: &Path, indexed: bool) {
    write_fixture(path, indexed, &generate_nodes(30, 1), &ways(1));
}

/// The replacement: 50 nodes from ID 1001 (other coordinates), two ways.
fn write_replacement(path: &Path, indexed: bool) {
    write_fixture(path, indexed, &generate_nodes(50, 1001), &ways(1001));
}

fn write_fixture(path: &Path, indexed: bool, nodes: &[TestNode], ways: &[TestWay]) {
    if indexed {
        crate::common::write_indexed_pbf(path, nodes, ways, &relations());
    } else {
        crate::common::write_test_pbf_non_indexed(path, nodes, ways, &relations());
    }
}

fn size_of(path: &Path) -> u64 {
    std::fs::metadata(path).expect("stat fixture").len()
}

// ---------------------------------------------------------------------------
// inspect_report
// ---------------------------------------------------------------------------

#[derive(Clone, Copy, Debug)]
struct Route {
    /// Every data blob of the input carries indexdata.
    indexed: bool,
    /// `extended`: the full decode is the only read.
    decode_only: bool,
    direct: bool,
}

impl Route {
    fn request(self) -> InspectRequest {
        InspectRequest {
            id_ranges: true,
            extended: self.decode_only,
            direct_reads: self.direct,
            ..Default::default()
        }
    }
}

fn run_inspect<'a>(
    route: Route,
    input: impl Into<InputSource<'a>>,
    host: &pbfhogg::host::Host,
) -> pbfhogg::Result<Vec<serde_json::Value>> {
    let json = pbfhogg::inspect::inspect_report(input, &route.request(), host)?.to_json();
    // The fields every inspect route fills.
    Ok(vec![
        json["file_size"].clone(),
        json["indexed"].clone(),
        json["blocks"]["total"].clone(),
        json["elements"]["nodes"].clone(),
        json["elements"]["ways"].clone(),
        json["elements"]["relations"].clone(),
    ])
}

/// What the unreplaced run of `route` on `input` reports.
fn expected(route: Route, input: &Path) -> Vec<serde_json::Value> {
    // One block per kind, whichever writer framed them.
    vec![
        size_of(input).into(),
        route.indexed.into(),
        3.into(),
        30.into(),
        2.into(),
        1.into(),
    ]
}

impl Route {
    /// How many times the cell opens the input through a pin: the pinning
    /// routes count their own opens; the decode-only route takes no pin,
    /// so its cell hands it one and sees its one open.
    fn opens(self) -> u64 {
        match (self.decode_only, self.indexed) {
            (true, _) | (false, true) => 1,
            (false, false) => 2,
        }
    }

    /// The transport of each open on a direct run, following the inspect
    /// row of `crates/cli/src/io_reach.rs`: the index scan's header walk
    /// buffered whatever the flag, the full decode (the fallback's second
    /// open, or the decode-only route's only one) direct.
    fn transports(self) -> &'static str {
        match (self.decode_only, self.indexed) {
            (true, _) => "D",
            (false, true) => "B",
            (false, false) => "BD",
        }
    }
}

/// Check `route` in every read mode through [`pinned_cell::check`]: the
/// reference report with its exact transports, then the replacement armed
/// after each open in turn, in both reopen modes. The decode-only route's
/// one open is its last, so a replacement after it changes nothing, file
/// size included, in either reopen mode.
fn check_route(route: Route) {
    for &direct in pinned_cell::modes() {
        let route = Route { direct, ..route };
        let dir = crate::common::test_scratch();
        let input = dir.path().join("in.osm.pbf");
        let replacement = dir.path().join("replacement.osm.pbf");
        write_input(&input, route.indexed);
        let cell = Cell::new(
            format!("{route:?}"),
            direct,
            &input,
            &replacement,
            route.opens(),
            route.transports(),
        );
        pinned_cell::check(
            &cell,
            |host| {
                if route.decode_only {
                    let pin = pbfhogg::PinnedInput::pin(&input, host)?;
                    run_inspect(route, &pin, host)
                } else {
                    run_inspect(route, &input, host)
                }
            },
            |report| {
                assert_eq!(report, expected(route, &input), "{route:?}: the report");
                report
            },
            || {
                write_input(&input, route.indexed);
                write_replacement(&replacement, route.indexed);
            },
            |(), step| run_inspect(route, step.pin, step.host),
            |expected, (), step, judged| {
                if let Judged::Unaffected(got) = judged {
                    assert_eq!(
                        &got, expected,
                        "{}: the report must be of the pinned input",
                        step.what
                    );
                }
            },
        );
    }
}

/// Indexed input: the header walk answers the whole report, one open.
#[test]
fn the_index_only_scan_reads_only_the_pinned_input() {
    check_route(Route {
        indexed: true,
        decode_only: false,
        direct: false,
    });
}

/// Unindexed input: the walk finds a blob without indexdata and the full
/// decode reopens from the start. Replaced between the two, the decode
/// refuses (path reopen) or reads the pinned file (stable reopen name), file size
/// included.
#[test]
fn the_full_decode_fallback_reads_only_the_pinned_input() {
    check_route(Route {
        indexed: false,
        decode_only: false,
        direct: false,
    });
}

/// `inspect --get` pins as the report does: a key that the claims could answer
/// opens an unindexed input twice, and the decode reads the file that the walk
/// did, or refuses.
#[test]
fn a_key_that_falls_back_to_the_decode_reads_only_the_pinned_input() {
    fn get<'a>(
        input: impl Into<InputSource<'a>>,
        direct: bool,
        host: &pbfhogg::host::Host,
    ) -> pbfhogg::Result<Option<String>> {
        pbfhogg::inspect::inspect_get(
            input,
            pbfhogg::inspect::InspectGetKey::parse("elements.nodes").expect("a key"),
            &InspectRequest {
                direct_reads: direct,
                ..Default::default()
            },
            host,
        )
        .map(|found| {
            assert!(!found.from_blob_indexes, "a blob has no claims");
            found.text
        })
    }
    for &direct in pinned_cell::modes() {
        let dir = crate::common::test_scratch();
        let input = dir.path().join("in.osm.pbf");
        let replacement = dir.path().join("replacement.osm.pbf");
        write_input(&input, false);
        let cell = Cell::new("inspect_get", direct, &input, &replacement, 2, "BD");
        pinned_cell::check(
            &cell,
            |host| get(&input, direct, host),
            |value| {
                assert_eq!(value.as_deref(), Some("30"), "the unreplaced node count");
                value
            },
            || {
                write_input(&input, false);
                write_replacement(&replacement, false);
            },
            |(), step| get(step.pin, direct, step.host),
            |expected, (), step, judged| {
                if let Judged::Unaffected(got) = judged {
                    assert_eq!(&got, expected, "{}: another file's count", step.what);
                }
            },
        );
    }
}

/// A decode-only run takes no pin of its own: given a path it opens the
/// path (no pinned open is counted). Given a caller's pin it opens through
/// it, once.
#[test]
fn a_decode_only_run_opens_once_through_a_caller_pin() {
    for indexed in [true, false] {
        let route = Route {
            indexed,
            decode_only: true,
            direct: false,
        };
        check_route(route);
        let dir = crate::common::test_scratch();
        let input = dir.path().join("in.osm.pbf");
        write_input(&input, indexed);
        let host = crate::common::test_host();
        host.invocation.faults().arm_input_replacement(
            &input,
            &dir.path().join("unused.osm.pbf"),
            1,
        );
        let got = run_inspect(route, &input, &host).expect("decode-only run on the path");
        assert_eq!(got, expected(route, &input), "{route:?}");
        let counted = host
            .invocation
            .faults()
            .input_replacement()
            .expect("armed replacement");
        assert_eq!(counted.attempts, 0, "{route:?}: {counted:?}");
    }
}

/// The pinning route refuses a FIFO up front rather than opening it (a
/// blocking open of a FIFO waits for a writer, and none is attached here).
#[cfg(unix)]
#[test]
fn a_fifo_is_refused_where_the_scan_may_read_twice() {
    let dir = crate::common::test_scratch();
    let fifo = crate::common::make_fifo(dir.path(), "in.fifo");
    let route = Route {
        indexed: true,
        decode_only: false,
        direct: false,
    };
    let err = run_inspect(route, &fifo, &crate::common::test_host())
        .err()
        .unwrap_or_else(|| panic!("a FIFO must be refused"));
    assert!(
        matches!(err.kind(), pbfhogg::ErrorKind::InvalidArgument { .. }),
        "{err:?}"
    );
    assert!(err.to_string().contains("not a regular file"), "{err}");
}

/// Feed `bytes` into the FIFO at `path`, under a hang bound the caller
/// arms first. Whether the run opened it; a reader that stops early closes
/// its end, so a short write is the reader's business, not the feeder's.
#[cfg(unix)]
fn feed_fifo(path: &Path, bytes: Vec<u8>) -> crate::common::FifoFeeder {
    crate::common::FifoFeeder::start(path, bytes)
}

#[cfg(unix)]
fn fifo_bound() -> pbfhogg_test_scratch::HangBound {
    pbfhogg_test_scratch::HangBound::arm(
        pbfhogg::TEST_HANG_BOUND,
        pbfhogg::TEST_HANG_REPORT_GRACE,
        "the FIFO run or its feeder did not end",
    )
}

/// `inspect --show` over a FIFO reads past a frame of unknown type larger
/// than the reader's buffer, whose body is no `Blob` message, and finds the
/// element after it: the pass over the frame reads through it, never seeks.
#[cfg(unix)]
#[test]
fn find_element_reads_past_a_large_unknown_frame_in_a_fifo() {
    let _bound = fifo_bound();
    let dir = crate::common::test_scratch();
    let input = dir.path().join("in.osm.pbf");
    write_input(&input, true);
    let bytes = std::fs::read(&input).expect("read input");
    let at = crate::common::adversarial::locate_blobs(&bytes)[0].blob_end;
    let frame = crate::common::adversarial::raw_frame("x-vendor", &vec![0xff; 1 << 20]);
    let mut spliced = bytes[..at].to_vec();
    spliced.extend_from_slice(&frame);
    spliced.extend_from_slice(&bytes[at..]);

    let fifo = crate::common::make_fifo(dir.path(), "in.fifo");
    let feeder = feed_fifo(&fifo, spliced);
    let found = pbfhogg::inspect::find_element(
        &fifo,
        "r100".parse().expect("an element ID"),
        &Default::default(),
        &crate::common::test_host(),
    );
    drop(feeder.finish());
    let found = found.expect("the FIFO lookup runs");
    let found = found.expect("relation 100 is found");
    let pbfhogg::Element::Relation(relation) = found.element() else {
        panic!("a relation was asked for: {found:?}");
    };
    assert_eq!(relation.tags().collect::<Vec<_>>(), [("type", "route")]);
}

/// An indexed input whose way blob is larger than a reader's 256 KiB buffer
/// (tag values that barely compress), between tagged nodes and relation 100.
/// Returns the bytes.
fn write_large_way_blob_input(path: &Path) -> Vec<u8> {
    let mut state = 0x9e37_79b9_7f4a_7c15_u64;
    let values: Vec<String> = (0..6000)
        .map(|_| {
            (0..12)
                .map(|_| {
                    state = state
                        .wrapping_mul(6_364_136_223_846_793_005)
                        .wrapping_add(1_442_695_040_888_963_407);
                    format!("{state:016x}")
                })
                .collect()
        })
        .collect();
    let ways: Vec<TestWay> = values
        .iter()
        .zip(1..)
        .map(|(value, id)| TestWay {
            id,
            refs: vec![1, 2],
            tags: vec![("note", value.as_str())],
            meta: None,
        })
        .collect();
    let mut nodes = generate_nodes(30, 1);
    for node in &mut nodes {
        node.tags.push(("amenity", "bench"));
    }
    crate::common::write_indexed_pbf(path, &nodes, &ways, &relations());
    let bytes = std::fs::read(path).expect("read input");
    let blobs = crate::common::adversarial::locate_blobs(&bytes);
    assert!(
        blobs.iter().any(|b| b.blob_end - b.blob_start > 256 * 1024),
        "the fixture needs a blob larger than the reader's buffer"
    );
    bytes
}

/// `inspect --show` over a FIFO passes a data blob its indexdata rules out,
/// larger than the reader's buffer, by reading through it: a seek there
/// fails on a pipe.
#[cfg(unix)]
#[test]
fn find_element_passes_a_large_ruled_out_blob_in_a_fifo() {
    let _bound = fifo_bound();
    let dir = crate::common::test_scratch();
    let bytes = write_large_way_blob_input(&dir.path().join("in.osm.pbf"));
    let fifo = crate::common::make_fifo(dir.path(), "in.fifo");
    let feeder = feed_fifo(&fifo, bytes);
    let found = pbfhogg::inspect::find_element(
        &fifo,
        "r100".parse().expect("an element ID"),
        &Default::default(),
        &crate::common::test_host(),
    );
    drop(feeder.finish());
    assert!(
        found.expect("the FIFO lookup runs").is_some(),
        "relation 100 is found"
    );
}

/// `export` of nodes over a FIFO rejects the large way blob by its
/// indexdata, and the stream passes it (validating its envelope, as a
/// stream does) by reading through it, never seeking: the export is the
/// file's.
#[cfg(unix)]
#[test]
fn export_passes_a_large_rejected_blob_in_a_fifo() {
    let _bound = fifo_bound();
    let dir = crate::common::test_scratch();
    let input = dir.path().join("in.osm.pbf");
    let bytes = write_large_way_blob_input(&input);
    let options = pbfhogg::geojson::ExportOptions {
        kinds: pbfhogg::geojson::ExportKinds::Nodes,
        ..Default::default()
    };
    let mut expected = Vec::new();
    pbfhogg::geojson::export(&input, &mut expected, &options, &crate::common::test_host())
        .expect("export of the file");
    assert!(!expected.is_empty(), "the file exports its tagged nodes");

    let fifo = crate::common::make_fifo(dir.path(), "in.fifo");
    let feeder = feed_fifo(&fifo, bytes);
    let mut got = Vec::new();
    let result = pbfhogg::geojson::export(&fifo, &mut got, &options, &crate::common::test_host());
    drop(feeder.finish());
    result.expect("the FIFO export runs");
    assert_eq!(got, expected);
}

/// The decode-only route reads its input once, so a FIFO serves it. Its
/// file size is the FIFO's `st_size`, zero, as a stat of the path gave.
#[cfg(unix)]
#[test]
fn a_decode_only_run_reads_a_fifo() {
    let _bound = fifo_bound();
    let dir = crate::common::test_scratch();
    let input = dir.path().join("in.osm.pbf");
    write_input(&input, true);
    let route = Route {
        indexed: true,
        decode_only: true,
        direct: false,
    };
    let mut expected = expected(route, &input);
    expected[0] = 0.into();
    let fifo = crate::common::make_fifo(dir.path(), "in.fifo");
    let feeder = feed_fifo(&fifo, std::fs::read(&input).expect("read input"));
    let result = run_inspect(route, &fifo, &crate::common::test_host());
    let fed = matches!(feeder.finish(), crate::common::Fed::Wrote(_));
    let got = result.unwrap_or_else(|e| panic!("a FIFO serves the decode-only scan: {e}"));
    assert!(fed, "the run must have opened the FIFO");
    assert_eq!(got, expected);
}

// ---------------------------------------------------------------------------
// measure_node_coordinates
// ---------------------------------------------------------------------------

fn run_node_stats<'a>(
    input: impl Into<InputSource<'a>>,
    direct: bool,
    distrust_blob_indexes: bool,
    host: &pbfhogg::host::Host,
) -> pbfhogg::Result<pbfhogg::inspect::NodeCoordinateStats> {
    pbfhogg::inspect::measure_node_coordinates(
        input,
        &pbfhogg::inspect::MeasureNodeCoordinatesOptions {
            parallelism: pbfhogg::Parallelism::from_jobs(1),
            direct_reads: direct,
            distrust_blob_indexes,
            ..Default::default()
        },
        host,
    )
}

/// Check `measure_node_coordinates` in every read mode through [`pinned_cell::check`]:
/// the reference with its exact transports (the probe direct on a direct
/// run, the classify walk buffered, following the `--nodes` part of the
/// inspect row of `crates/cli/src/io_reach.rs`), then the replacement
/// armed after each open in turn, in both reopen modes. Replaced between
/// the probe and the walk, the walk refuses (path reopen) or reads the
/// pinned file (stable reopen name). A run that distrusts the indexdata makes
/// no probe, so its one open is the walk, buffered on a direct run too.
#[test]
fn node_stats_reads_only_the_pinned_input() {
    for (distrust, opens, transports) in [(false, 2, "DB"), (true, 1, "B")] {
        check_node_stats(distrust, opens, transports);
    }
}

fn check_node_stats(distrust: bool, opens: u64, transports: &'static str) {
    for &direct in pinned_cell::modes() {
        let dir = crate::common::test_scratch();
        let input = dir.path().join("in.osm.pbf");
        let replacement = dir.path().join("replacement.osm.pbf");
        write_input(&input, true);
        let cell = Cell::new(
            format!("measure_node_coordinates, distrust {distrust}"),
            direct,
            &input,
            &replacement,
            opens,
            transports,
        );
        pinned_cell::check(
            &cell,
            |host| run_node_stats(&input, direct, distrust, host),
            |stats| {
                assert_eq!(stats.nodes, 30, "the unreplaced node count");
                stats
            },
            || {
                write_input(&input, true);
                write_replacement(&replacement, true);
            },
            |(), step| run_node_stats(step.pin, direct, distrust, step.host),
            |expected, (), step, judged| {
                if let Judged::Unaffected(got) = judged {
                    assert_eq!(
                        &got, expected,
                        "{}: the stats must be of the pinned input",
                        step.what
                    );
                }
            },
        );
    }
}

#[cfg(unix)]
#[test]
fn node_stats_refuses_a_fifo() {
    let dir = crate::common::test_scratch();
    let fifo = crate::common::make_fifo(dir.path(), "in.fifo");
    let err = run_node_stats(&fifo, false, false, &crate::common::test_host())
        .err()
        .unwrap_or_else(|| panic!("a FIFO must be refused"));
    assert!(
        matches!(err.kind(), pbfhogg::ErrorKind::InvalidArgument { .. }),
        "{err:?}"
    );
    assert!(err.to_string().contains("not a regular file"), "{err}");
}

// ---------------------------------------------------------------------------
// find_element
// ---------------------------------------------------------------------------

/// A lookup opens its input once, through a caller's pin, direct on a direct
/// run, in every read mode through [`pinned_cell::check`]: a replacement after
/// that open changes nothing. Node 30 is in the input only.
#[test]
fn find_element_reads_only_the_pinned_input() {
    for &direct in pinned_cell::modes() {
        let dir = crate::common::test_scratch();
        let input = dir.path().join("in.osm.pbf");
        let replacement = dir.path().join("replacement.osm.pbf");
        write_input(&input, true);
        write_replacement(&replacement, true);
        let run = |source: &pbfhogg::PinnedInput, host: &pbfhogg::host::Host| {
            let options = pbfhogg::inspect::FindElementOptions {
                direct_reads: direct,
                ..Default::default()
            };
            let id = "n30".parse().expect("an element ID");
            pbfhogg::inspect::find_element(source, id, &options, host).map(|found| found.is_some())
        };
        let cell = Cell::new("find_element", direct, &input, &replacement, 1, "D");
        pinned_cell::check(
            &cell,
            |host| run(&pbfhogg::PinnedInput::pin(&input, host)?, host),
            |found| {
                assert!(found, "node 30 is in the unreplaced input");
                found
            },
            || {
                write_input(&input, true);
                write_replacement(&replacement, true);
            },
            |(), step| run(step.pin, step.host),
            |expected, (), step, judged| {
                // Only the caller-pin arm (replaced before the call) can
                // refuse: after the one open nothing opens again.
                let Judged::Unaffected(found) = judged else {
                    assert!(
                        !matches!(step.arm, Arm::ReplacedAfter(_)),
                        "{}: the one open is the last",
                        step.what
                    );
                    return;
                };
                assert_eq!(found, *expected, "{}", step.what);
            },
        );
    }
}

// ---------------------------------------------------------------------------
// inspect_header
// ---------------------------------------------------------------------------

/// The size `inspect_header` reports through `pin`, its header checked.
fn inspect_header_size(
    pin: &pbfhogg::PinnedInput,
    direct: bool,
    host: &pbfhogg::host::Host,
) -> pbfhogg::Result<u64> {
    pbfhogg::inspect::inspect_header(pin, direct, host).map(|read| {
        assert!(read.header.is_sorted());
        read.file_size
    })
}

/// The header read and the size come from one open, through a caller's
/// pin, in every read mode through [`pinned_cell::check`]: that open is
/// counted once, direct on a direct run (the header probe of the inspect
/// row of `crates/cli/src/io_reach.rs`), and a replacement after it changes
/// neither, in either reopen mode. A stat of the path would report the
/// replacement's size.
#[test]
fn inspect_header_takes_the_size_from_its_one_open() {
    for &direct in pinned_cell::modes() {
        let dir = crate::common::test_scratch();
        let input = dir.path().join("in.osm.pbf");
        let replacement = dir.path().join("replacement.osm.pbf");
        write_input(&input, true);
        write_replacement(&replacement, true);
        let size = std::fs::metadata(&input).expect("stat input").len();
        assert_ne!(
            size,
            std::fs::metadata(&replacement)
                .expect("stat replacement")
                .len(),
            "the sizes must differ for the check to mean anything"
        );
        let header = |source: &pbfhogg::PinnedInput, host: &pbfhogg::host::Host| {
            inspect_header_size(source, direct, host)
        };
        let cell = Cell::new("inspect_header", direct, &input, &replacement, 1, "D");
        pinned_cell::check(
            &cell,
            |host| header(&pbfhogg::PinnedInput::pin(&input, host)?, host),
            |file_size| {
                assert_eq!(file_size, size, "the unreplaced size");
                file_size
            },
            || {
                write_input(&input, true);
                write_replacement(&replacement, true);
            },
            |(), step| header(step.pin, step.host),
            |expected, (), step, judged| {
                // Only the caller-pin arm (replaced before the call) can
                // refuse: after the one open nothing opens again.
                let Judged::Unaffected(file_size) = judged else {
                    assert!(
                        !matches!(step.arm, Arm::ReplacedAfter(_)),
                        "{}: the one open is the last",
                        step.what
                    );
                    return;
                };
                assert_eq!(file_size, *expected, "{}", step.what);
            },
        );
    }
}

/// The header read takes no pin, so a FIFO serves it; its size is the
/// FIFO's `st_size`, zero.
#[cfg(unix)]
#[test]
fn inspect_header_reads_a_fifo() {
    let _bound = fifo_bound();
    let dir = crate::common::test_scratch();
    let input = dir.path().join("in.osm.pbf");
    write_input(&input, true);
    let fifo = crate::common::make_fifo(dir.path(), "in.fifo");
    let feeder = feed_fifo(&fifo, std::fs::read(&input).expect("read input"));
    let result = pbfhogg::inspect::inspect_header(&fifo, false, &crate::common::test_host());
    let fed = matches!(feeder.finish(), crate::common::Fed::Wrote(_));
    let read = result.unwrap_or_else(|e| panic!("a FIFO serves the header read: {e}"));
    assert!(fed, "the run must have opened the FIFO");
    assert_eq!(read.file_size, 0);
    assert!(read.header.is_sorted());
}
