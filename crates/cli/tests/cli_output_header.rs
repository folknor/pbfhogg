//! The output-header contract, enforced on every PBF-writing subcommand by one
//! table.
//!
//! The contract is `docs/cli/commands.md` "Output header": a header
//! never claims more than the output contains, and every command derives its
//! header from the same rule (`crates/lib/src/commands/output_header.rs`). For every row
//! of [`ROWS`], over every fixture of [`Fixture`]:
//!
//! - **Exact declarations.** `Sort.Type_then_ID`, `LocationsOnWays`,
//!   `pbfhogg.WayMembers-v1` and `pbfhogg.SharedNodePins-v1` are exactly what
//!   the row expects: a raw-copying command keeps what its copied blobs carry,
//!   a re-encoding one drops it, a command that breaks the order says so.
//! - **Soundness against the content.** Whatever the header declares, the
//!   output is read back and checked: sorted means every element follows its
//!   predecessor in type-then-ID order; `LocationsOnWays` means every way
//!   carries a location per ref; `WayMembers-v1` means every way blob carries
//!   field 5; `SharedNodePins-v1` means every way's pin bitmap is the one the
//!   input carried. A carried bbox contains every node.
//! - **Header fields.** bbox, replication state and writing program are what
//!   the row expects.
//!
//! ## Complete by construction
//!
//! The subcommands come from the binary's own `--help`. One the binary has
//! that is in neither [`ROWS`] nor [`NO_PBF_HEADER`] fails
//! `every_subcommand_is_in_the_table_or_writes_no_pbf_header`, so a new
//! PBF-writing command cannot skip this test.

// Fixture and readback setup unwraps; the property checks report every
// violation at once through `Result<(), String>`.
#![allow(clippy::unwrap_used, clippy::unwrap_in_result)]

use std::collections::HashMap;
use std::ffi::OsString;
use std::path::{Path, PathBuf};

use crate::invoker::{CliInvoker, CliOutput, subcommands};
use crate::invoker::{EXIT_FAILED, EXIT_USAGE};
use pbfhogg::write::{BlockBuilder, HeaderBuilder, MemberData, Metadata, PbfWriter};
use pbfhogg::{BlobDecode, BlobReader, Compression, Element, HeaderBlock, MemberId};
use pbfhogg_test_scratch::TestScratch;

macro_rules! ensure {
    ($cond:expr, $($arg:tt)*) => {
        if !$cond {
            return Err(format!($($arg)*));
        }
    };
}

// ---------------------------------------------------------------------------
// Fixtures
// ---------------------------------------------------------------------------

const PROGRAM: &str = "fixture-writer";
/// What pbfhogg itself writes: its package name and version.
const OWN_PROGRAM: &str = concat!("pbfhogg/", env!("CARGO_PKG_VERSION"));
const REPLICATION_TS: i64 = 1000;
const REPLICATION_SEQ: i64 = 7;
const REPLICATION_URL: &str = "https://replication.invalid/minute";
/// The fixture's declared box (left, bottom, right, top), on the
/// decimicrodegree grid, containing every node.
const FIXTURE_BBOX: (f64, f64, f64, f64) = (0.0, 0.0, 0.01, 0.01);
/// The extract region: nodes 1..=30.
const REGION: (f64, f64, f64, f64) = (0.0, 0.0, 0.003, 0.003);
const NODES: i64 = 60;
const WAYS: i64 = 20;
const RELATIONS: i64 = 3;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Fixture {
    /// Sorted, indexed, no way enrichment.
    Plain,
    /// The same elements in descending ID order, header not sorted.
    Unsorted,
    /// `Plain` through add-locations-to-ways: LocationsOnWays.
    Low,
    /// `Plain` through `add-locations-to-ways --inject-prepass`: all three.
    Prepass,
}

impl Fixture {
    fn sorted(self) -> bool {
        self != Self::Unsorted
    }
    fn low(self) -> bool {
        matches!(self, Self::Low | Self::Prepass)
    }
    fn prepass(self) -> bool {
        self == Self::Prepass
    }
    /// add-locations-to-ways writes its own program and version
    /// ([`OWN_PROGRAM`]), so only the
    /// two hand-written fixtures carry [`PROGRAM`].
    fn program(self) -> &'static str {
        if self.low() { OWN_PROGRAM } else { PROGRAM }
    }
}

struct Fx {
    dir: TestScratch,
    counter: std::cell::Cell<usize>,
}

impl Fx {
    fn new(fixtures: &[Fixture]) -> Self {
        let dir = crate::common::test_scratch();
        let fx = Self {
            dir,
            counter: std::cell::Cell::new(0),
        };
        write_fixture(&fx.path(Fixture::Plain), true);
        write_fixture(&fx.path(Fixture::Unsorted), false);
        if fixtures.iter().any(|f| f.low()) {
            enrich(&fx.path(Fixture::Plain), &fx.path(Fixture::Low), false);
            enrich(&fx.path(Fixture::Plain), &fx.path(Fixture::Prepass), true);
        }
        std::fs::write(
            fx.dir.path().join("change.osc"),
            b"<osmChange version=\"0.6\"><create>\
              <node id=\"1000\" version=\"1\" timestamp=\"1970-01-01T00:00:10Z\" \
              lat=\"10.0\" lon=\"10.0\"><tag k=\"amenity\" v=\"cafe\"/></node>\
              </create></osmChange>",
        )
        .unwrap();
        fx
    }

    fn path(&self, fixture: Fixture) -> PathBuf {
        self.dir.path().join(format!("{fixture:?}.osm.pbf"))
    }

    fn osc(&self) -> PathBuf {
        self.dir.path().join("change.osc")
    }

    /// A fresh output path.
    fn out(&self, name: &str) -> PathBuf {
        self.counter.set(self.counter.get() + 1);
        self.dir
            .path()
            .join(format!("out-{}-{name}.osm.pbf", self.counter.get()))
    }
}

fn meta() -> Metadata<'static> {
    Metadata {
        version: 1,
        timestamp: 100,
        changeset: 1,
        uid: 1,
        user: "u",
        visible: true,
    }
}

/// Write the fixture by hand so its header carries every field the policy
/// handles: a bbox, replication state, `source`, a foreign writing program.
/// Ten elements per block, so every kind spans blobs. The unsorted variant
/// writes every kind in descending ID order.
fn write_fixture(path: &Path, sorted: bool) {
    let mut hb = HeaderBuilder::new()
        .bbox(
            FIXTURE_BBOX.0,
            FIXTURE_BBOX.1,
            FIXTURE_BBOX.2,
            FIXTURE_BBOX.3,
        )
        .replication_timestamp(REPLICATION_TS)
        .replication_sequence_number(REPLICATION_SEQ)
        .replication_base_url(REPLICATION_URL)
        .source("fixture")
        .writing_program(PROGRAM);
    if sorted {
        hb = hb.sorted();
    }
    let header = hb.build().unwrap();
    let mut writer = PbfWriter::new(
        std::io::BufWriter::new(std::fs::File::create(path).unwrap()),
        Compression::default(),
    );
    writer.write_header(&header).unwrap();

    let order = |n: i64| -> Vec<i64> {
        let ids: Vec<i64> = (1..=n).collect();
        if sorted {
            ids
        } else {
            ids.into_iter().rev().collect()
        }
    };
    let mut bb = BlockBuilder::new();
    let m = meta();
    let flush = |bb: &mut BlockBuilder, writer: &mut PbfWriter<_>| {
        if let Some(bytes) = bb.take().unwrap() {
            writer.write_primitive_block(bytes).unwrap();
        }
    };
    for (i, id) in order(NODES).into_iter().enumerate() {
        if i % 10 == 0 {
            flush(&mut bb, &mut writer);
        }
        let coord = i32::try_from(id * 1000).unwrap();
        let tags: &[(&str, &str)] = if id % 10 == 0 {
            &[("amenity", "bench")]
        } else {
            &[]
        };
        bb.add_node(id, coord, coord, tags.iter().copied(), Some(&m));
    }
    flush(&mut bb, &mut writer);
    for (i, id) in order(WAYS).into_iter().enumerate() {
        if i % 10 == 0 {
            flush(&mut bb, &mut writer);
        }
        // Consecutive ways share two nodes, so the injected pins are set.
        let refs = [id, id + 1, id + 2];
        let tags: &[(&str, &str)] = if id % 2 == 1 {
            &[("highway", "residential")]
        } else {
            &[]
        };
        bb.add_way(id, tags.iter().copied(), &refs, Some(&m));
    }
    flush(&mut bb, &mut writer);
    for id in order(RELATIONS) {
        let members = [
            MemberData {
                id: MemberId::Way(id * 2),
                role: "outer",
            },
            MemberData {
                id: MemberId::Way(id * 2 + 1),
                role: "outer",
            },
        ];
        bb.add_relation(id, [("type", "multipolygon")], &members, Some(&m));
    }
    flush(&mut bb, &mut writer);
    writer.flush().unwrap();
}

fn enrich(input: &Path, output: &Path, prepass: bool) {
    let invocation_scratch = pbfhogg_test_scratch::scratch();
    let mut cli = CliInvoker::new(&invocation_scratch)
        .arg("add-locations-to-ways")
        .arg(input)
        .arg("-o")
        .arg(output)
        .arg("--keep-untagged-nodes");
    if prepass {
        cli = cli.args(["--index-type", "external", "--inject-prepass"]);
    }
    cli.assert_success();
}

// ---------------------------------------------------------------------------
// The table
// ---------------------------------------------------------------------------

#[derive(Clone, Copy, Debug, PartialEq)]
enum BboxExp {
    /// The fixture's box, which contains every node of the output.
    Input,
    /// The extract region (`--set-bounds`).
    Region,
    None,
}

/// What a row's output header must say.
#[derive(Clone, Copy, Debug)]
#[allow(clippy::struct_excessive_bools)]
struct Exp {
    sorted: bool,
    low: bool,
    /// Both prepass features: they are declared together or not at all.
    prepass: bool,
    bbox: BboxExp,
    /// `None`: the input's writing program forwarded (degrade's verbatim
    /// header); otherwise the program written.
    program: Option<&'static str>,
    /// The replication timestamp written.
    ts: Option<i64>,
    /// The replication sequence number written.
    seq: Option<i64>,
    /// The replication base URL written.
    url: Option<&'static str>,
}

impl Exp {
    /// The common case: a re-encoding command that keeps the input's order,
    /// bbox and replication state.
    fn reencoded(f: Fixture) -> Self {
        Self {
            sorted: f.sorted(),
            low: false,
            prepass: false,
            bbox: BboxExp::Input,
            program: Some(OWN_PROGRAM),
            ts: Some(REPLICATION_TS),
            seq: Some(REPLICATION_SEQ),
            url: Some(REPLICATION_URL),
        }
    }

    /// apply-changes: past the input's replication position, at one it
    /// cannot name, so only the feed's base URL is kept.
    fn merged(f: Fixture) -> Self {
        Self {
            sorted: true,
            bbox: BboxExp::None,
            ts: None,
            seq: None,
            ..Self::reencoded(f)
        }
    }

    /// A filter that writes each selected way whole, re-encoded with the
    /// inline coordinates its input declared, and without the prepass
    /// features.
    fn filtered(f: Fixture) -> Self {
        Self {
            low: f.low(),
            ..Self::reencoded(f)
        }
    }

    /// A command that copies every way blob whole.
    fn copied(f: Fixture) -> Self {
        Self {
            low: f.low(),
            prepass: f.prepass(),
            ..Self::reencoded(f)
        }
    }
}

enum Outcome {
    /// The command refuses this input (an unsorted input to a command that
    /// requires sorted input, a feature it requires and the input lacks).
    Refused,
    Writes(Exp),
}

/// A run's arguments, and every PBF output it writes.
type Invocation = (Vec<OsString>, Vec<PathBuf>);

struct Row {
    command: &'static str,
    label: &'static str,
    /// Arguments, and every PBF output the run writes.
    build: fn(&Fx, Fixture) -> Invocation,
    expect: fn(Fixture) -> Outcome,
}

/// Subcommands that write no PBF header, with the reason.
const NO_PBF_HEADER: &[(&str, &str)] = &[
    ("digest", "prints a digest"),
    ("inspect", "prints a report"),
    ("check", "prints findings"),
    ("export", "writes GeoJSON"),
    ("diff", "writes text or OSC"),
    ("merge-changes", "writes OSC"),
    ("build-geocode-index", "writes a geocode index directory"),
    ("geocode-query", "prints answers as JSON lines"),
];

fn words(w: &[&str]) -> Vec<OsString> {
    w.iter().map(OsString::from).collect()
}

/// `command input... -o out` plus extra words.
fn simple(fx: &Fx, command: &str, inputs: &[PathBuf], extra: &[&str]) -> Invocation {
    let out = fx.out(command);
    let mut args = words(&[command]);
    args.extend(inputs.iter().map(OsString::from));
    args.extend(words(extra));
    args.push("-o".into());
    args.push(out.clone().into());
    (args, vec![out])
}

fn region_arg() -> String {
    format!("{},{},{},{}", REGION.0, REGION.1, REGION.2, REGION.3)
}

fn sorted_only(f: Fixture, exp: Exp) -> Outcome {
    if f.sorted() {
        Outcome::Writes(exp)
    } else {
        Outcome::Refused
    }
}

const ROWS: &[Row] = &[
    Row {
        command: "cat",
        label: "cat",
        build: |fx, f| simple(fx, "cat", &[fx.path(f)], &[]),
        expect: |f| Outcome::Writes(Exp::copied(f)),
    },
    Row {
        command: "cat",
        label: "cat --type way",
        build: |fx, f| simple(fx, "cat", &[fx.path(f)], &["-t", "way"]),
        expect: |f| Outcome::Writes(Exp::copied(f)),
    },
    Row {
        command: "cat",
        label: "cat -c version",
        build: |fx, f| simple(fx, "cat", &[fx.path(f)], &["--clean", "version"]),
        expect: |f| Outcome::Writes(Exp::reencoded(f)),
    },
    Row {
        command: "cat",
        label: "cat of two inputs",
        build: |fx, f| simple(fx, "cat", &[fx.path(f), fx.path(f)], &[]),
        // A concatenation is not sorted; the prepass features are global
        // facts a second input can falsify, LocationsOnWays is per way.
        expect: |f| {
            Outcome::Writes(Exp {
                sorted: false,
                prepass: false,
                ..Exp::copied(f)
            })
        },
    },
    Row {
        command: "cat",
        label: "cat --dedupe of two inputs",
        build: |fx, f| simple(fx, "cat", &[fx.path(f), fx.path(f)], &["--dedupe"]),
        // Every blob overlaps its twin, so every way is re-encoded: with its
        // coordinates, as both inputs declare them, and without the prepass
        // features.
        expect: |f| {
            sorted_only(
                f,
                Exp {
                    sorted: true,
                    low: f.low(),
                    ..Exp::reencoded(f)
                },
            )
        },
    },
    Row {
        command: "sort",
        label: "sort",
        build: |fx, f| simple(fx, "sort", &[fx.path(f)], &[]),
        // Sorted input passes through blob by blob; the unsorted fixture
        // carries no enrichment. A rewrite keeps LocationsOnWays (the
        // `cat --dedupe` row is the rewriting case).
        expect: |f| {
            Outcome::Writes(Exp {
                sorted: true,
                ..Exp::copied(f)
            })
        },
    },
    Row {
        command: "repack",
        label: "repack",
        build: |fx, f| simple(fx, "repack", &[fx.path(f)], &[]),
        expect: |f| {
            Outcome::Writes(Exp {
                low: f.low(),
                ..Exp::reencoded(f)
            })
        },
    },
    Row {
        command: "degrade",
        label: "degrade --strip-indexdata",
        build: |fx, f| simple(fx, "degrade", &[fx.path(f)], &["--strip-indexdata"]),
        expect: |f| {
            Outcome::Writes(Exp {
                program: None,
                ..Exp::copied(f)
            })
        },
    },
    Row {
        command: "degrade",
        label: "degrade --strip-tagdata --generator --output-header",
        build: |fx, f| {
            simple(
                fx,
                "degrade",
                &[fx.path(f)],
                &[
                    "--strip-tagdata",
                    "--generator",
                    "gen",
                    "--output-header",
                    "osmosis_replication_sequence_number=9",
                ],
            )
        },
        // An override replaces its own field and nothing else.
        expect: |f| {
            Outcome::Writes(Exp {
                program: Some("gen"),
                seq: Some(9),
                ..Exp::copied(f)
            })
        },
    },
    Row {
        command: "degrade",
        label: "degrade --strip-bbox",
        build: |fx, f| simple(fx, "degrade", &[fx.path(f)], &["--strip-bbox"]),
        expect: |f| {
            Outcome::Writes(Exp {
                program: None,
                bbox: BboxExp::None,
                ..Exp::copied(f)
            })
        },
    },
    Row {
        command: "degrade",
        label: "degrade --drop-ids",
        build: |fx, f| simple(fx, "degrade", &[fx.path(f)], &["--drop-ids", "1:1"]),
        expect: |f| Outcome::Writes(Exp::reencoded(f)),
    },
    Row {
        command: "degrade",
        label: "degrade --unsort",
        build: |fx, f| {
            simple(
                fx,
                "degrade",
                &[fx.path(f)],
                &["--unsort", "--elements-per-blob", "4"],
            )
        },
        expect: |f| {
            Outcome::Writes(Exp {
                sorted: false,
                ..Exp::reencoded(f)
            })
        },
    },
    Row {
        command: "renumber",
        label: "renumber",
        build: |fx, f| simple(fx, "renumber", &[fx.path(f)], &[]),
        // New IDs leave the feed's ID space: no replication field survives.
        // The splice keeps each way's inline coordinates, so a declared
        // LocationsOnWays is kept; the prepass features are not.
        expect: |f| {
            sorted_only(
                f,
                Exp {
                    low: f.low(),
                    ts: None,
                    seq: None,
                    url: None,
                    ..Exp::reencoded(f)
                },
            )
        },
    },
    Row {
        command: "tags-filter",
        label: "tags-filter",
        build: |fx, f| simple(fx, "tags-filter", &[fx.path(f)], &["highway"]),
        expect: |f| Outcome::Writes(Exp::filtered(f)),
    },
    Row {
        command: "tags-filter",
        label: "tags-filter -R",
        build: |fx, f| simple(fx, "tags-filter", &[fx.path(f)], &["-R", "highway"]),
        expect: |f| Outcome::Writes(Exp::filtered(f)),
    },
    Row {
        command: "getid",
        label: "getid",
        build: |fx, f| simple(fx, "getid", &[fx.path(f)], &["n10", "w3"]),
        expect: |f| Outcome::Writes(Exp::filtered(f)),
    },
    Row {
        command: "getid",
        label: "getid -r",
        build: |fx, f| simple(fx, "getid", &[fx.path(f)], &["-r", "w3"]),
        expect: |f| Outcome::Writes(Exp::filtered(f)),
    },
    Row {
        command: "getid",
        label: "getid --invert of a node",
        build: |fx, f| simple(fx, "getid", &[fx.path(f)], &["--invert", "n10"]),
        // No way is removed, so every way blob is copied whole.
        expect: |f| Outcome::Writes(Exp::copied(f)),
    },
    Row {
        command: "getid",
        label: "getid --invert of a way",
        build: |fx, f| simple(fx, "getid", &[fx.path(f)], &["--invert", "w3"]),
        expect: |f| Outcome::Writes(Exp::filtered(f)),
    },
    Row {
        command: "getparents",
        label: "getparents",
        build: |fx, f| simple(fx, "getparents", &[fx.path(f)], &["n4"]),
        expect: |f| Outcome::Writes(Exp::filtered(f)),
    },
    Row {
        command: "extract",
        label: "extract --simple",
        build: |fx, f| {
            simple(
                fx,
                "extract",
                &[fx.path(f)],
                &["--simple", "-b", &region_arg()],
            )
        },
        expect: |f| Outcome::Writes(Exp::filtered(f)),
    },
    Row {
        command: "extract",
        label: "extract (complete_ways)",
        build: |fx, f| simple(fx, "extract", &[fx.path(f)], &["-b", &region_arg()]),
        expect: |f| Outcome::Writes(Exp::filtered(f)),
    },
    Row {
        command: "extract",
        label: "extract --smart",
        build: |fx, f| {
            simple(
                fx,
                "extract",
                &[fx.path(f)],
                &["--smart", "-b", &region_arg()],
            )
        },
        expect: |f| Outcome::Writes(Exp::filtered(f)),
    },
    Row {
        command: "extract",
        label: "extract --simple --set-bounds",
        build: |fx, f| {
            simple(
                fx,
                "extract",
                &[fx.path(f)],
                &["--simple", "--set-bounds", "-b", &region_arg()],
            )
        },
        expect: |f| {
            Outcome::Writes(Exp {
                bbox: BboxExp::Region,
                ..Exp::filtered(f)
            })
        },
    },
    Row {
        command: "extract",
        label: "extract --smart --set-bounds",
        build: |fx, f| {
            simple(
                fx,
                "extract",
                &[fx.path(f)],
                &["--smart", "--set-bounds", "-b", &region_arg()],
            )
        },
        expect: |f| {
            Outcome::Writes(Exp {
                bbox: BboxExp::Region,
                ..Exp::filtered(f)
            })
        },
    },
    Row {
        command: "extract",
        label: "extract --config --simple",
        build: extract_config,
        expect: |f| Outcome::Writes(Exp::filtered(f)),
    },
    Row {
        command: "add-locations-to-ways",
        label: "add-locations-to-ways",
        build: |fx, f| {
            simple(
                fx,
                "add-locations-to-ways",
                &[fx.path(f)],
                &["--keep-untagged-nodes"],
            )
        },
        expect: |f| {
            Outcome::Writes(Exp {
                low: true,
                ..Exp::reencoded(f)
            })
        },
    },
    Row {
        command: "add-locations-to-ways",
        label: "add-locations-to-ways --inject-prepass",
        build: |fx, f| {
            simple(
                fx,
                "add-locations-to-ways",
                &[fx.path(f)],
                &[
                    "--keep-untagged-nodes",
                    "--index-type",
                    "external",
                    "--inject-prepass",
                ],
            )
        },
        expect: |f| {
            sorted_only(
                f,
                Exp {
                    low: true,
                    prepass: true,
                    ..Exp::reencoded(f)
                },
            )
        },
    },
    Row {
        command: "time-filter",
        label: "time-filter",
        build: |fx, f| simple(fx, "time-filter", &[fx.path(f)], &["4102444800"]),
        expect: |f| sorted_only(f, Exp::reencoded(f)),
    },
    Row {
        command: "apply-changes",
        label: "apply-changes",
        build: |fx, f| simple(fx, "apply-changes", &[fx.path(f), fx.osc()], &[]),
        // The OSC creates a node outside the base's box.
        expect: |f| sorted_only(f, Exp::merged(f)),
    },
    Row {
        command: "apply-changes",
        label: "apply-changes -l",
        build: |fx, f| {
            simple(
                fx,
                "apply-changes",
                &[fx.path(f), fx.osc()],
                &["--locations-on-ways"],
            )
        },
        expect: |f| {
            if f.low() {
                Outcome::Writes(Exp {
                    low: true,
                    ..Exp::merged(f)
                })
            } else {
                Outcome::Refused
            }
        },
    },
];

/// Two config-driven outputs, so the multi-extract path (one shared run, on
/// sorted and unsorted input alike) is covered.
fn extract_config(fx: &Fx, f: Fixture) -> Invocation {
    let n = fx.out("config");
    let dir = n.with_extension("d");
    std::fs::create_dir(&dir).unwrap();
    let config = dir.join("config.json");
    let region = format!("[{},{},{},{}]", REGION.0, REGION.1, REGION.2, REGION.3);
    std::fs::write(
        &config,
        format!(
            r#"{{"directory":"{}","extracts":[
                {{"output":"a.osm.pbf","bbox":{region}}},
                {{"output":"b.osm.pbf","bbox":{region}}}]}}"#,
            dir.display()
        ),
    )
    .unwrap();
    let mut args = words(&["extract"]);
    args.push(fx.path(f).into());
    args.extend(words(&["--simple", "--config"]));
    args.push(config.into());
    (args, vec![dir.join("a.osm.pbf"), dir.join("b.osm.pbf")])
}

// ---------------------------------------------------------------------------
// Reading an output back
// ---------------------------------------------------------------------------

/// A way blob's field 5: the membership bitmap and the way count it encodes.
type Field5 = (Vec<u8>, u32);

/// What an output actually contains, for the soundness checks.
struct Contents {
    /// Every element follows its predecessor in type-then-ID order.
    sorted: bool,
    ways: usize,
    /// Ways with one location per ref.
    ways_located: usize,
    way_blobs: usize,
    way_blobs_with_field5: usize,
    /// Way ID to its SharedNodePins bitmap.
    pins: HashMap<i64, Option<Vec<u8>>>,
    /// Every way's ID and refs, in file order.
    way_refs: Vec<(i64, Vec<i64>)>,
    /// Per way blob: its way IDs in order, and its field 5 as (bitmap, way
    /// count) when present.
    way_blob_members: Vec<(Vec<i64>, Option<Field5>)>,
    /// Ways that are members of a multipolygon or boundary relation.
    member_ways: std::collections::HashSet<i64>,
    /// Node IDs.
    node_ids: std::collections::HashSet<i64>,
    /// Node coordinates (lon, lat) in nanodegrees.
    nodes: Vec<(i64, i64)>,
}

fn bit(bits: &[u8], i: usize) -> bool {
    bits.get(i / 8).is_some_and(|b| b & (1 << (i % 8)) != 0)
}

/// The pin bits the output's own ways require (ADR-0007): a position is
/// pinned when its node occurs at two or more non-closure positions across
/// the file's ways and resolves to a node in the file. A pin beyond these is
/// allowed (a subset only over-pins); a missing one is a false declaration.
fn missing_pins(c: &Contents) -> Vec<(i64, usize)> {
    let trimmed = |refs: &[i64]| -> usize {
        if refs.len() >= 4 && refs.first() == refs.last() {
            refs.len() - 1
        } else {
            refs.len()
        }
    };
    let mut count: HashMap<i64, u32> = HashMap::new();
    for (_, refs) in &c.way_refs {
        for &id in &refs[..trimmed(refs)] {
            *count.entry(id).or_default() += 1;
        }
    }
    let mut missing = Vec::new();
    for (id, refs) in &c.way_refs {
        let pins = c.pins.get(id).cloned().flatten().unwrap_or_default();
        for (i, node) in refs.iter().enumerate() {
            let required = count.get(node).copied().unwrap_or(0) >= 2 && c.node_ids.contains(node);
            if required && !bit(&pins, i) {
                missing.push((*id, i));
            }
        }
    }
    missing
}

/// Way blobs whose field 5 is absent, counts a different number of ways than
/// the blob holds, or leaves a multipolygon or boundary member's bit clear.
fn bad_way_member_blobs(c: &Contents) -> Vec<String> {
    let mut bad = Vec::new();
    for (ways, field5) in &c.way_blob_members {
        match field5 {
            None => bad.push(format!("blob of ways {ways:?} has no field 5")),
            Some((bits, count)) => {
                if *count as usize != ways.len() {
                    bad.push(format!(
                        "field 5 counts {count} ways, the blob holds {}",
                        ways.len()
                    ));
                }
                for (i, id) in ways.iter().enumerate() {
                    if c.member_ways.contains(id) && !bit(bits, i) {
                        bad.push(format!("member way {id} has its field-5 bit clear"));
                    }
                }
            }
        }
    }
    bad
}

fn kind_rank(e: &Element<'_>) -> u8 {
    match e {
        Element::Node(_) | Element::DenseNode(_) => 0,
        Element::Way(_) => 1,
        _ => 2,
    }
}

fn read_contents(path: &Path) -> Contents {
    let mut reader = BlobReader::from_path(path).unwrap();
    reader.set_parse_waymembers(true);
    let mut c = Contents {
        sorted: true,
        ways: 0,
        ways_located: 0,
        way_blobs: 0,
        way_blobs_with_field5: 0,
        pins: HashMap::new(),
        way_refs: Vec::new(),
        way_blob_members: Vec::new(),
        member_ways: std::collections::HashSet::new(),
        node_ids: std::collections::HashSet::new(),
        nodes: Vec::new(),
    };
    let mut last: Option<(u8, i64)> = None;
    for blob in reader {
        let blob = blob.unwrap();
        let field5 = blob
            .way_members()
            .map(|bits| (bits.to_vec(), blob.way_member_count().unwrap()));
        let has_field5 = field5.is_some();
        let BlobDecode::OsmData(block) = blob.decode().unwrap() else {
            continue;
        };
        let mut has_way = false;
        let mut blob_ways = Vec::new();
        for element in block.elements() {
            let key = (kind_rank(&element), element_id(&element));
            if last.is_some_and(|l| key <= l) {
                c.sorted = false;
            }
            last = Some(key);
            match element {
                Element::Way(w) => {
                    has_way = true;
                    c.ways += 1;
                    let refs = w.refs().count();
                    if refs > 0 && w.node_locations().count() == refs {
                        c.ways_located += 1;
                    }
                    c.pins
                        .insert(w.id(), w.shared_node_pins().map(<[u8]>::to_vec));
                    c.way_refs.push((w.id(), w.refs().collect()));
                    blob_ways.push(w.id());
                }
                Element::Node(n) => {
                    c.node_ids.insert(n.id());
                    c.nodes.push((
                        n.nano_lon().expect("representable coordinate"),
                        n.nano_lat().expect("representable coordinate"),
                    ));
                }
                Element::DenseNode(n) => {
                    c.node_ids.insert(n.id());
                    c.nodes.push((
                        n.nano_lon().expect("representable coordinate"),
                        n.nano_lat().expect("representable coordinate"),
                    ));
                }
                Element::Relation(r) => {
                    let area = r
                        .tags()
                        .any(|(k, v)| k == "type" && matches!(v, "multipolygon" | "boundary"));
                    if area {
                        for m in r.members() {
                            if let MemberId::Way(id) = m.id {
                                c.member_ways.insert(id);
                            }
                        }
                    }
                }
                _ => {}
            }
        }
        if has_way {
            c.way_blobs += 1;
            if has_field5 {
                c.way_blobs_with_field5 += 1;
            }
            c.way_blob_members.push((blob_ways, field5));
        }
    }
    c
}

fn element_id(e: &Element<'_>) -> i64 {
    match e {
        Element::Node(n) => n.id(),
        Element::DenseNode(n) => n.id(),
        Element::Way(w) => w.id(),
        Element::Relation(r) => r.id(),
        _ => unreachable!("an element kind this test does not know"),
    }
}

fn read_header(path: &Path) -> HeaderBlock {
    crate::common::read_header(path)
}

/// Nanodegrees of a header bbox edge.
#[allow(clippy::cast_possible_truncation)]
fn nanos(deg: f64) -> i64 {
    (deg * 1e9).round() as i64
}

// ---------------------------------------------------------------------------
// The checks
// ---------------------------------------------------------------------------

#[allow(clippy::too_many_lines)]
fn check_output(
    path: &Path,
    exp: &Exp,
    fixture: Fixture,
    source_pins: &HashMap<i64, Option<Vec<u8>>>,
) -> Result<(), String> {
    let h = read_header(path);
    let c = read_contents(path);

    // Exact declarations.
    let got = (
        h.is_sorted(),
        h.has_locations_on_ways(),
        h.has_way_members_v1(),
        h.has_shared_node_pins_v1(),
    );
    let want = (exp.sorted, exp.low, exp.prepass, exp.prepass);
    ensure!(
        got == want,
        "declares (sorted, LocationsOnWays, WayMembers-v1, SharedNodePins-v1) = {got:?}, \
         expected {want:?}"
    );

    // Soundness: every declaration holds for the content. Every row writes
    // ways, so the coverage checks below are never satisfied vacuously.
    ensure!(c.ways > 0, "the output holds no ways");
    ensure!(
        !h.is_sorted() || c.sorted,
        "declares Sort.Type_then_ID over unsorted content"
    );
    ensure!(
        !h.has_locations_on_ways() || c.ways_located == c.ways,
        "declares LocationsOnWays but {} of {} ways carry no locations",
        c.ways - c.ways_located,
        c.ways
    );
    if h.has_way_members_v1() {
        let bad = bad_way_member_blobs(&c);
        ensure!(bad.is_empty(), "declares WayMembers-v1 but: {bad:?}");
    }
    if h.has_shared_node_pins_v1() {
        let missing = missing_pins(&c);
        ensure!(
            missing.is_empty(),
            "declares SharedNodePins-v1 but (way, position) {missing:?} is shared and unpinned"
        );
    }
    // Copied pins are the input's, byte for byte.
    if h.has_shared_node_pins_v1() && fixture.prepass() {
        for (id, pins) in &c.pins {
            ensure!(
                source_pins.get(id) == Some(pins),
                "declares SharedNodePins-v1 but way {id} carries {pins:?}, the input {:?}",
                source_pins.get(id)
            );
        }
    }

    // Header fields.
    match exp.bbox {
        BboxExp::Input => {
            let b = h.bbox().ok_or("the input's bbox was dropped")?;
            ensure!(
                (nanos(b.left), nanos(b.bottom), nanos(b.right), nanos(b.top))
                    == (
                        nanos(FIXTURE_BBOX.0),
                        nanos(FIXTURE_BBOX.1),
                        nanos(FIXTURE_BBOX.2),
                        nanos(FIXTURE_BBOX.3)
                    ),
                "bbox ({}, {}, {}, {}) is not the input's",
                b.left,
                b.bottom,
                b.right,
                b.top
            );
            for &(lon, lat) in &c.nodes {
                ensure!(
                    (nanos(b.left)..=nanos(b.right)).contains(&lon)
                        && (nanos(b.bottom)..=nanos(b.top)).contains(&lat),
                    "node at ({lon}, {lat}) nanodegrees lies outside the declared bbox"
                );
            }
        }
        BboxExp::Region => {
            let b = h.bbox().ok_or("--set-bounds wrote no bbox")?;
            ensure!(
                (nanos(b.left), nanos(b.bottom), nanos(b.right), nanos(b.top))
                    == (
                        nanos(REGION.0),
                        nanos(REGION.1),
                        nanos(REGION.2),
                        nanos(REGION.3)
                    ),
                "bbox is not the region"
            );
        }
        BboxExp::None => ensure!(h.bbox().is_none(), "declares a bbox it cannot vouch for"),
    }
    let program = exp.program.unwrap_or(fixture.program());
    ensure!(
        h.writing_program() == Some(program),
        "writing program {:?}, expected {program:?}",
        h.writing_program()
    );
    let got = (
        h.osmosis_replication_timestamp(),
        h.osmosis_replication_sequence_number(),
        h.osmosis_replication_base_url(),
    );
    let want = (exp.ts, exp.seq, exp.url);
    ensure!(got == want, "replication state {got:?}, expected {want:?}");
    Ok(())
}

fn run_row(
    fx: &Fx,
    row: &Row,
    fixture: Fixture,
    pins: &HashMap<i64, Option<Vec<u8>>>,
) -> Result<(), String> {
    let invocation_scratch = pbfhogg_test_scratch::scratch();
    let (args, outputs) = (row.build)(fx, fixture);
    let out: CliOutput = CliInvoker::new(&invocation_scratch).args(&args).run();
    match (row.expect)(fixture) {
        Outcome::Refused => {
            ensure!(
                out.status.code() == Some(EXIT_FAILED),
                "expected a refusal (exit 2), got {:?}; stderr:\n{}",
                out.status.code(),
                out.stderr_str()
            );
            Ok(())
        }
        Outcome::Writes(exp) => {
            ensure!(
                out.status.success(),
                "exit {:?}; stderr:\n{}",
                out.status.code(),
                out.stderr_str()
            );
            for output in &outputs {
                check_output(output, &exp, fixture, pins)
                    .map_err(|e| format!("{}: {e}", output.display()))?;
            }
            Ok(())
        }
    }
}

fn run_fixture(fixture: Fixture) {
    let fx = Fx::new(&[fixture]);
    let pins = if fixture.prepass() {
        read_contents(&fx.path(fixture)).pins
    } else {
        HashMap::new()
    };
    let mut failures = Vec::new();
    for row in ROWS {
        if let Err(why) = run_row(&fx, row, fixture, &pins) {
            failures.push(format!("[{}] {why}", row.label));
        }
    }
    assert!(
        failures.is_empty(),
        "{fixture:?} input:\n\n{}",
        failures.join("\n\n")
    );
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[test]
fn every_subcommand_is_in_the_table_or_writes_no_pbf_header() {
    let commands = subcommands();
    // A guard against reading an empty or partial tree, not a count.
    assert!(
        ["cat", "apply-changes", "build-geocode-index"]
            .iter()
            .all(|name| commands.iter().any(|c| c == name)),
        "the clap tree lists only {commands:?}"
    );
    let mut problems = Vec::new();
    for command in &commands {
        let in_table = ROWS.iter().any(|row| row.command == command);
        let no_header = NO_PBF_HEADER.iter().any(|(name, _)| name == command);
        match (in_table, no_header) {
            (false, false) => problems.push(format!(
                "`{command}` is in neither ROWS nor NO_PBF_HEADER: add a row for it, \
                 or say why it writes no PBF header"
            )),
            (true, true) => problems.push(format!("`{command}` is in both")),
            _ => {}
        }
    }
    for name in ROWS
        .iter()
        .map(|row| row.command)
        .chain(NO_PBF_HEADER.iter().map(|(name, _)| *name))
    {
        if !commands.iter().any(|c| c == name) {
            problems.push(format!(
                "`{name}` is in the table but the binary has no such subcommand"
            ));
        }
    }
    assert!(problems.is_empty(), "{}", problems.join("\n"));
}

#[test]
fn every_command_declares_what_a_plain_sorted_input_yields() {
    run_fixture(Fixture::Plain);
}

#[test]
fn every_command_declares_what_an_unsorted_input_yields() {
    run_fixture(Fixture::Unsorted);
}

#[test]
fn every_command_declares_what_a_locations_on_ways_input_yields() {
    run_fixture(Fixture::Low);
}

#[test]
fn every_command_declares_what_an_injected_prepass_input_yields() {
    run_fixture(Fixture::Prepass);
}

/// Extract stamped `Sort.Type_then_ID` on every output, whatever the input
/// declared. On unsorted input every strategy keeps the input's order, so the
/// output must not claim sorted - single region and the shared run of a
/// config alike.
#[test]
fn an_extract_of_unsorted_input_does_not_declare_sorted() {
    let invocation_scratch = pbfhogg_test_scratch::scratch();
    let fx = Fx::new(&[Fixture::Unsorted]);
    let region = region_arg();
    let mut runs: Vec<Invocation> = [
        &["--simple", "-b", region.as_str()][..],
        &["-b", region.as_str()][..],
        &["--smart", "-b", region.as_str()][..],
    ]
    .iter()
    .map(|extra| simple(&fx, "extract", &[fx.path(Fixture::Unsorted)], extra))
    .collect();
    runs.push(extract_config(&fx, Fixture::Unsorted));
    for (args, outputs) in runs {
        CliInvoker::new(&invocation_scratch)
            .args(&args)
            .assert_success();
        for output in outputs {
            assert!(
                !read_header(&output).is_sorted(),
                "{args:?}: {} declares Sort.Type_then_ID over unsorted input",
                output.display()
            );
            assert!(
                !read_contents(&output).sorted,
                "fixture precondition: content is unsorted"
            );
        }
    }
}

/// Commands that copy way blobs whole used to drop LocationsOnWays and the
/// prepass declarations from the header while copying the blobs that carry
/// them, and degrade dropped the prepass declarations once given
/// `--generator`. Each now keeps every declaration its blobs back.
#[test]
fn raw_copying_commands_keep_the_enrichment_their_blobs_carry() {
    let invocation_scratch = pbfhogg_test_scratch::scratch();
    let fx = Fx::new(&[Fixture::Prepass]);
    let input = fx.path(Fixture::Prepass);
    let pins = read_contents(&input).pins;
    let runs = [
        simple(&fx, "cat", std::slice::from_ref(&input), &[]),
        simple(&fx, "cat", std::slice::from_ref(&input), &["-t", "way"]),
        simple(&fx, "sort", std::slice::from_ref(&input), &[]),
        simple(
            &fx,
            "getid",
            std::slice::from_ref(&input),
            &["--invert", "n10"],
        ),
        simple(
            &fx,
            "degrade",
            std::slice::from_ref(&input),
            &["--strip-indexdata", "--generator", "gen"],
        ),
    ];
    for (args, outputs) in runs {
        CliInvoker::new(&invocation_scratch)
            .args(&args)
            .assert_success();
        let h = read_header(&outputs[0]);
        assert!(
            h.has_locations_on_ways() && h.has_way_members_v1() && h.has_shared_node_pins_v1(),
            "{args:?}: the output's way blobs carry all three enrichments, its header \
             declares {:?}",
            h.optional_features()
        );
        let c = read_contents(&outputs[0]);
        assert_eq!(
            c.ways,
            usize::try_from(WAYS).unwrap(),
            "{args:?}: every way reaches the output"
        );
        assert_eq!(c.ways_located, c.ways, "{args:?}");
        assert!(bad_way_member_blobs(&c).is_empty(), "{args:?}");
        assert!(missing_pins(&c).is_empty(), "{args:?}");
        assert_eq!(c.way_blobs_with_field5, c.way_blobs, "{args:?}");
        for (id, p) in &c.pins {
            assert_eq!(pins.get(id), Some(p), "{args:?}: way {id}");
        }
    }
}

/// Each way's inline coordinates, in file order, as decimicrodegree pairs.
fn way_coordinates(path: &Path) -> Vec<Vec<(i32, i32)>> {
    let mut ways = Vec::new();
    for blob in BlobReader::from_path(path).unwrap() {
        let BlobDecode::OsmData(block) = blob.unwrap().decode().unwrap() else {
            continue;
        };
        for element in block.elements() {
            if let Element::Way(w) = element {
                ways.push(
                    w.node_locations()
                        .map(|l| (l.decimicro_lat().unwrap(), l.decimicro_lon().unwrap()))
                        .collect(),
                );
            }
        }
    }
    ways
}

/// Renumber's splice rewrites a way's ID and refs only, so the header row's
/// coverage check is not enough: every way must come out at its rank with the
/// very coordinates it went in with, and the kept declaration is not warned.
#[test]
fn renumber_keeps_every_inline_coordinate_of_a_located_input() {
    let invocation_scratch = pbfhogg_test_scratch::scratch();
    let fx = Fx::new(&[Fixture::Low]);
    let input = fx.path(Fixture::Low);
    let (args, outputs) = simple(&fx, "renumber", std::slice::from_ref(&input), &[]);
    let out = CliInvoker::new(&invocation_scratch)
        .args(&args)
        .assert_success();
    assert!(
        !out.stderr_str().contains("LocationsOnWays"),
        "renumber warned about a declaration it keeps: {}",
        out.stderr_str()
    );
    assert!(read_header(&outputs[0]).has_locations_on_ways());
    let before = way_coordinates(&input);
    assert_eq!(before.len(), usize::try_from(WAYS).unwrap());
    assert!(before.iter().all(|w| !w.is_empty()));
    assert_eq!(way_coordinates(&outputs[0]), before);
}

/// A distinct inline coordinate per ref, unlike any node record's.
fn inline_location(r: i64) -> (i32, i32) {
    let base = i32::try_from(r * 1000).unwrap();
    (base + 3, base + 7)
}

/// A sorted input declaring `LocationsOnWays`: nodes 10 to 12 lie in
/// `0.0009,0.0009,0.00125,0.00125` and nodes 30 and 31 outside it; ways 1
/// and 2 share a blob and way 3 has its own, so `getid --invert w2` rewrites
/// one way blob and copies the other. Each way carries [`inline_location`]
/// per ref, except a way listed in `refs_only`.
fn write_located_filter_input(path: &Path, refs_only: &[i64]) {
    let header = HeaderBuilder::new()
        .sorted()
        .optional_feature("LocationsOnWays")
        .build()
        .unwrap();
    let mut writer = PbfWriter::new(
        std::io::BufWriter::new(std::fs::File::create(path).unwrap()),
        Compression::default(),
    );
    writer.write_header(&header).unwrap();
    let mut bb = BlockBuilder::new();
    for id in [10i64, 11, 12, 30, 31] {
        let coord = i32::try_from(id * 1000).unwrap();
        bb.add_node(id, coord, coord, std::iter::empty::<(&str, &str)>(), None);
    }
    writer
        .write_primitive_block(bb.take().unwrap().unwrap())
        .unwrap();
    for blob in [&LOCATED_WAYS[..2], &LOCATED_WAYS[2..]] {
        for &(id, refs) in blob {
            if refs_only.contains(&id) {
                bb.add_way(id, [("highway", "path")], refs, None);
            } else {
                let locs: Vec<(i32, i32)> = refs.iter().map(|&r| inline_location(r)).collect();
                bb.add_way_with_locations(id, [("highway", "path")], refs, &locs, None);
            }
        }
        writer
            .write_primitive_block(bb.take().unwrap().unwrap())
            .unwrap();
    }
    writer.flush().unwrap();
}

/// The ways of [`write_located_filter_input`], with their refs.
const LOCATED_WAYS: [(i64, &[i64]); 3] = [(1, &[10, 30, 11]), (2, &[30, 31]), (3, &[12, 31])];

/// The filters that write selected ways whole, each on an input declaring
/// `LocationsOnWays`.
const LOCATED_FILTERS: &[&[&str]] = &[
    &["extract", "--simple", "-b", "0.0009,0.0009,0.00125,0.00125"],
    &["extract", "-b", "0.0009,0.0009,0.00125,0.00125"],
    &["extract", "--smart", "-b", "0.0009,0.0009,0.00125,0.00125"],
    &["tags-filter", "w/highway"],
    &["tags-filter", "-R", "w/highway"],
    &["getid", "w1", "w3"],
    &["getid", "-r", "w1"],
    &["getid", "--invert", "w2"],
    &["getparents", "n10"],
];

/// A filter writes each selected way with the inline coordinate its input
/// recorded beside each ref, position by position, including the refs to
/// nodes a simple extract leaves out; the declaration is kept and not
/// warned. The header table's coverage check alone would miss a coordinate
/// paired with the wrong ref.
#[test]
fn filters_keep_each_inline_coordinate_beside_its_ref() {
    let invocation_scratch = pbfhogg_test_scratch::scratch();
    let dir = crate::common::test_scratch();
    let input = dir.path().join("located.osm.pbf");
    write_located_filter_input(&input, &[]);
    for (i, command) in LOCATED_FILTERS.iter().enumerate() {
        let output = dir.path().join(format!("out{i}.osm.pbf"));
        let out = CliInvoker::new(&invocation_scratch)
            .arg(command[0])
            .arg(&input)
            .args(&command[1..])
            .arg("-o")
            .arg(&output)
            .assert_success();
        assert!(
            !out.stderr_str().contains("LocationsOnWays"),
            "{command:?} warned about a declaration it keeps: {}",
            out.stderr_str()
        );
        assert!(read_header(&output).has_locations_on_ways(), "{command:?}");
        let mut ways = 0;
        let mut out_of_region = false;
        for blob in BlobReader::from_path(&output).unwrap() {
            let BlobDecode::OsmData(block) = blob.unwrap().decode().unwrap() else {
                continue;
            };
            for element in block.elements() {
                match element {
                    Element::Way(w) => {
                        let got: Vec<(i64, (i32, i32))> =
                            w.refs()
                                .zip(w.node_locations().map(|l| {
                                    (l.decimicro_lat().unwrap(), l.decimicro_lon().unwrap())
                                }))
                                .collect();
                        let (_, refs) = LOCATED_WAYS.iter().find(|(id, _)| *id == w.id()).unwrap();
                        let want: Vec<(i64, (i32, i32))> =
                            refs.iter().map(|&r| (r, inline_location(r))).collect();
                        assert_eq!(got, want, "{command:?}: way {}", w.id());
                        assert_eq!(w.node_locations().count(), refs.len(), "{command:?}");
                        ways += 1;
                    }
                    Element::Node(n) if n.id() == 30 => out_of_region = true,
                    Element::DenseNode(n) if n.id() == 30 => out_of_region = true,
                    _ => {}
                }
            }
        }
        assert!(ways > 0, "{command:?} wrote no way");
        if command[1] == "--simple" {
            assert!(
                !out_of_region,
                "simple extract wrote the node outside the region"
            );
        }
    }
}

/// A selected way with refs and no coordinates, in an input declaring
/// `LocationsOnWays`, is refused: writing it would leave a way the kept
/// declaration misdescribes.
#[test]
fn filters_refuse_a_selected_way_without_the_declared_coordinates() {
    let invocation_scratch = pbfhogg_test_scratch::scratch();
    let dir = crate::common::test_scratch();
    let input = dir.path().join("located.osm.pbf");
    write_located_filter_input(&input, &[1, 3]);
    for (i, command) in LOCATED_FILTERS.iter().enumerate() {
        let output = dir.path().join(format!("out{i}.osm.pbf"));
        CliInvoker::new(&invocation_scratch)
            .arg(command[0])
            .arg(&input)
            .args(&command[1..])
            .arg("-o")
            .arg(&output)
            .assert_refused("0 inline location(s)");
    }
}

/// Plain `cat` gives a blob indexdata and keeps the rest of its header, the way
/// members among it, so whichever blobs lack indexdata, the output holds and
/// declares all that the input does. `cat --type` encodes such a blob anew,
/// without what the header has promised by then. It refuses that, and the advice
/// it gives can be followed.
#[test]
fn an_unindexed_way_blob_cannot_break_a_declared_enrichment() {
    let invocation_scratch = pbfhogg_test_scratch::scratch();
    let fx = Fx::new(&[Fixture::Prepass]);
    let input = fx.path(Fixture::Prepass);
    let bytes = std::fs::read(&input).unwrap();
    let source = read_contents(&input);
    let way_blob = BlobReader::from_path(&input)
        .unwrap()
        .position(|blob| {
            matches!(
                blob.unwrap().decode().unwrap(),
                BlobDecode::OsmData(block) if block.elements().any(|e| matches!(e, Element::Way(_)))
            )
        })
        .unwrap();
    let blobs = crate::common::adversarial::locate_blobs(&bytes).len();
    let strip = |frames: &[usize]| {
        frames.iter().fold(bytes.clone(), |bytes, &frame| {
            crate::common::adversarial::strip_blob_header_fields(&bytes, frame, &[2])
        })
    };
    let every: Vec<usize> = (1..blobs).collect();
    let mixed = fx.dir.path().join("mixed.osm.pbf");
    for frames in [&[way_blob][..], &[1], &every] {
        std::fs::write(&mixed, strip(frames)).unwrap();
        for extra in [&[][..], &["--repair"]] {
            let (args, outputs) = simple(&fx, "cat", std::slice::from_ref(&mixed), extra);
            let out = CliInvoker::new(&invocation_scratch)
                .args(&args)
                .assert_success();
            assert!(
                !out.stderr_str().contains("does not declare"),
                "{frames:?} {extra:?}: {}",
                out.stderr_str()
            );
            let h = read_header(&outputs[0]);
            assert!(
                h.has_locations_on_ways() && h.has_way_members_v1() && h.has_shared_node_pins_v1(),
                "{frames:?} {extra:?}: {:?}",
                h.optional_features()
            );
            let c = read_contents(&outputs[0]);
            assert_eq!(c.way_blob_members, source.way_blob_members, "{frames:?}");
            assert_eq!(c.pins, source.pins, "{frames:?}");
            CliInvoker::new(&invocation_scratch)
                .args(["check", "--index"])
                .arg(&outputs[0])
                .assert_success();
        }
    }

    std::fs::write(&mixed, strip(&[way_blob])).unwrap();
    let (args, outputs) = simple(&fx, "cat", std::slice::from_ref(&mixed), &["-t", "way"]);
    CliInvoker::new(&invocation_scratch)
        .args(&args)
        .assert_refused("without indexdata")
        .assert_stderr_contains(&format!("pbfhogg cat {} -o", mixed.display()));
    assert!(!outputs[0].exists());
}

/// A cutoff before the input's replication state lowers the timestamp and
/// drops the sequence number, which named a later state than the data.
#[test]
fn time_filter_before_the_input_state_drops_the_sequence_number() {
    let invocation_scratch = pbfhogg_test_scratch::scratch();
    let fx = Fx::new(&[Fixture::Plain]);
    let (args, outputs) = simple(&fx, "time-filter", &[fx.path(Fixture::Plain)], &["500"]);
    CliInvoker::new(&invocation_scratch)
        .args(&args)
        .assert_success();
    let h = read_header(&outputs[0]);
    assert_eq!(h.osmosis_replication_timestamp(), Some(500));
    assert_eq!(h.osmosis_replication_sequence_number(), None);
    assert_eq!(h.osmosis_replication_base_url(), Some(REPLICATION_URL));
}

/// `--output-header osmosis_replication_timestamp` takes the same two
/// spellings as time-filter's cutoff, and a time before 1970 in either.
#[test]
fn the_replication_timestamp_override_accepts_rfc3339() {
    let invocation_scratch = pbfhogg_test_scratch::scratch();
    let fx = Fx::new(&[Fixture::Plain]);
    for (value, seconds) in [
        ("1970-01-01T00:33:20Z", 2000),
        ("1969-12-31T23:59:59Z", -1),
        ("-1", -1),
    ] {
        let header = format!("osmosis_replication_timestamp={value}");
        let (args, outputs) = simple(
            &fx,
            "cat",
            &[fx.path(Fixture::Plain)],
            &["--output-header", &header],
        );
        CliInvoker::new(&invocation_scratch)
            .args(&args)
            .assert_success();
        assert_eq!(
            read_header(&outputs[0]).osmosis_replication_timestamp(),
            Some(seconds),
            "{value}: the fixture's own timestamp is {REPLICATION_TS}; the override must \
             replace it"
        );
    }
}

/// inspect prints the replication timestamp as a UTC timestamp in every
/// output, and the `--get` value of an in-range year feeds straight back into
/// the override. Past year 9999 it prints the expanded year, which the
/// override refuses while still taking the seconds.
#[test]
fn inspect_prints_the_replication_timestamp_as_utc_and_it_round_trips() {
    let fx = Fx::new(&[Fixture::Plain]);
    let inspect = |file: &Path, extra: &[&str]| -> String {
        let invocation_scratch = pbfhogg_test_scratch::scratch();
        let mut args: Vec<OsString> = vec!["inspect".into(), file.into()];
        args.extend(extra.iter().map(OsString::from));
        CliInvoker::new(&invocation_scratch)
            .args(&args)
            .assert_success()
            .stdout_str()
    };
    let stamp = |value: &str| -> PathBuf {
        let invocation_scratch = pbfhogg_test_scratch::scratch();
        let header = format!("osmosis_replication_timestamp={value}");
        let (args, outputs) = simple(
            &fx,
            "cat",
            &[fx.path(Fixture::Plain)],
            &["--output-header", &header],
        );
        CliInvoker::new(&invocation_scratch)
            .args(&args)
            .assert_success();
        outputs[0].clone()
    };

    for (secs, spelled) in [
        (2000_i64, "1970-01-01T00:33:20Z"),
        (253_402_300_800, "10000-01-01T00:00:00Z"),
    ] {
        let file = stamp(&secs.to_string());
        let header_only = inspect(&file, &["--get", "header.replication.timestamp"]);
        assert_eq!(header_only, format!("{spelled}\n"), "header-only --get");
        let full = inspect(
            &file,
            &["--get", "header.replication.timestamp", "--extended"],
        );
        assert_eq!(full, format!("{spelled}\n"), "full-scan --get");
        let text = inspect(&file, &[]);
        assert!(
            text.contains(&format!("timestamp {spelled}")),
            "text report: {text}"
        );
        let json: serde_json::Value = serde_json::from_str(&inspect(&file, &["--json"])).unwrap();
        assert_eq!(json["schema_version"], 6);
        assert_eq!(json["header"]["replication"]["timestamp"], spelled);
    }

    let round_tripped = stamp("1970-01-01T00:33:20Z");
    assert_eq!(
        read_header(&round_tripped).osmosis_replication_timestamp(),
        Some(2000)
    );

    // A refusal names the field and the value, and says what is wrong with it.
    let neither = "timestamp must be UNIX seconds or YYYY-MM-DDTHH:MM:SSZ";
    for (key, value, wrong) in [
        ("timestamp", "10000-01-01T00:00:00Z", neither),
        ("timestamp", "yesterday", neither),
        ("timestamp", "92233720368547758080x", neither),
        (
            "timestamp",
            "2026-13-01T00:00:00Z",
            "invalid month in timestamp",
        ),
        (
            "timestamp",
            "9223372036854775808",
            "timestamp in UNIX seconds does not fit a signed 64-bit integer",
        ),
        (
            "sequence_number",
            "-9223372036854775809",
            "sequence number does not fit a signed 64-bit integer",
        ),
        (
            "sequence_number",
            "92233720368547758080x",
            "sequence number must be an integer",
        ),
    ] {
        let invocation_scratch = pbfhogg_test_scratch::scratch();
        let entry = format!("osmosis_replication_{key}={value}");
        let (args, _) = simple(
            &fx,
            "cat",
            &[fx.path(Fixture::Plain)],
            &["--output-header", &entry],
        );
        CliInvoker::new(&invocation_scratch)
            .args(&args)
            .assert_usage(&format!(
                "invalid osmosis_replication_{key}: '{value}' (nothing after the = omits the \
                 field): {wrong}"
            ));
    }
}

/// apply-changes drops the base's replication position, and a caller that
/// knows the new one stamps it.
#[test]
fn apply_changes_takes_the_new_replication_position_from_the_caller() {
    let invocation_scratch = pbfhogg_test_scratch::scratch();
    let fx = Fx::new(&[Fixture::Plain]);
    let (args, outputs) = simple(
        &fx,
        "apply-changes",
        &[fx.path(Fixture::Plain), fx.osc()],
        &[
            "--output-header",
            "osmosis_replication_sequence_number=8",
            "--output-header",
            "osmosis_replication_timestamp=2000",
        ],
    );
    CliInvoker::new(&invocation_scratch)
        .args(&args)
        .assert_success();
    let h = read_header(&outputs[0]);
    assert_eq!(h.osmosis_replication_timestamp(), Some(2000));
    assert_eq!(h.osmosis_replication_sequence_number(), Some(8));
    assert_eq!(h.osmosis_replication_base_url(), Some(REPLICATION_URL));
}

/// An empty `--output-header` value omits the field, on the policy path and
/// on degrade's verbatim passthrough alike, and leaves the others alone.
#[test]
fn an_empty_output_header_value_omits_the_field() {
    let invocation_scratch = pbfhogg_test_scratch::scratch();
    let fx = Fx::new(&[Fixture::Plain]);
    let clear = [
        "--output-header",
        "osmosis_replication_base_url=",
        "--output-header",
        "osmosis_replication_sequence_number=",
    ];
    let runs = [
        simple(&fx, "cat", &[fx.path(Fixture::Plain)], &clear),
        simple(
            &fx,
            "degrade",
            &[fx.path(Fixture::Plain)],
            &[&["--strip-tagdata"][..], &clear[..]].concat(),
        ),
    ];
    for (args, outputs) in runs {
        CliInvoker::new(&invocation_scratch)
            .args(&args)
            .assert_success();
        let h = read_header(&outputs[0]);
        assert_eq!(h.osmosis_replication_base_url(), None, "{args:?}");
        assert_eq!(h.osmosis_replication_sequence_number(), None, "{args:?}");
        assert_eq!(
            h.osmosis_replication_timestamp(),
            Some(REPLICATION_TS),
            "{args:?}"
        );
    }
}

/// OSC output has no PBF header, so the header flags are refused rather than
/// silently ignored.
#[test]
fn tags_filter_osc_mode_refuses_header_overrides() {
    let invocation_scratch = pbfhogg_test_scratch::scratch();
    let fx = Fx::new(&[Fixture::Plain]);
    let out = fx.dir.path().join("out.osc");
    for flags in [
        &["--generator", "gen"][..],
        &["--output-header", "osmosis_replication_sequence_number=1"][..],
    ] {
        let run = CliInvoker::new(&invocation_scratch)
            .arg("tags-filter")
            .arg(fx.osc())
            .args(["--input-kind", "osc", "amenity", "-o"])
            .arg(&out)
            .args(flags)
            .run();
        assert_eq!(
            run.status.code(),
            Some(EXIT_USAGE),
            "{flags:?} was accepted in OSC mode"
        );
        assert!(run.stderr_str().contains("not valid in OSC mode"));
    }
}
