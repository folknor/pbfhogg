//! extract and multi-extract against an input renamed over mid-run, through
//! the fault plan on the run's token (`arm_input_replacement`, see
//! `pbfhogg::test_hooks`).
//!
//! Every open of the input after the run's pin is derived from it. With a
//! stable scratch reopen name a replaced input does not affect the run,
//! and where opens go through the path the run fails with
//! `InputReplaced` and publishes nothing. Each route is checked with the
//! replacement armed after each of its opens in turn, the last included,
//! so every later open is shown to follow the pin and the refusal path of
//! every open after the first runs. Every open is taken on the calling thread, one at a
//! time, so the counts are exact.
//!
//! The opens, in order, per strategy (see `Strategy::opens`):
//!
//! - simple, sorted: the header read, the schedule walk, then per kind
//!   (nodes, ways, relations) the fused pass's descriptor. A kind the fused
//!   planner refuses takes a classify and a write descriptor instead: the
//!   chained fixture has all three refused.
//!   Without indexdata: the header read, the schedule walk, the
//!   node classify (which observes every kind's ID range), the node write
//!   and the fused way and relation passes.
//! - simple, unsorted: the header read, the schedule walk, the classify
//!   phases' shared descriptor and the write pass, with or without indexdata.
//! - complete and smart, sorted or not: the indexdata front read, the header
//!   read, pass 1's schedule walk (its descriptor shared by the three classify
//!   phases), smart's pass 2 descriptor and the write pass.
//! - multi-extract, simple (cleaned or not) on a sorted input: the probe
//!   and the schedule walk, whose descriptor serves every phase, fused or
//!   not; on an
//!   unsorted input also the file-order write pass. Without indexdata, on a
//!   sorted input also the node write pass (it takes the node frames node
//!   classify kept), and on an unsorted one the same three as indexed. Complete and smart,
//!   sorted or not: the indexdata front read, the probe, the schedule walk
//!   (every classify phase's descriptor) and the write pass.
//!
//! The opens do not always tell a fused kind from one that classifies and
//! then writes, so a simple route also declares the phases it runs
//! (`Route::phases`), and every run that completes must have emitted exactly
//! their markers.

use crate::pinned_cell::{self, Cell, Judged};

use std::path::{Path, PathBuf};

use pbfhogg::geo::Bbox;
use pbfhogg::subset::{
    ExtractManyOptions, ExtractOptions, ExtractStrategy, Region, extract, extract_many,
};
use pbfhogg::{CleanAttrs, Element, MemberId};

use crate::common::{
    TestMember, TestMeta, TestNode, TestRelation, TestWay, generate_nodes, generate_ways,
    write_multi_block_test_pbf, write_test_pbf_impl,
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Strategy {
    Simple,
    Complete,
    Smart,
}

impl Strategy {
    fn extract(self) -> ExtractStrategy {
        match self {
            Self::Simple => ExtractStrategy::Simple,
            Self::Complete => ExtractStrategy::CompleteWays,
            Self::Smart => ExtractStrategy::Smart,
        }
    }

    /// Opens of one extract of this strategy, on an input whose node,
    /// way (but see smart's no-way route) and relation schedules are all
    /// non-empty.
    fn opens(self, sorted: bool) -> u64 {
        match (self, sorted) {
            (Self::Simple, true) => 5,
            (Self::Simple, false) => 4,
            // Complete and smart take one route whatever the sort flag.
            (Self::Complete, _) => 4,
            (Self::Smart, _) => 5,
        }
    }
}

#[derive(Clone, Copy, Debug)]
struct Route {
    /// A two-region multi-extract rather than one extract.
    multi: bool,
    strategy: Strategy,
    /// Whether the header claims `Sort.Type_then_ID`; the blocks are in
    /// sorted order either way, so this selects the engine only.
    sorted: bool,
    /// Whether the input has ways at all.
    ways: bool,
    /// Whether the blobs carry indexdata; without it, simple extract's
    /// node classify observes the kinds and ID ranges the later kinds plan
    /// by.
    indexed: bool,
    /// Whether each kind's blobs form one chain of shared IDs too long for
    /// the fused planner (`write_chained_input`).
    chained: bool,
    clean: bool,
    direct: bool,
}

impl Route {
    const fn single(strategy: Strategy, sorted: bool) -> Self {
        Self {
            multi: false,
            strategy,
            sorted,
            ways: true,
            indexed: true,
            chained: false,
            clean: false,
            direct: false,
        }
    }

    /// Single-region simple extract over the same blocks without indexdata.
    const fn raw_simple(sorted: bool) -> Self {
        Self {
            indexed: false,
            ..Self::single(Strategy::Simple, sorted)
        }
    }

    /// Sorted simple extract over blobs whose IDs the fused planner refuses.
    const fn chained(multi: bool) -> Self {
        Self {
            multi,
            chained: true,
            ..Self::single(Strategy::Simple, true)
        }
    }

    const fn multi(strategy: Strategy, sorted: bool) -> Self {
        Self {
            multi: true,
            ..Self::single(strategy, sorted)
        }
    }

    /// The transport of each open on every route run direct
    /// (`pinned_cell::check`), following the extract row of
    /// `io_reach.rs`: the front reads (the indexdata front read, the
    /// probes, the header read) direct; the schedule walks and the classify
    /// and write-pass preads buffered.
    fn transports(self) -> &'static str {
        if self.chained && !self.multi {
            return "DBBBBBBB";
        }
        if !self.indexed && self.sorted {
            return if self.multi { "DBB" } else { "DBBBBB" };
        }
        match (self.multi, self.strategy, self.sorted) {
            (false, Strategy::Simple, true) => "DBBBB",
            (false, Strategy::Simple, false) => "DBBB",
            (false, Strategy::Complete, _) => "DDBB",
            (false, Strategy::Smart, _) => "DDBBB",
            (true, Strategy::Simple, true) => "DB",
            (true, Strategy::Simple, false) => "DBB",
            (true, Strategy::Complete | Strategy::Smart, _) => "DDBB",
        }
    }

    fn opens(self) -> u64 {
        if self.chained && !self.multi {
            // The header read, the schedule walk, and a classify and a write
            // for each kind.
            return 8;
        }
        if !self.indexed && self.sorted {
            // Single region: the header read, the schedule walk, the observing node classify, the node write (some node blobs
            // hold a selected node and share no ID, yet one at least is
            // reread), and the fused way and relation passes. Multi: the
            // probe, the schedule walk (every classify and fused pass's
            // descriptor) and the node write pass.
            return if self.multi { 3 } else { 6 };
        }
        if !self.multi {
            return self.strategy.opens(self.sorted);
        }
        match (self.strategy, self.sorted) {
            // The probe and the schedule walk, whose descriptor serves
            // every phase.
            (Strategy::Simple, true) => 2,
            // The probe, the schedule walk (every classify phase's
            // descriptor) and the file-order write pass.
            (Strategy::Simple, false) => 3,
            // The indexdata front read, the probe, the schedule walk (its
            // descriptor shared by every classify phase and smart's
            // extra-way sweep) and the write pass, sorted or not.
            (_, _) => 4,
        }
    }

    /// The kind phases a simple route runs, in order, by their markers;
    /// `None` for a strategy that has no such phases.
    fn phases(self) -> Option<Vec<String>> {
        if self.strategy != Strategy::Simple {
            return None;
        }
        let kinds = ["NODE", "WAY", "REL"];
        let route = if self.multi { "MULTI" } else { "SIMPLE" };
        if !self.sorted {
            // Classified kind by kind, then written all at once. The single
            // extract's markers have names of their own there.
            let names = if self.multi {
                [
                    "MULTI_NODE_CLASSIFY_START",
                    "MULTI_WAY_CLASSIFY_START",
                    "MULTI_REL_CLASSIFY_START",
                    "MULTI_UNSORTED_WRITE_START",
                ]
            } else {
                [
                    "SIMPLE_UNSORTED_NODE_CLASSIFY_START",
                    "SIMPLE_UNSORTED_WAY_CLASSIFY_START",
                    "SIMPLE_UNSORTED_RELATION_CLASSIFY_START",
                    "SIMPLE_UNSORTED_PASS2_START",
                ]
            };
            return Some(names.map(str::to_owned).to_vec());
        }
        let phases = kinds.into_iter().flat_map(|kind| {
            // Without indexdata the nodes are classified to observe the
            // extents that the ways and relations are then planned by.
            let refused = self.chained || (!self.indexed && kind == "NODE");
            let phases: &[&str] = if refused {
                &["CLASSIFY", "WRITE"]
            } else {
                &["FUSED"]
            };
            phases
                .iter()
                .map(move |phase| format!("{route}_{kind}_{phase}_START"))
        });
        Some(phases.collect())
    }

    /// The nodes, ways and relations of output `i`, where the fixture is made
    /// to be counted.
    fn counts(self, i: usize) -> Option<[usize; 3]> {
        // Of the 23 records of each kind, no output has the first way and the
        // first relation, which refer to nothing selected. The first region
        // lacks two nodes as well: the first, which lies outside it, and the
        // last record, in the one blob that is not read for it.
        self.chained
            .then_some([if i == 0 { 21 } else { 23 }, 22, 22])
    }

    fn outputs(self, dir: &Path) -> Vec<PathBuf> {
        let n = if self.multi { 2 } else { 1 };
        (0..n)
            .map(|i| dir.join(format!("out-{i}.osm.pbf")))
            .collect()
    }
}

/// The kind phases a run emitted the markers of, in order.
#[derive(Default)]
struct Phases(std::sync::Mutex<Vec<String>>);

impl Phases {
    /// Forget the last run's.
    fn clear(&self) {
        self.0.lock().expect("phases").clear();
    }

    fn assert(&self, route: Route, what: &str) {
        if let Some(expected) = route.phases() {
            assert_eq!(*self.0.lock().expect("phases"), expected, "{what}: phases");
        }
    }
}

impl pbfhogg::debug::InstrumentSink for Phases {
    fn marker(&self, name: &str) {
        let phase = name
            .strip_prefix("SIMPLE_")
            .or_else(|| name.strip_prefix("MULTI_"))
            .and_then(|rest| rest.strip_suffix("_START"))
            .map(|rest| rest.strip_prefix("UNSORTED_").unwrap_or(rest));
        let counted = phase.is_some_and(|phase| match phase.split_once('_') {
            Some((kind, step)) => {
                matches!(kind, "NODE" | "WAY" | "REL" | "RELATION")
                    && matches!(step, "FUSED" | "CLASSIFY" | "WRITE")
            }
            None => matches!(phase, "WRITE" | "PASS2"),
        });
        if counted {
            self.0.lock().expect("phases").push(name.to_owned());
        }
    }
    fn counter(&self, _: &str, _: i64) {}
}

/// Twelve nodes, ways and relations, in two versions each but the first of
/// each kind, which has only its second, two records to a blob, so that each blob shares an ID with the
/// next: one component of twelve blobs a kind, more than the fused planner
/// reads together.
///
/// The first version of a node lies in both regions and the second in the
/// second region only, so every node blob but the last is read for both, and
/// the last for the second region alone. The first version of a way or a
/// relation refers to something selected and the second does not. An object
/// with a selected version is written with all its versions in the blobs read
/// for the region.
fn write_chained_input(path: &Path) {
    let versions = |first: i64| {
        (first..first + 12)
            .flat_map(|id| [(id, 1), (id, 2)])
            .skip(1)
            .map(|(id, version)| {
                let meta = TestMeta {
                    version,
                    ..TestMeta::default()
                };
                (id, version == 1, Some(meta))
            })
    };
    let nodes: Vec<TestNode> = versions(1)
        .map(|(id, both, meta)| {
            let at = if both { 30_000 } else { 60_000 };
            TestNode {
                id,
                lat: at,
                lon: at,
                tags: vec![],
                meta,
            }
        })
        .collect();
    let ways: Vec<TestWay> = versions(1_000)
        .map(|(id, selected, meta)| TestWay {
            id,
            refs: if selected { vec![2, 3] } else { vec![900, 901] },
            tags: vec![("highway", "path")],
            meta,
        })
        .collect();
    let relations: Vec<TestRelation> = versions(3_000)
        .map(|(id, selected, meta)| TestRelation {
            id,
            members: vec![TestMember {
                id: MemberId::Way(if selected { 1_001 } else { 9_000 }),
                role: "",
            }],
            tags: vec![("type", "site")],
            meta,
        })
        .collect();
    write_test_pbf_impl(path, &nodes, &ways, &relations, true, Some(2));
}

/// The nodes, ways and relations of the file at `path`.
fn count_elements(path: &Path) -> [usize; 3] {
    let mut counts = [0; 3];
    pbfhogg::ElementReader::open(path, false)
        .expect("open output")
        .for_each(|element| {
            counts[match element {
                Element::DenseNode(_) | Element::Node(_) => 0,
                Element::Way(_) => 1,
                Element::Relation(_) => 2,
                _ => panic!("an element of another kind"),
            }] += 1;
        })
        .expect("read output");
    counts
}

/// Nodes 1..=100 on the diagonal at `id * 1e-4` degrees, 25 per blob, so
/// the first node blob lies inside the first region (a raw passthrough
/// candidate on the simple routes); ways inside each region and outside both;
/// a multipolygon pulling an outside way into the smart extract, and a
/// relation on an outside node and one on a node of the second region.
fn write_input(path: &Path, route: Route) {
    if route.chained {
        return write_chained_input(path);
    }
    let nodes = generate_nodes(100, 1);
    let mut ways: Vec<TestWay> = Vec::new();
    if route.ways {
        ways.extend((0..5_i64).map(|k| TestWay {
            id: 1_000 + k,
            refs: vec![k + 1, k + 2, k + 3],
            tags: vec![("highway", "path")],
            meta: None,
        }));
        ways.extend((0..3_i64).map(|k| TestWay {
            id: 2_000 + k,
            refs: vec![90 + k, 91 + k, 92 + k],
            tags: vec![("highway", "path")],
            meta: None,
        }));
        // Inside the second region alone.
        ways.push(TestWay {
            id: 2_100,
            refs: vec![60, 61],
            tags: vec![("highway", "path")],
            meta: None,
        });
    }
    let relations = vec![
        TestRelation {
            id: 3_000,
            members: vec![
                TestMember {
                    id: MemberId::Way(1_000),
                    role: "outer",
                },
                TestMember {
                    id: MemberId::Way(2_000),
                    role: "outer",
                },
                TestMember {
                    id: MemberId::Node(10),
                    role: "label",
                },
            ],
            tags: vec![("type", "multipolygon")],
            meta: None,
        },
        TestRelation {
            id: 3_001,
            members: vec![TestMember {
                id: MemberId::Node(95),
                role: "",
            }],
            tags: vec![("type", "site")],
            meta: None,
        },
        TestRelation {
            id: 3_002,
            members: vec![TestMember {
                id: MemberId::Node(60),
                role: "",
            }],
            tags: vec![("type", "site")],
            meta: None,
        },
    ];
    if route.indexed {
        write_test_pbf_impl(path, &nodes, &ways, &relations, route.sorted, Some(25));
    } else {
        let blocks = crate::common::encode_fixture_blocks(&nodes, &ways, &relations, Some(25));
        let framing = crate::common::FixtureFraming::NON_INDEXED;
        let framing = if route.sorted {
            framing
        } else {
            framing.unsorted()
        };
        crate::common::frame_fixture_blocks(path, &blocks, framing);
    }
}

/// A valid PBF whose nodes sit where the input's do under other IDs: a run
/// that read any of it would write different bytes, or fail.
fn write_replacement(path: &Path) {
    let nodes = generate_nodes(80, 10_001);
    let ways = generate_ways(4, 30_000, 3, 10_001);
    write_multi_block_test_pbf(path, &nodes, &ways, &[], 7);
}

fn regions() -> [Region; 2] {
    [
        "0,0,0.0045,0.0045".parse::<Bbox>().expect("bbox").into(),
        "0.002,0.002,0.008,0.008"
            .parse::<Bbox>()
            .expect("bbox")
            .into(),
    ]
}

fn run<'a>(
    route: Route,
    input: impl Into<pbfhogg::InputSource<'a>>,
    outputs: &[PathBuf],
    host: &pbfhogg::host::Host,
) -> pbfhogg::Result<()> {
    let input = input.into();
    let [first, second] = regions();
    let clean = CleanAttrs {
        version: route.clean,
        ..CleanAttrs::default()
    };
    if route.multi {
        extract_many(
            input,
            &[first, second],
            pbfhogg::OutputSet::files(
                outputs,
                pbfhogg::Overwrite::Refuse,
                &pbfhogg::host::Diagnostics::discard(),
            )?,
            &ExtractManyOptions {
                strategy: route.strategy.extract(),
                clean,
                direct_reads: route.direct,
                ..ExtractManyOptions::default()
            },
            host,
        )
        .map(drop)
    } else {
        extract(
            input,
            crate::common::out(&outputs[0]),
            &first,
            &ExtractOptions {
                strategy: route.strategy.extract(),
                clean,
                direct_reads: route.direct,
                ..ExtractOptions::default()
            },
            host,
        )
        .map(drop)
    }
}

/// Each output's bytes, in output order, the files removed.
fn take_outputs(outputs: &[PathBuf]) -> Vec<Vec<u8>> {
    outputs.iter().map(|p| pinned_cell::take(p)).collect()
}

/// Run `route` in every read mode through [`pinned_cell::check`]: the
/// reference with its exact transports, then the replacement armed after
/// each open in turn, in both reopen modes.
fn check_route(route: Route) {
    for &direct in pinned_cell::modes() {
        let route = Route { direct, ..route };
        let dir = crate::common::test_scratch();
        let input = dir.path().join("in.osm.pbf");
        let replacement = dir.path().join("replacement.osm.pbf");
        let reference_dir = dir.path().join("reference");
        std::fs::create_dir_all(&reference_dir).expect("create reference dir");
        let references = route.outputs(&reference_dir);
        let outputs = route.outputs(dir.path());
        write_input(&input, route);
        let phases = std::sync::Arc::new(Phases::default());
        let cell = Cell::new(
            format!("{route:?}"),
            direct,
            &input,
            &replacement,
            route.opens(),
            route.transports(),
        )
        .scratch(dir.path())
        .host(|| {
            phases.clear();
            let sink = std::sync::Arc::<Phases>::clone(&phases);
            pbfhogg::host::Host {
                invocation: pbfhogg::host::Invocation::with_sink(sink),
                ..crate::common::test_host()
            }
        });
        pinned_cell::check(
            &cell,
            |host| run(route, &input, &references, host),
            |()| {
                phases.assert(route, cell.what());
                for (i, output) in references.iter().enumerate() {
                    let counts = count_elements(output);
                    match route.counts(i) {
                        Some(expected) => {
                            assert_eq!(counts, expected, "{}, output {i}", cell.what());
                        }
                        None => assert_eq!(
                            counts.map(|n| n > 0),
                            [true, route.ways, true],
                            "{}, output {i}: {counts:?}",
                            cell.what()
                        ),
                    }
                }
                let bytes = take_outputs(&references);
                std::fs::remove_dir_all(&reference_dir).expect("remove reference dir");
                bytes
            },
            || {
                write_input(&input, route);
                write_replacement(&replacement);
            },
            |(), step| run(route, step.pin, &outputs, step.host),
            |expected, (), step, judged| match judged {
                Judged::Unaffected(()) => {
                    phases.assert(route, &step.what);
                    assert_eq!(
                        &take_outputs(&outputs),
                        expected,
                        "{}: every output must hold only what the pinned input yields",
                        step.what
                    );
                }
                Judged::Refused => {
                    for output in &outputs {
                        assert!(
                            !output.exists(),
                            "{}: a refused run must publish nothing",
                            step.what
                        );
                    }
                }
            },
        );
    }
}

#[test]
fn simple_reads_only_the_pinned_input() {
    for sorted in [true, false] {
        check_route(Route::single(Strategy::Simple, sorted));
    }
}

/// Sorted simple extract where the fused planner refuses every kind: each is
/// classified and then read again to be written, which the single extract
/// opens the input anew for both times.
#[test]
fn simple_that_classifies_then_writes_reads_only_the_pinned_input() {
    check_route(Route::chained(false));
    check_route(Route::chained(true));
}

/// Simple extract over blobs without indexdata: sorted, the node classify
/// observes what the later kinds plan by, and each of its opens is derived
/// from the pin; unsorted, the same opens as indexed input.
#[test]
fn simple_on_unindexed_input_reads_only_the_pinned_input() {
    for sorted in [true, false] {
        check_route(Route::raw_simple(sorted));
        check_route(Route {
            multi: true,
            ..Route::raw_simple(sorted)
        });
    }
}

#[test]
fn complete_ways_reads_only_the_pinned_input() {
    for sorted in [true, false] {
        check_route(Route::single(Strategy::Complete, sorted));
    }
}

#[test]
fn smart_reads_only_the_pinned_input() {
    for sorted in [true, false] {
        check_route(Route::single(Strategy::Smart, sorted));
    }
    // No way blob: pass 1 hands smart's pass 2 an empty way schedule, and
    // pass 2 still opens its descriptor, so the count is the usual one.
    check_route(Route {
        ways: false,
        ..Route::single(Strategy::Smart, true)
    });
}

#[test]
fn multi_extract_reads_only_the_pinned_input() {
    // Sorted simple's kind-by-kind pass, and unsorted simple's classify
    // phases with their file-order write.
    check_route(Route::multi(Strategy::Simple, true));
    check_route(Route::multi(Strategy::Simple, false));
    // The dependency engine, on either header.
    check_route(Route::multi(Strategy::Complete, true));
    check_route(Route::multi(Strategy::Smart, true));
    check_route(Route::multi(Strategy::Complete, false));
    check_route(Route::multi(Strategy::Smart, false));
    // Cleaning takes the single pass too.
    check_route(Route {
        clean: true,
        ..Route::multi(Strategy::Simple, true)
    });
}
