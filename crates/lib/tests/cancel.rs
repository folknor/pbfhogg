//! The cancellation contract at the library level (ADR-0019).
//!
//! A command run under a `Host` whose `Invocation` token is tripped - before the
//! call, or at any checkpoint during it - returns `ErrorKind::Cancelled`,
//! publishes nothing, and leaves no output staging entry and no run scratch
//! behind. A publication whose decision was taken before the token tripped
//! completes, and its own outcome (an unsynced directory, say) stays
//! authoritative. Tokens are per invocation: tripping one stops only the runs
//! that observe it.
//!
//! The `sweeps!` call at the end of the scenarios gives every operation of the
//! library, a public function that takes a `&Host`, its scenarios, and says
//! what they leave out. Each operation gets its own sweep tests. The
//! source-policy rule `cancel_sweeps` holds the list to the public functions
//! of the library, and each scenario to the operation it stands under; it
//! wants the scenario functions plain, and says how. The mid-run sweep
//! trips the token from the checkpoint hook at sampled checkpoint ordinals
//! of each scenario, in process, so "mid-run" needs no signal and no timing.
//! That every operation is swept does not mean that all its modes are.
//!
//! What a scenario says of its mode is in words. Where the engine emits a
//! marker or a counter that tells the mode from the others, the scenario names
//! it after `shows`, and a run that completes has to have emitted it, or not to
//! have if a `!` stands before the name; where the
//! result tells it, the scenario asserts on that. Nothing holds the rest.
//!
//! The same scenarios carry the thread-startup contract: a scoped thread
//! spawn the OS refuses, at sampled spawn ordinals of each, ends the
//! run (no born thread left parked on a peer that never existed) with that
//! refusal as a typed I/O error, publishing nothing.

#![allow(clippy::unwrap_used, clippy::unwrap_in_result)]

use std::path::{Path, PathBuf};

use pbfhogg_test_scratch::TestScratch;

/// One library command, run against fixtures in `inputs`, writing to `out`
/// and putting any scratch in `scratch`.
type Command = fn(&Inputs, &Path, &Path, &pbfhogg::host::Host) -> pbfhogg::Result<()>;

struct Inputs {
    dir: TestScratch,
    /// The heavy ticket a scenario that needs one (an external join) runs
    /// under, one run at a time; `None` builds light hosts.
    ticket: Option<std::sync::Arc<crate::common::FdTicket>>,
}

impl Inputs {
    /// Inputs for light scenarios.
    fn new() -> Self {
        Self::build(None)
    }

    fn build(ticket: Option<std::sync::Arc<crate::common::FdTicket>>) -> Self {
        let dir = crate::common::test_scratch();
        crate::common::write_base_pbf(&dir.path().join("base.osm.pbf"));
        // The base with LocationsOnWays, for the commands that need way
        // geometry (export's ways, check's locations).
        let host = crate::common::test_host();
        pbfhogg::transform::add_locations_to_ways(
            &dir.path().join("base.osm.pbf"),
            crate::common::out(dir.path().join("altw.osm.pbf")),
            pbfhogg::scratch::RunScratch::create(dir.path(), &host).unwrap(),
            &pbfhogg::transform::AddLocationsToWaysOptions {
                keep_untagged_nodes: true,
                index: pbfhogg::transform::LocationIndex::Sparse,
                inject_prepass: false,
                ignore_missing_nodes: false,
                ..Default::default()
            },
            &host,
        )
        .unwrap();
        crate::common::write_changed_pbf(&dir.path().join("changed.osm.pbf"));
        // Elements with metadata, which time-filter refuses to go without.
        let mut nodes = crate::common::generate_nodes(300, 1);
        let mut ways = crate::common::generate_ways(40, 1, 5, 1);
        for n in &mut nodes {
            n.meta = Some(Default::default());
        }
        for w in &mut ways {
            w.meta = Some(Default::default());
        }
        crate::common::write_multi_block_test_pbf(
            &dir.path().join("meta.osm.pbf"),
            &nodes,
            &ways,
            &[],
            100,
        );
        // An unindexed file for the pair's unindexed single pass. Its ways
        // reference nodes 1 to 5 and its nodes are 10001 to 10300, so every
        // way blob misses in fact and is judged again after the pass. With
        // references that resolve, whether a way blob is judged again
        // depends on whether its node blob decoded first, so the run's
        // checkpoint count would vary between replays and the ordinal
        // sweep could not target them.
        crate::common::write_multi_block_non_indexed_pbf(
            &dir.path().join("raw.osm.pbf"),
            &crate::common::generate_nodes(300, 10_001),
            &crate::common::generate_ways(40, 1, 5, 1),
            &[],
            100,
        );
        write_history_pbf(&dir.path().join("history.osh.pbf"), false);
        write_history_pbf(&dir.path().join("chained.osh.pbf"), true);
        crate::common::write_synthetic_indexed_input(&dir.path().join("geo.osm.pbf"));
        std::fs::write(
            dir.path().join("change.osc"),
            b"<osmChange version=\"0.6\"><create>\
              <node id=\"1000\" version=\"1\" lat=\"0.001\" lon=\"0.002\">\
              <tag k=\"amenity\" v=\"cafe\"/></node></create></osmChange>",
        )
        .unwrap();
        write_change_files(dir.path());
        crate::common::write_base_pbf_non_indexed(&dir.path().join("base-raw.osm.pbf"));
        std::fs::write(dir.path().join("split-info.osm.pbf"), split_info_pbf()).unwrap();
        Self { dir, ticket }
    }

    fn path(&self, name: &str) -> PathBuf {
        self.dir.path().join(name)
    }
}

/// Two change files that leave one object in each section once simplified: a
/// node created, one modified (twice, once in each file) and one deleted.
fn write_change_files(dir: &Path) {
    let node = |id: u32, version: u32| {
        format!("<node id=\"{id}\" version=\"{version}\" lat=\"0.001\" lon=\"0.002\"/>")
    };
    let first = format!(
        "<create>{}</create><modify>{}</modify>",
        node(1000, 1),
        node(1001, 2)
    );
    let second = format!(
        "<modify>{}</modify><delete>{}</delete>",
        node(1001, 3),
        node(1002, 2)
    );
    for (name, sections) in [("first.osc", first), ("second.osc", second)] {
        std::fs::write(
            dir.join(name),
            format!("<osmChange version=\"0.6\">{sections}</osmChange>"),
        )
        .unwrap();
    }
}

/// Node 1 at (0, 0), whose metadata is stored in two parts, its version and its
/// changeset. No operation reads it but `concatenate` with repair.
fn split_info_pbf() -> Vec<u8> {
    let mut file = Vec::new();
    let mut writer = pbfhogg::write::PbfWriter::new(&mut file, pbfhogg::Compression::None);
    writer
        .write_header(&pbfhogg::write::HeaderBuilder::new().build().unwrap())
        .unwrap();
    writer.flush().unwrap();
    drop(writer);
    let node = [
        0x08, 0x02, 0x22, 0x02, 0x08, 0x01, 0x22, 0x02, 0x18, 0x05, 0x40, 0x00, 0x48, 0x00,
    ];
    // An empty string table, and a group with the node.
    let mut block = vec![0x0A, 0x02, 0x0A, 0x00, 0x12, 0x10, 0x0A, 0x0E];
    block.extend_from_slice(&node);
    let mut blob = vec![0x0A, u8::try_from(block.len()).unwrap()];
    blob.extend_from_slice(&block);
    file.extend_from_slice(&crate::common::adversarial::raw_frame("OSMData", &blob));
    file
}

/// The cutoff of the history time-filter scenario: between the second and
/// third version of every object in [`write_history_pbf`].
const HISTORY_CUTOFF: i64 = 250;

/// A sorted history file (`HistoricalInformation` declared): nodes 1 to 150
/// with three versions each (at 100, 200 and 300 seconds; every third
/// node's second version deleted), then ways 1 to 40 with two (at 100 and
/// 300) over those nodes. Blobs hold 77 records, so objects straddle most
/// seams and the history path holds blob endings across them. No more than
/// three blobs in a row share IDs, which multi-extract's simple route reads
/// together. With `chained`, relations 1 to 40 follow, in two versions each
/// over those ways, an object straddles every seam of its blobs, and
/// each kind has more of them than extract's simple route reads together: it
/// classifies and writes each kind in two passes.
fn write_history_pbf(path: &Path, chained: bool) {
    use pbfhogg::Compression;
    use pbfhogg::write::{BlockBuilder, HeaderBuilder, Metadata, PbfWriter};

    let (nodes_per_blob, ways_per_blob) = if chained { (40, 7) } else { (77, 77) };
    let file = std::fs::File::create(path).unwrap();
    let mut writer = PbfWriter::new(std::io::BufWriter::new(file), Compression::default());
    writer
        .write_header(&HeaderBuilder::new().sorted().historical().build().unwrap())
        .unwrap();
    let mut bb = BlockBuilder::new();
    let mut in_blob = 0;
    fn flush(
        bb: &mut BlockBuilder,
        in_blob: &mut usize,
        writer: &mut PbfWriter<std::io::BufWriter<std::fs::File>>,
    ) {
        if let Some(bytes) = bb.take().unwrap() {
            writer.write_primitive_block(bytes).unwrap();
        }
        *in_blob = 0;
    }
    let meta = |version: i32, timestamp: i64, visible: bool| Metadata {
        version,
        timestamp,
        changeset: 7,
        uid: 3,
        user: "u",
        visible,
    };
    for id in 1..=150_i64 {
        let coord = i32::try_from(id * 1000).unwrap();
        for (version, timestamp) in [(1, 100), (2, 200), (3, 300)] {
            let visible = !(version == 2 && id % 3 == 0);
            bb.add_node(
                id,
                coord,
                coord,
                [("name", "x")],
                Some(&meta(version, timestamp, visible)),
            );
            in_blob += 1;
            if in_blob >= nodes_per_blob && !(chained && version == 3) {
                flush(&mut bb, &mut in_blob, &mut writer);
            }
        }
    }
    flush(&mut bb, &mut in_blob, &mut writer);
    for id in 1..=40_i64 {
        for (version, timestamp) in [(1, 100), (2, 300)] {
            bb.add_way(
                id,
                [("highway", "x")],
                &[id, id + 1],
                Some(&meta(version, timestamp, true)),
            );
            in_blob += 1;
            if in_blob >= ways_per_blob && !(chained && version == 2) {
                flush(&mut bb, &mut in_blob, &mut writer);
            }
        }
    }
    flush(&mut bb, &mut in_blob, &mut writer);
    for id in (1..=40_i64).filter(|_| chained) {
        for (version, timestamp) in [(1, 100), (2, 300)] {
            bb.add_relation(
                id,
                [("type", "site")],
                &[pbfhogg::write::MemberData {
                    id: pbfhogg::MemberId::Way(id),
                    role: "",
                }],
                Some(&meta(version, timestamp, true)),
            );
            in_blob += 1;
            if in_blob >= ways_per_blob && version == 1 {
                flush(&mut bb, &mut in_blob, &mut writer);
            }
        }
    }
    flush(&mut bb, &mut in_blob, &mut writer);
    writer.flush().unwrap();
}

fn host_with(cancel: pbfhogg::host::Invocation, inputs: &Inputs) -> pbfhogg::host::Host {
    let host = match &inputs.ticket {
        Some(ticket) => crate::common::heavy_host(ticket),
        None => crate::common::test_host(),
    };
    pbfhogg::host::Host {
        invocation: cancel,
        ..host
    }
}

fn sort(i: &Inputs, out: &Path, _: &Path, host: &pbfhogg::host::Host) -> pbfhogg::Result<()> {
    pbfhogg::transform::sort(
        &i.path("base.osm.pbf"),
        crate::common::out(out.join("out.osm.pbf")),
        &Default::default(),
        host,
    )
    .map(drop)
}

fn concatenate(
    i: &Inputs,
    inputs: &[&str],
    out: &Path,
    host: &pbfhogg::host::Host,
    options: &pbfhogg::transform::ConcatenateOptions,
) -> pbfhogg::Result<()> {
    let inputs: Vec<_> = inputs.iter().map(|name| i.path(name)).collect();
    let inputs: Vec<_> = inputs.iter().collect();
    pbfhogg::transform::concatenate(
        &inputs,
        crate::common::out(out.join("out.osm.pbf")),
        options,
        host,
    )
    .map(drop)
}

fn concatenate_copies(
    i: &Inputs,
    out: &Path,
    _: &Path,
    host: &pbfhogg::host::Host,
) -> pbfhogg::Result<()> {
    let options = Default::default();
    concatenate(i, &["base.osm.pbf", "meta.osm.pbf"], out, host, &options)
}

fn concatenate_two_kinds(
    i: &Inputs,
    out: &Path,
    _: &Path,
    host: &pbfhogg::host::Host,
) -> pbfhogg::Result<()> {
    let options = pbfhogg::transform::ConcatenateOptions {
        type_filter: pbfhogg::TypeFilter {
            nodes: true,
            ways: true,
            relations: false,
        },
        ..Default::default()
    };
    concatenate(i, &["base.osm.pbf"], out, host, &options)
}

fn concatenate_cleaned(
    i: &Inputs,
    out: &Path,
    _: &Path,
    host: &pbfhogg::host::Host,
) -> pbfhogg::Result<()> {
    let options = pbfhogg::transform::ConcatenateOptions {
        clean: pbfhogg::CleanAttrs {
            version: true,
            ..Default::default()
        },
        ..Default::default()
    };
    concatenate(i, &["meta.osm.pbf"], out, host, &options)
}

fn concatenate_unindexed(
    i: &Inputs,
    out: &Path,
    _: &Path,
    host: &pbfhogg::host::Host,
) -> pbfhogg::Result<()> {
    let input = i.path("base-raw.osm.pbf");
    let stats = pbfhogg::transform::concatenate(
        &[&input],
        crate::common::out(out.join("out.osm.pbf")),
        &Default::default(),
        host,
    )?;
    assert!(stats.blobs_copied > 0);
    assert_eq!(stats.blobs_opened, stats.blobs_copied, "{stats:?}");
    Ok(())
}

fn concatenate_unindexed_kind(
    i: &Inputs,
    out: &Path,
    _: &Path,
    host: &pbfhogg::host::Host,
) -> pbfhogg::Result<()> {
    let input = i.path("base-raw.osm.pbf");
    let stats = pbfhogg::transform::concatenate(
        &[&input],
        crate::common::out(out.join("out.osm.pbf")),
        &pbfhogg::transform::ConcatenateOptions {
            type_filter: pbfhogg::TypeFilter {
                nodes: false,
                ways: true,
                relations: false,
            },
            allow_unindexed: true,
            ..Default::default()
        },
        host,
    )?;
    assert_eq!(stats.elements_reencoded, 40);
    Ok(())
}

fn concatenate_repaired(
    i: &Inputs,
    out: &Path,
    _: &Path,
    host: &pbfhogg::host::Host,
) -> pbfhogg::Result<()> {
    let inputs = [i.path("split-info.osm.pbf"), i.path("base.osm.pbf")];
    let stats = pbfhogg::transform::concatenate(
        &[&inputs[0], &inputs[1]],
        crate::common::out(out.join("out.osm.pbf")),
        &pbfhogg::transform::ConcatenateOptions {
            repair_repeated_info: true,
            ..Default::default()
        },
        host,
    )?;
    assert_eq!(stats.blobs_repaired, 1);
    Ok(())
}

/// The base and its changed version share most IDs, so that blobs are decoded
/// and merged, not only copied.
fn merge(i: &Inputs, out: &Path, _: &Path, host: &pbfhogg::host::Host) -> pbfhogg::Result<()> {
    pbfhogg::transform::merge(
        &[&i.path("base.osm.pbf"), &i.path("changed.osm.pbf")],
        crate::common::out(out.join("out.osm.pbf")),
        &Default::default(),
        host,
    )
    .map(drop)
}

fn reindex(i: &Inputs, out: &Path, _: &Path, host: &pbfhogg::host::Host) -> pbfhogg::Result<()> {
    pbfhogg::transform::reindex(
        &i.path("raw.osm.pbf"),
        crate::common::out(out.join("out.osm.pbf")),
        &Default::default(),
        host,
    )
    .map(drop)
}

fn altw(
    i: &Inputs,
    out: &Path,
    scratch: &Path,
    host: &pbfhogg::host::Host,
    index_type: pbfhogg::transform::LocationIndex,
) -> pbfhogg::Result<()> {
    pbfhogg::transform::add_locations_to_ways(
        &i.path("base.osm.pbf"),
        crate::common::out(out.join("out.osm.pbf")),
        pbfhogg::scratch::RunScratch::create(scratch, host)?,
        &pbfhogg::transform::AddLocationsToWaysOptions {
            keep_untagged_nodes: true,
            index: index_type,
            inject_prepass: false,
            ignore_missing_nodes: false,
            ..Default::default()
        },
        host,
    )
    .map(drop)
}

fn altw_sparse(
    i: &Inputs,
    out: &Path,
    scratch: &Path,
    host: &pbfhogg::host::Host,
) -> pbfhogg::Result<()> {
    altw(
        i,
        out,
        scratch,
        host,
        pbfhogg::transform::LocationIndex::Sparse,
    )
}

fn altw_external(
    i: &Inputs,
    out: &Path,
    scratch: &Path,
    host: &pbfhogg::host::Host,
) -> pbfhogg::Result<()> {
    altw(
        i,
        out,
        scratch,
        host,
        pbfhogg::transform::LocationIndex::External,
    )
}

fn apply_changes(
    i: &Inputs,
    out: &Path,
    _: &Path,
    host: &pbfhogg::host::Host,
) -> pbfhogg::Result<()> {
    pbfhogg::changes::apply_changes(
        &i.path("base.osm.pbf"),
        &i.path("change.osc"),
        crate::common::out(out.join("out.osm.pbf")),
        &pbfhogg::changes::ApplyChangesOptions::default(),
        host,
    )
    .map(drop)
}

fn apply_changes_one_worker(
    i: &Inputs,
    out: &Path,
    _: &Path,
    host: &pbfhogg::host::Host,
) -> pbfhogg::Result<()> {
    pbfhogg::changes::apply_changes(
        &i.path("base.osm.pbf"),
        &i.path("change.osc"),
        crate::common::out(out.join("out.osm.pbf")),
        &pbfhogg::changes::ApplyChangesOptions {
            parallelism: pbfhogg::Parallelism::from_jobs(1),
            ..Default::default()
        },
        host,
    )
    .map(drop)
}

/// One reader reads the inputs in turn, so nothing is spilled and the run needs
/// no scratch.
fn merge_changes_one_worker(
    i: &Inputs,
    out: &Path,
    _: &Path,
    host: &pbfhogg::host::Host,
) -> pbfhogg::Result<()> {
    pbfhogg::changes::merge_changes(
        &[&i.path("first.osc"), &i.path("second.osc")],
        crate::common::out(out.join("merged.osc.gz")),
        None,
        &pbfhogg::changes::MergeChangesOptions {
            parallelism: pbfhogg::Parallelism::from_jobs(1),
        },
        host,
    )
    .map(drop)
}

fn merge_changes(
    i: &Inputs,
    out: &Path,
    scratch: &Path,
    host: &pbfhogg::host::Host,
) -> pbfhogg::Result<()> {
    let osc = i.path("change.osc");
    // The second input spills its one member, and its file is closed,
    // before the first is read: every checkpoint of the run then falls at a
    // fixed point of the spill, so the sweep trips inside it and inside the
    // copy-back.
    #[cfg(pbfhogg_test_hooks)]
    host.invocation
        .faults()
        .merge_changes_spill_first
        .store(1, std::sync::atomic::Ordering::SeqCst);
    pbfhogg::changes::merge_changes(
        &[&osc, &osc],
        crate::common::out(out.join("merged.osc.gz")),
        Some(pbfhogg::scratch::RunScratch::create(scratch, host)?),
        &pbfhogg::changes::MergeChangesOptions {
            parallelism: pbfhogg::Parallelism::from_jobs(2),
        },
        host,
    )?;
    #[cfg(pbfhogg_test_hooks)]
    assert_eq!(
        host.invocation
            .faults()
            .merge_changes_members_spilled
            .load(std::sync::atomic::Ordering::SeqCst),
        1
    );
    Ok(())
}

fn simplify(
    i: &Inputs,
    out: &Path,
    host: &pbfhogg::host::Host,
    jobs: usize,
) -> pbfhogg::Result<()> {
    let options = pbfhogg::changes::SimplifyChangesOptions {
        parallelism: pbfhogg::Parallelism::from_jobs(jobs),
        ..pbfhogg::changes::SimplifyChangesOptions::default()
    };
    let stats = pbfhogg::changes::simplify_changes(
        &[&i.path("first.osc"), &i.path("second.osc")],
        crate::common::out(out),
        &options,
        host,
    )?;
    assert_eq!((stats.changes_in, stats.changes_out), (4, 3));
    let gzip = std::fs::read(out).unwrap().starts_with(&[0x1F, 0x8B]);
    assert_eq!(gzip, out.extension() == Some("gz".as_ref()));
    Ok(())
}

fn simplify_gzip(
    i: &Inputs,
    out: &Path,
    _: &Path,
    host: &pbfhogg::host::Host,
) -> pbfhogg::Result<()> {
    simplify(i, &out.join("simplified.osc.gz"), host, 2)
}

fn simplify_plain(
    i: &Inputs,
    out: &Path,
    _: &Path,
    host: &pbfhogg::host::Host,
) -> pbfhogg::Result<()> {
    simplify(i, &out.join("simplified.osc"), host, 2)
}

fn simplify_one_worker(
    i: &Inputs,
    out: &Path,
    _: &Path,
    host: &pbfhogg::host::Host,
) -> pbfhogg::Result<()> {
    simplify(i, &out.join("simplified.osc.gz"), host, 1)
}

fn diff_parallel(
    i: &Inputs,
    _: &Path,
    _: &Path,
    host: &pbfhogg::host::Host,
) -> pbfhogg::Result<()> {
    diff(i, "base.osm.pbf", pbfhogg::TypeFilter::all(), 2, host)
}

/// Restricted to one kind the planner waits for the merge workers and may start
/// speculative helpers.
fn diff_relations(
    i: &Inputs,
    _: &Path,
    _: &Path,
    host: &pbfhogg::host::Host,
) -> pbfhogg::Result<()> {
    let relations = pbfhogg::TypeFilter {
        nodes: false,
        ways: false,
        relations: true,
    };
    diff(i, "base.osm.pbf", relations, 2, host)
}

fn diff_one_worker(
    i: &Inputs,
    _: &Path,
    _: &Path,
    host: &pbfhogg::host::Host,
) -> pbfhogg::Result<()> {
    diff(i, "base.osm.pbf", pbfhogg::TypeFilter::all(), 1, host)
}

fn diff_unindexed(
    i: &Inputs,
    _: &Path,
    _: &Path,
    host: &pbfhogg::host::Host,
) -> pbfhogg::Result<()> {
    diff(i, "base-raw.osm.pbf", pbfhogg::TypeFilter::all(), 2, host)
}

/// A text diff writes neither a file output nor scratch.
fn diff(
    i: &Inputs,
    old: &str,
    type_filter: pbfhogg::TypeFilter,
    jobs: usize,
    host: &pbfhogg::host::Host,
) -> pbfhogg::Result<()> {
    pbfhogg::changes::diff(
        &i.path(old),
        &i.path("changed.osm.pbf"),
        &mut Vec::new(),
        &pbfhogg::changes::DiffOptions {
            compare: pbfhogg::changes::CompareOptions {
                type_filter,
                parallelism: pbfhogg::Parallelism::from_jobs(jobs),
                ..pbfhogg::changes::CompareOptions::default()
            },
            ..pbfhogg::changes::DiffOptions::default()
        },
        host,
    )
    .map(drop)
}

fn compare(i: &Inputs, old: &str, jobs: usize, host: &pbfhogg::host::Host) -> pbfhogg::Result<()> {
    pbfhogg::changes::diff_stats(
        &i.path(old),
        &i.path("changed.osm.pbf"),
        &pbfhogg::changes::CompareOptions {
            parallelism: pbfhogg::Parallelism::from_jobs(jobs),
            ..Default::default()
        },
        host,
    )
    .map(drop)
}

fn diff_stats(i: &Inputs, _: &Path, _: &Path, host: &pbfhogg::host::Host) -> pbfhogg::Result<()> {
    compare(i, "base.osm.pbf", 2, host)
}

fn diff_stats_one_worker(
    i: &Inputs,
    _: &Path,
    _: &Path,
    host: &pbfhogg::host::Host,
) -> pbfhogg::Result<()> {
    compare(i, "base.osm.pbf", 1, host)
}

fn diff_stats_unindexed(
    i: &Inputs,
    _: &Path,
    _: &Path,
    host: &pbfhogg::host::Host,
) -> pbfhogg::Result<()> {
    compare(i, "base-raw.osm.pbf", 2, host)
}

fn derive(
    i: &Inputs,
    old: &str,
    jobs: usize,
    out: &Path,
    scratch: &Path,
    host: &pbfhogg::host::Host,
) -> pbfhogg::Result<()> {
    pbfhogg::changes::derive_changes(
        &i.path(old),
        &i.path("changed.osm.pbf"),
        crate::common::out(out.join("delta.osc.gz")),
        pbfhogg::scratch::RunScratch::create(scratch, host)?,
        &pbfhogg::changes::DeriveChangesOptions {
            parallelism: pbfhogg::Parallelism::from_jobs(jobs),
            ..pbfhogg::changes::DeriveChangesOptions::default()
        },
        host,
    )
    .map(drop)
}

fn derive_changes(
    i: &Inputs,
    out: &Path,
    scratch: &Path,
    host: &pbfhogg::host::Host,
) -> pbfhogg::Result<()> {
    derive(i, "base.osm.pbf", 2, out, scratch, host)
}

fn derive_changes_one_worker(
    i: &Inputs,
    out: &Path,
    scratch: &Path,
    host: &pbfhogg::host::Host,
) -> pbfhogg::Result<()> {
    derive(i, "base.osm.pbf", 1, out, scratch, host)
}

fn derive_changes_unindexed(
    i: &Inputs,
    out: &Path,
    scratch: &Path,
    host: &pbfhogg::host::Host,
) -> pbfhogg::Result<()> {
    derive(i, "base-raw.osm.pbf", 2, out, scratch, host)
}

fn geocode(
    i: &Inputs,
    out: &Path,
    scratch: &Path,
    host: &pbfhogg::host::Host,
) -> pbfhogg::Result<()> {
    let output = pbfhogg::geocode_index::builder::index_output(
        out.join("index"),
        pbfhogg::Overwrite::Refuse,
        &host.diagnostics,
    )?;
    pbfhogg::geocode_index::builder::build_geocode_index(
        &i.path("geo.osm.pbf"),
        &pbfhogg::geocode_index::builder::BuildConfig {
            allow_unindexed: true,
            ..Default::default()
        },
        output,
        host,
        pbfhogg::scratch::RunScratch::create(scratch, host)?,
    )
    .map(drop)
}

fn digest(i: &Inputs, _: &Path, _: &Path, host: &pbfhogg::host::Host) -> pbfhogg::Result<()> {
    pbfhogg::inspect::digest(
        &i.path("base.osm.pbf"),
        &pbfhogg::inspect::DigestOptions::default(),
        host,
    )
    .map(drop)
}

fn check_refs(i: &Inputs, _: &Path, _: &Path, host: &pbfhogg::host::Host) -> pbfhogg::Result<()> {
    pbfhogg::inspect::check_references(
        &i.path("base.osm.pbf"),
        &pbfhogg::inspect::CheckReferencesOptions {
            relations: true,
            max_violations: Some(0),
            ..Default::default()
        },
        host,
    )
    .map(drop)
}

fn check_index(i: &Inputs, _: &Path, _: &Path, host: &pbfhogg::host::Host) -> pbfhogg::Result<()> {
    pbfhogg::inspect::check_blob_indexes(
        &i.path("base.osm.pbf"),
        &pbfhogg::inspect::CheckBlobIndexesOptions {
            max_violations: None,
            ..Default::default()
        },
        host,
    )
    .map(drop)
}

fn check_ids(i: &Inputs, _: &Path, _: &Path, host: &pbfhogg::host::Host) -> pbfhogg::Result<()> {
    pbfhogg::inspect::check_ids(
        &i.path("base.osm.pbf"),
        &pbfhogg::inspect::CheckIdsOptions {
            find_duplicates: true,
            max_violations: None,
            ..Default::default()
        },
        host,
    )
    .map(drop)
}

/// The default pair (IDs with full duplicate sets, and references with
/// relation members) over `input`; the reference check's own error is the
/// run's when the ID check completed.
fn check_pair(i: &Inputs, input: &str, host: &pbfhogg::host::Host) -> pbfhogg::Result<()> {
    let pair = pbfhogg::inspect::check_ids_and_references(
        &i.path(input),
        &pbfhogg::inspect::CheckIdsOptions {
            find_duplicates: true,
            max_violations: None,
            ..Default::default()
        },
        &pbfhogg::inspect::CheckReferencesOptions {
            relations: true,
            max_violations: Some(0),
            ..Default::default()
        },
        host,
    )?;
    pair.ids.map(drop)?;
    pair.references.map(drop)
}

fn check_pair_indexed(
    i: &Inputs,
    _: &Path,
    _: &Path,
    host: &pbfhogg::host::Host,
) -> pbfhogg::Result<()> {
    check_pair(i, "base.osm.pbf", host)
}

fn check_pair_unindexed(
    i: &Inputs,
    _: &Path,
    _: &Path,
    host: &pbfhogg::host::Host,
) -> pbfhogg::Result<()> {
    check_pair(i, "raw.osm.pbf", host)
}

fn check_locations(
    i: &Inputs,
    _: &Path,
    _: &Path,
    host: &pbfhogg::host::Host,
) -> pbfhogg::Result<()> {
    pbfhogg::inspect::check_way_locations(
        &i.path("altw.osm.pbf"),
        &pbfhogg::inspect::CheckWayLocationsOptions {
            max_violations: None,
            ..Default::default()
        },
        host,
    )
    .map(drop)
}

fn degrade(i: &Inputs, out: &Path, _: &Path, host: &pbfhogg::host::Host) -> pbfhogg::Result<()> {
    pbfhogg::transform::degrade(
        &i.path("base.osm.pbf"),
        crate::common::out(out.join("out.osm.pbf")),
        pbfhogg::transform::DegradeFlags {
            strip_indexdata: true,
            ..Default::default()
        },
        &Default::default(),
        host,
    )
    .map(drop)
}

fn export(i: &Inputs, _: &Path, _: &Path, host: &pbfhogg::host::Host) -> pbfhogg::Result<()> {
    pbfhogg::geojson::export(
        &i.path("altw.osm.pbf"),
        &mut Vec::new(),
        &Default::default(),
        host,
    )
    .map(drop)
}

fn locate_and_export_ways(
    i: &Inputs,
    _: &Path,
    scratch: &Path,
    host: &pbfhogg::host::Host,
) -> pbfhogg::Result<()> {
    pbfhogg::geojson::locate_and_export_ways(
        &i.path("base.osm.pbf"),
        &mut Vec::new(),
        pbfhogg::scratch::RunScratch::create(scratch, host)?,
        &Default::default(),
        host,
    )
    .map(drop)
}

fn extract(
    i: &Inputs,
    input: &str,
    out: &Path,
    host: &pbfhogg::host::Host,
    strategy: pbfhogg::subset::ExtractStrategy,
) -> pbfhogg::Result<()> {
    pbfhogg::subset::extract(
        &i.path(input),
        crate::common::out(out.join("out.osm.pbf")),
        &bbox_region("-180,-90,180,90"),
        &pbfhogg::subset::ExtractOptions {
            strategy,
            set_bounds: true,
            ..Default::default()
        },
        host,
    )
    .map(drop)
}

fn extract_simple(
    i: &Inputs,
    out: &Path,
    _: &Path,
    host: &pbfhogg::host::Host,
) -> pbfhogg::Result<()> {
    extract(
        i,
        "base.osm.pbf",
        out,
        host,
        pbfhogg::subset::ExtractStrategy::Simple,
    )
}

fn extract_simple_two_phase(
    i: &Inputs,
    out: &Path,
    _: &Path,
    host: &pbfhogg::host::Host,
) -> pbfhogg::Result<()> {
    extract(
        i,
        "chained.osh.pbf",
        out,
        host,
        pbfhogg::subset::ExtractStrategy::Simple,
    )
}

fn extract_smart(
    i: &Inputs,
    out: &Path,
    _: &Path,
    host: &pbfhogg::host::Host,
) -> pbfhogg::Result<()> {
    extract(
        i,
        "base.osm.pbf",
        out,
        host,
        pbfhogg::subset::ExtractStrategy::Smart,
    )
}

fn bbox_region(text: &str) -> pbfhogg::subset::Region {
    text.parse::<pbfhogg::geo::Bbox>().unwrap().into()
}

/// A square around every node of the base, with a hole that holds a third of
/// them.
fn polygon_region() -> pbfhogg::subset::Region {
    pbfhogg::subset::Polygon::from_geojson(
        r#"{"type": "Polygon", "coordinates": [
            [[-1, -1], [1, -1], [1, 1], [-1, 1], [-1, -1]],
            [[0.01, 0.01], [0.02, 0.01], [0.02, 0.02], [0.01, 0.02], [0.01, 0.01]]
        ]}"#,
    )
    .unwrap()
    .into()
}

/// Nodes in the polygon, and not all 300 that its box holds.
fn assert_in_polygon(nodes: u64) {
    assert!((190..=210).contains(&nodes), "{nodes}");
}

fn extract_polygon(
    i: &Inputs,
    out: &Path,
    _: &Path,
    host: &pbfhogg::host::Host,
) -> pbfhogg::Result<()> {
    let stats = pbfhogg::subset::extract(
        &i.path("base.osm.pbf"),
        crate::common::out(out.join("out.osm.pbf")),
        &polygon_region(),
        &Default::default(),
        host,
    )?;
    assert_in_polygon(stats.nodes_in_region);
    Ok(())
}

fn multi_polygon(
    i: &Inputs,
    out: &Path,
    _: &Path,
    host: &pbfhogg::host::Host,
) -> pbfhogg::Result<()> {
    let outputs = [out.join("a.osm.pbf"), out.join("b.osm.pbf")];
    let stats = pbfhogg::subset::extract_many(
        &i.path("base.osm.pbf"),
        &[polygon_region(), bbox_region("0,0,0.015,0.015")],
        pbfhogg::OutputSet::files(
            &outputs,
            pbfhogg::Overwrite::Refuse,
            &pbfhogg::host::Diagnostics::discard(),
        )?,
        &Default::default(),
        host,
    )?;
    assert_in_polygon(stats[0].nodes_in_region);
    Ok(())
}

/// One shared multi-extract run over `input` to two overlapping boxes
/// holding part of the fixture's nodes each.
fn extract_many(
    i: &Inputs,
    input: &str,
    out: &Path,
    host: &pbfhogg::host::Host,
    strategy: pbfhogg::subset::ExtractStrategy,
    clean: bool,
) -> pbfhogg::Result<()> {
    let regions = [
        bbox_region("0,0,0.015,0.015"),
        bbox_region("0.01,0.01,0.04,0.04"),
    ];
    let outputs = [out.join("a.osm.pbf"), out.join("b.osm.pbf")];
    pbfhogg::subset::extract_many(
        &i.path(input),
        &regions,
        pbfhogg::OutputSet::files(
            &outputs,
            pbfhogg::Overwrite::Refuse,
            &pbfhogg::host::Diagnostics::discard(),
        )?,
        &pbfhogg::subset::ExtractManyOptions {
            strategy,
            set_bounds: true,
            clean: pbfhogg::CleanAttrs {
                version: clean,
                ..Default::default()
            },
            ..Default::default()
        },
        host,
    )
    .map(drop)
}

fn multi_simple(
    i: &Inputs,
    out: &Path,
    _: &Path,
    host: &pbfhogg::host::Host,
) -> pbfhogg::Result<()> {
    extract_many(
        i,
        "base.osm.pbf",
        out,
        host,
        pbfhogg::subset::ExtractStrategy::Simple,
        false,
    )
}

fn multi_simple_cleaned(
    i: &Inputs,
    out: &Path,
    _: &Path,
    host: &pbfhogg::host::Host,
) -> pbfhogg::Result<()> {
    extract_many(
        i,
        "base.osm.pbf",
        out,
        host,
        pbfhogg::subset::ExtractStrategy::Simple,
        true,
    )
}

fn multi_simple_overlapping(
    i: &Inputs,
    out: &Path,
    _: &Path,
    host: &pbfhogg::host::Host,
) -> pbfhogg::Result<()> {
    extract_many(
        i,
        "history.osh.pbf",
        out,
        host,
        pbfhogg::subset::ExtractStrategy::Simple,
        false,
    )
}

fn multi_simple_two_phase(
    i: &Inputs,
    out: &Path,
    _: &Path,
    host: &pbfhogg::host::Host,
) -> pbfhogg::Result<()> {
    extract_many(
        i,
        "chained.osh.pbf",
        out,
        host,
        pbfhogg::subset::ExtractStrategy::Simple,
        false,
    )
}

fn multi_complete(
    i: &Inputs,
    out: &Path,
    _: &Path,
    host: &pbfhogg::host::Host,
) -> pbfhogg::Result<()> {
    extract_many(
        i,
        "base.osm.pbf",
        out,
        host,
        pbfhogg::subset::ExtractStrategy::CompleteWays,
        false,
    )
}

fn multi_smart(
    i: &Inputs,
    out: &Path,
    _: &Path,
    host: &pbfhogg::host::Host,
) -> pbfhogg::Result<()> {
    extract_many(
        i,
        "base.osm.pbf",
        out,
        host,
        pbfhogg::subset::ExtractStrategy::Smart,
        false,
    )
}

fn ids(texts: &[&str]) -> pbfhogg::subset::ElementIds {
    texts
        .iter()
        .map(|text| text.parse::<pbfhogg::ElementId>().unwrap())
        .collect()
}

fn getid(i: &Inputs, out: &Path, _: &Path, host: &pbfhogg::host::Host) -> pbfhogg::Result<()> {
    pbfhogg::subset::select_by_id(
        &i.path("base.osm.pbf"),
        crate::common::out(out.join("out.osm.pbf")),
        &ids(&["n1", "w1", "r1"]),
        &Default::default(),
        host,
    )
    .map(drop)
}

fn removeid(i: &Inputs, out: &Path, _: &Path, host: &pbfhogg::host::Host) -> pbfhogg::Result<()> {
    pbfhogg::subset::remove_by_id(
        &i.path("base.osm.pbf"),
        crate::common::out(out.join("out.osm.pbf")),
        &ids(&["n1", "w1", "r1"]),
        &Default::default(),
        host,
    )
    .map(drop)
}

fn read_ids_from_pbf(
    i: &Inputs,
    _: &Path,
    _: &Path,
    host: &pbfhogg::host::Host,
) -> pbfhogg::Result<()> {
    pbfhogg::subset::read_ids_from_pbf(&i.path("base.osm.pbf"), false, host).map(drop)
}

fn ids_from_pbf(i: &Inputs, _: &Path, _: &Path, host: &pbfhogg::host::Host) -> pbfhogg::Result<()> {
    let found = pbfhogg::subset::ElementIds::from_pbf(&i.path("raw.osm.pbf"), host)?;
    assert_eq!(found.len(), 340);
    Ok(())
}

fn getparents(i: &Inputs, out: &Path, _: &Path, host: &pbfhogg::host::Host) -> pbfhogg::Result<()> {
    pbfhogg::subset::select_parents(
        &i.path("base.osm.pbf"),
        crate::common::out(out.join("out.osm.pbf")),
        &ids(&["n1", "w1"]),
        &pbfhogg::subset::SelectParentsOptions {
            add_self: true,
            ..Default::default()
        },
        host,
    )
    .map(drop)
}

fn inspect_with(i: &Inputs, host: &pbfhogg::host::Host, extended: bool) -> pbfhogg::Result<()> {
    pbfhogg::inspect::inspect_report(
        &i.path("base.osm.pbf"),
        &pbfhogg::inspect::InspectRequest {
            blocks: Some(pbfhogg::inspect::BlockDetail::All),
            id_ranges: true,
            extended,
            ..Default::default()
        },
        host,
    )
    .map(drop)
}

fn inspect_indexed(
    i: &Inputs,
    _: &Path,
    _: &Path,
    host: &pbfhogg::host::Host,
) -> pbfhogg::Result<()> {
    inspect_with(i, host, false)
}

fn inspect_extended(
    i: &Inputs,
    _: &Path,
    _: &Path,
    host: &pbfhogg::host::Host,
) -> pbfhogg::Result<()> {
    inspect_with(i, host, true)
}

fn inspect_get(i: &Inputs, _: &Path, _: &Path, host: &pbfhogg::host::Host) -> pbfhogg::Result<()> {
    let key = pbfhogg::inspect::InspectGetKey::parse("elements.total").expect("a key");
    let input = i.path("base.osm.pbf");
    pbfhogg::inspect::inspect_get(&input, key, &Default::default(), host).map(drop)
}

fn summarize(i: &Inputs, _: &Path, _: &Path, host: &pbfhogg::host::Host) -> pbfhogg::Result<()> {
    let input = i.path("base.osm.pbf");
    pbfhogg::inspect::summarize(&input, &Default::default(), host).map(drop)
}

fn summarize_blob_indexes(
    i: &Inputs,
    _: &Path,
    _: &Path,
    host: &pbfhogg::host::Host,
) -> pbfhogg::Result<()> {
    let input = i.path("base.osm.pbf");
    pbfhogg::inspect::summarize_blob_indexes(&input, &Default::default(), host).map(drop)
}

fn inspect_header(
    i: &Inputs,
    _: &Path,
    _: &Path,
    host: &pbfhogg::host::Host,
) -> pbfhogg::Result<()> {
    pbfhogg::inspect::inspect_header(&i.path("base.osm.pbf"), false, host).map(drop)
}

fn measure_node_coordinates(
    i: &Inputs,
    _: &Path,
    _: &Path,
    host: &pbfhogg::host::Host,
) -> pbfhogg::Result<()> {
    pbfhogg::inspect::measure_node_coordinates(
        &i.path("base.osm.pbf"),
        &pbfhogg::inspect::MeasureNodeCoordinatesOptions {
            parallelism: pbfhogg::Parallelism::from_jobs(2),
            ..Default::default()
        },
        host,
    )
    .map(drop)
}

fn find_element(i: &Inputs, _: &Path, _: &Path, host: &pbfhogg::host::Host) -> pbfhogg::Result<()> {
    pbfhogg::inspect::find_element(
        &i.path("base.osm.pbf"),
        pbfhogg::ElementId {
            kind: pbfhogg::ElementKind::Way,
            id: 20,
        },
        &Default::default(),
        host,
    )
    .map(drop)
}

fn probe_blob_indexes(
    i: &Inputs,
    _: &Path,
    _: &Path,
    host: &pbfhogg::host::Host,
) -> pbfhogg::Result<()> {
    pbfhogg::probe_blob_indexes(&i.path("base.osm.pbf"), &Default::default(), host).map(drop)
}

fn renumber(i: &Inputs, out: &Path, _: &Path, host: &pbfhogg::host::Host) -> pbfhogg::Result<()> {
    pbfhogg::transform::renumber(
        &i.path("base.osm.pbf"),
        crate::common::out(out.join("out.osm.pbf")),
        &Default::default(),
        host,
    )
    .map(drop)
}

fn repack(i: &Inputs, out: &Path, _: &Path, host: &pbfhogg::host::Host) -> pbfhogg::Result<()> {
    pbfhogg::transform::repack(
        &i.path("base.osm.pbf"),
        crate::common::out(out.join("out.osm.pbf")),
        &pbfhogg::transform::RepackOptions {
            elements_per_blob: std::num::NonZeroUsize::new(50).unwrap(),
            ..Default::default()
        },
        host,
    )
    .map(drop)
}

fn tags_count(i: &Inputs, _: &Path, _: &Path, host: &pbfhogg::host::Host) -> pbfhogg::Result<()> {
    pbfhogg::inspect::count_tags(
        &i.path("base.osm.pbf"),
        &pbfhogg::inspect::CountTagsOptions {
            parallelism: pbfhogg::Parallelism::from_jobs(2),
            ..Default::default()
        },
        host,
    )
    .map(drop)
}

fn tags_filter(
    i: &Inputs,
    out: &Path,
    host: &pbfhogg::host::Host,
    options: &pbfhogg::subset::FilterByTagsOptions,
) -> pbfhogg::Result<()> {
    pbfhogg::subset::filter_by_tags(
        &i.path("base.osm.pbf"),
        crate::common::out(out.join("out.osm.pbf")),
        &["w/highway".parse().unwrap(), "n/amenity".parse().unwrap()],
        options,
        host,
    )
    .map(drop)
}

fn tags_filter_direct(
    i: &Inputs,
    out: &Path,
    _: &Path,
    host: &pbfhogg::host::Host,
) -> pbfhogg::Result<()> {
    let options = pbfhogg::subset::FilterByTagsOptions {
        references: pbfhogg::subset::References::Omit,
        ..Default::default()
    };
    tags_filter(i, out, host, &options)
}

fn tags_filter_referenced(
    i: &Inputs,
    out: &Path,
    _: &Path,
    host: &pbfhogg::host::Host,
) -> pbfhogg::Result<()> {
    let options = pbfhogg::subset::FilterByTagsOptions {
        parallelism: pbfhogg::Parallelism::from_jobs(2),
        ..Default::default()
    };
    tags_filter(i, out, host, &options)
}

fn filter_osc(
    i: &Inputs,
    out: &Path,
    host: &pbfhogg::host::Host,
    jobs: usize,
) -> pbfhogg::Result<()> {
    pbfhogg::changes::filter_changes(
        &i.path("change.osc"),
        crate::common::out(out.join("out.osc")),
        &["n/amenity".parse().unwrap()],
        &pbfhogg::changes::FilterChangesOptions {
            parallelism: pbfhogg::Parallelism::from_jobs(jobs),
        },
        host,
    )
    .map(drop)
}

fn tags_filter_osc(
    i: &Inputs,
    out: &Path,
    _: &Path,
    host: &pbfhogg::host::Host,
) -> pbfhogg::Result<()> {
    filter_osc(i, out, host, 2)
}

fn tags_filter_osc_one_worker(
    i: &Inputs,
    out: &Path,
    _: &Path,
    host: &pbfhogg::host::Host,
) -> pbfhogg::Result<()> {
    filter_osc(i, out, host, 1)
}

fn time_filter(
    i: &Inputs,
    out: &Path,
    _: &Path,
    host: &pbfhogg::host::Host,
) -> pbfhogg::Result<()> {
    pbfhogg::subset::snapshot_at(
        &i.path("meta.osm.pbf"),
        crate::common::out(out.join("out.osm.pbf")),
        i64::MAX,
        &Default::default(),
        host,
    )
    .map(drop)
}

fn time_filter_history(
    i: &Inputs,
    out: &Path,
    _: &Path,
    host: &pbfhogg::host::Host,
) -> pbfhogg::Result<()> {
    pbfhogg::subset::snapshot_at(
        &i.path("history.osh.pbf"),
        crate::common::out(out.join("out.osm.pbf")),
        HISTORY_CUTOFF,
        &Default::default(),
        host,
    )
    .map(drop)
}

/// An operation of the library, by its public path, and the scenarios that run
/// it.
struct Swept {
    operation: &'static str,
    scenarios: Vec<Scenario>,
    left_out: &'static str,
}

struct Scenario {
    mode: &'static str,
    run: Command,
    /// Runs under a heavy descriptor ticket of its own (an external join).
    heavy: bool,
    /// What a run that completes emits because of its mode: a marker or a
    /// counter by its name, or a counter with its value as `name=value`. After
    /// a `!`, what it does not emit.
    shows: &'static [&'static str],
}

fn light(mode: &'static str, run: Command, shows: &'static [&'static str]) -> Scenario {
    Scenario {
        mode,
        run,
        heavy: false,
        shows,
    }
}

fn heavy(mode: &'static str, run: Command, shows: &'static [&'static str]) -> Scenario {
    Scenario {
        heavy: true,
        ..light(mode, run, shows)
    }
}

#[test]
fn every_scenario_has_a_mode_of_its_own_and_every_operation_says_what_is_left_out() {
    let swept = swept();
    assert!(!swept.is_empty(), "no operation is swept");
    for entry in swept {
        assert!(
            !entry.left_out.trim().is_empty(),
            "{}: say what its scenarios leave out",
            entry.operation
        );
        let modes: std::collections::BTreeSet<_> = entry
            .scenarios
            .iter()
            .map(|scenario| scenario.mode)
            .collect();
        assert_eq!(
            modes.len(),
            entry.scenarios.len(),
            "{}: duplicate mode",
            entry.operation
        );
        assert!(modes.iter().all(|mode| !mode.trim().is_empty()));
    }
}

/// Declares what is swept, `swept`, and gives each operation its own sweep
/// tests, so a test's time is one operation's scenarios, not all of them,
/// under the fixed per-test watchdog. A `heavy` scenario takes a descriptor
/// ticket of its own.
macro_rules! sweeps {
    ($(
        $group:ident = $module:path {
            $($operation:ident: $left_out:literal => [
                $($weight:ident $mode:literal => $run:ident
                    $(shows [$($shown:literal),+ $(,)?])?),* $(,)?
            ];)*
        }
    )*) => {
        fn swept() -> Vec<Swept> {
            vec![$($(Swept {
                operation: concat!(stringify!($module), "::", stringify!($operation)),
                scenarios: vec![$($weight($mode, $run, &[$($($shown),+)?])),*],
                left_out: $left_out,
            }),*),*]
        }

        $(mod $group {
            $(mod $operation {
                const OPERATION: &str =
                    concat!(stringify!($module), "::", stringify!($operation));

                #[test]
                fn a_tripped_token_stops_it_before_it_starts() {
                    super::super::sweep_before_start(module_path!(), OPERATION);
                }

                #[test]
                fn a_run_left_alone_completes_and_shows_its_mode() {
                    super::super::sweep_shown(module_path!(), OPERATION);
                }

                #[cfg(pbfhogg_test_hooks)]
                #[test]
                fn a_token_tripped_at_sampled_ordinals_cancels_or_follows_a_decision() {
                    super::super::sweep_sampled_ordinals(module_path!(), OPERATION);
                }

                #[cfg(pbfhogg_test_hooks)]
                #[test]
                fn the_census_is_empty_at_observed_checkpoints() {
                    super::super::sweep_census(module_path!(), OPERATION);
                }

                #[cfg(pbfhogg_test_hooks)]
                #[test]
                fn a_refused_thread_spawn_ends_the_run_with_an_io_error() {
                    super::super::sweep_spawn_refusals(module_path!(), OPERATION);
                }
            })*
        })*
    };
}

sweeps! {
    changes = pbfhogg::changes {
        apply_changes: "LocationsOnWays and nondefault merge/write options." => [
            light "default PBF base plus XML OSC" => apply_changes,
            light "one worker" => apply_changes_one_worker
                shows ["merge_worker_count=1"],
        ];
        merge_changes: "One input, plain output and gzipped input." => [
            light "two jobs, two XML inputs, forced spill with test-hooks" => merge_changes
                shows ["merge_changes_worker_count=2"],
            light "one worker, without scratch" => merge_changes_one_worker
                shows ["merge_changes_worker_count=1"],
        ];
        simplify_changes: "One input, gzipped input and version regressions." => [
            light "two jobs, gzipped output" => simplify_gzip
                shows ["merge_changes_worker_count=2"],
            light "two jobs, plain output" => simplify_plain
                shows ["merge_changes_worker_count=2"],
            light "one worker" => simplify_one_worker
                shows ["merge_changes_worker_count=1"],
        ];
        filter_changes: "Gzipped input and output." => [
            light "XML OSC input, two jobs" => tags_filter_osc
                shows ["tagsfilter_worker_count=2"],
            light "one worker" => tags_filter_osc_one_worker
                shows ["tagsfilter_worker_count=1"],
        ];
        diff: "Suppressed common, verbose and locations." => [
            light "two jobs, include common, all types" => diff_parallel,
            light "two jobs, relations only" => diff_relations
                shows ["DIFF_PHASE_REL_START", "!DIFF_PHASE_NODE_START", "!DIFF_PHASE_WAY_START"],
            light "one worker" => diff_one_worker,
            light "an old file without indexdata" => diff_unindexed
                shows ["diff_sequential_fallback=1"],
        ];
        diff_stats: "A type filter and locations." => [
            light "two jobs, all types" => diff_stats,
            light "one worker" => diff_stats_one_worker,
            light "an old file without indexdata" => diff_stats_unindexed
                shows ["diff_sequential_fallback=1"],
        ];
        derive_changes: "Plain output and nondefault options." => [
            light "XML gzip changes, two jobs, default flags" => derive_changes,
            light "one worker" => derive_changes_one_worker,
            light "an old file without indexdata" => derive_changes_unindexed
                shows ["derive_changes_sequential_fallback=1"],
        ];
    }
    subset = pbfhogg::subset {
        extract: "Cleaning and input without indexdata." => [
            light "bbox, simple strategy" => extract_simple
                shows ["SIMPLE_NODE_FUSED_START"],
            light "bbox, simple strategy, classify and write passes, IDs shared from blob to blob" => extract_simple_two_phase
                shows [
                    "SIMPLE_NODE_CLASSIFY_START", "SIMPLE_NODE_WRITE_START",
                    "SIMPLE_WAY_CLASSIFY_START", "SIMPLE_WAY_WRITE_START",
                    "SIMPLE_REL_CLASSIFY_START", "SIMPLE_REL_WRITE_START",
                    "!SIMPLE_NODE_FUSED_START", "!SIMPLE_WAY_FUSED_START", "!SIMPLE_REL_FUSED_START",
                ],
            light "bbox, smart strategy" => extract_smart
                shows ["SMART_PASS2_START"],
            light "polygon with a hole, complete ways" => extract_polygon
                shows ["COMPLETE_PASS2_START"],
        ];
        extract_many: "Unsorted input." => [
            light "simple, fused per kind" => multi_simple
                shows ["MULTI_NODE_FUSED_START", "extract_passthrough_verified_blobs=3"],
            light "cleaned simple, fused per kind" => multi_simple_cleaned
                shows ["MULTI_NODE_FUSED_START", "extract_passthrough_verified_blobs=0"],
            light "simple, fused, blobs that share IDs read together" => multi_simple_overlapping
                shows ["MULTI_NODE_FUSED_START", "MULTI_WAY_FUSED_START", "extract_passthrough_demoted_blobs=6"],
            light "simple, classify and write passes, IDs shared from blob to blob" => multi_simple_two_phase
                shows [
                    "MULTI_NODE_CLASSIFY_START", "MULTI_NODE_WRITE_START",
                    "MULTI_WAY_CLASSIFY_START", "MULTI_WAY_WRITE_START",
                    "MULTI_REL_CLASSIFY_START", "MULTI_REL_WRITE_START",
                    "!MULTI_NODE_FUSED_START", "!MULTI_WAY_FUSED_START", "!MULTI_REL_FUSED_START",
                ],
            light "complete ways" => multi_complete
                shows ["MULTI_DEP_EXTRACT_START", "!MULTI_DEP_EXTRA_WAY_SWEEP_START"],
            light "smart" => multi_smart
                shows ["MULTI_DEP_EXTRA_WAY_SWEEP_START"],
            light "polygon with a hole beside a bbox, complete ways" => multi_polygon
                shows ["MULTI_DEP_EXTRACT_START", "!MULTI_DEP_EXTRA_WAY_SWEEP_START"],
        ];
        select_by_id: "Reference completion and found-ID reporting." => [
            light "exact IDs, no reference completion" => getid,
        ];
        remove_by_id: "Nondefault write options." => [
            light "exact IDs" => removeid,
        ];
        read_ids_from_pbf: "Input without indexdata." => [
            light "every kind" => read_ids_from_pbf,
        ];
        select_parents: "Parents without the queried objects." => [
            light "node and way IDs, add self" => getparents,
        ];
        filter_by_tags: "Inversion, tag removal and distrusted indexes." => [
            light "direct matches only" => tags_filter_direct
                shows ["TAGSFILTER_SCAN_START"],
            light "add referenced, two jobs" => tags_filter_referenced
                shows ["TAGSFILTER_CLOSURE_START", "tagsfilter_worker_count=2"],
        ];
        snapshot_at: "Snapshot cutoffs that drop elements and nondefault write options." => [
            light "snapshot path, cutoff after every timestamp" => time_filter
                shows ["TIMEFILTER_SNAPSHOT_START"],
            light "history path, cutoff dropping versions across blob seams" => time_filter_history
                shows ["TIMEFILTER_HISTORY_START"],
        ];
    }
    element_ids = pbfhogg::subset::ElementIds {
        from_pbf: "Input with indexdata, which the hidden function it calls is swept with." => [
            light "input without indexdata" => ids_from_pbf,
        ];
    }
    transform = pbfhogg::transform {
        concatenate: "No kind at all, and nondefault write options." => [
            light "two inputs, blobs copied" => concatenate_copies
                shows ["cat_blobs_passthrough=9"],
            light "nodes and ways only" => concatenate_two_kinds
                shows ["cat_blobs_passthrough=4"],
            light "versions cleaned" => concatenate_cleaned
                shows ["CAT_FILTERED_START"],
            light "input without indexdata, blobs copied" => concatenate_unindexed,
            light "ways only of input without indexdata" => concatenate_unindexed_kind,
            light "metadata in several parts repaired" => concatenate_repaired,
        ];
        merge: "Inputs that do not overlap and input without indexdata." => [
            light "two overlapping inputs" => merge,
        ];
        reindex: "Extension blobs and nondefault write options." => [
            light "input without indexdata" => reindex,
        ];
        sort: "Forced sorting, external runs and nondefault sort/write options." => [
            light "default options on sorted fixture" => sort,
        ];
        renumber: "Other start IDs and nondefault write options." => [
            light "external, IDs from one" => renumber,
        ];
        repack: "Nondefault write options." => [
            light "50 elements per blob" => repack,
        ];
        degrade: "Reencoding (unsort, strip locations, drop IDs) and the tagdata edits." => [
            light "strip indexdata, header-only passthrough" => degrade,
        ];
        add_locations_to_ways: "Auto routing, inject prepass, missing-node tolerance and dropping untagged nodes." => [
            light "sparse, keep untagged, no prepass" => altw_sparse
                shows ["ALTW_PASS2_START"],
            heavy "external, keep untagged, no prepass" => altw_external
                shows ["EXTJOIN_STAGE4_START"],
        ];
    }
    inspect = pbfhogg::inspect {
        check_ids: "Violation caps, bitmap mode and distrusted indexes." => [
            light "full duplicate sets" => check_ids,
        ];
        check_references: "Shown missing IDs and distrusted indexes." => [
            light "relation members" => check_refs,
        ];
        check_ids_and_references: "The unindexed pair's relations and duplicate rescan." => [
            light "indexed shared phases" => check_pair_indexed
                shows ["CHECKPAIR_WAYS_START"],
            light "unindexed single pass" => check_pair_unindexed
                shows ["CHECKPAIR_UNINDEXED_START"],
        ];
        check_blob_indexes: "Violation caps." => [
            light "against payloads" => check_index,
        ];
        check_way_locations: "Violation caps, agreement of locations and store budgets." => [
            light "LocationsOnWays input" => check_locations,
        ];
        digest: "Other forms and nondefault flags." => [
            light "full form, default flags" => digest,
        ];
        count_tags: "Expressions, type filters, count bounds, sort orders and forced decode." => [
            light "every key, two jobs" => tags_count,
        ];
        summarize: "Nondefault options." => [
            light "by decoding" => summarize,
        ];
        summarize_blob_indexes: "A file without indexdata." => [
            light "of the claims" => summarize_blob_indexes,
        ];
        find_element: "An element that is not there and distrusted indexes." => [
            light "one way" => find_element,
        ];
        measure_node_coordinates: "Distrusted indexes." => [
            light "two jobs" => measure_node_coordinates,
        ];
        inspect_report: "Location diagnostics, distrusted indexes and direct reads." => [
            light "indexdata scan, blocks and ID ranges" => inspect_indexed,
            light "extended full decode" => inspect_extended,
        ];
        inspect_get: "Keys that need a decode, and unindexed input." => [
            light "one value from the claims" => inspect_get,
        ];
        inspect_header: "Direct reads." => [
            light "header and size" => inspect_header,
        ];
    }
    geojson = pbfhogg::geojson {
        export: "Plain GeoJSON, type, expression, property and bbox selections, and metadata." => [
            light "GeoJSON sequence, all types, LocationsOnWays input" => export,
        ];
        locate_and_export_ways: "Plain GeoJSON, selections, metadata and missing-node tolerance." => [
            light "GeoJSON sequence" => locate_and_export_ways,
        ];
    }
    builder = pbfhogg::geocode_index::builder {
        build_geocode_index: "Unindexed fixtures and nondefault build policies." => [
            light "indexed fixture, allow unindexed, default policies" => geocode,
        ];
    }
    root = pbfhogg {
        probe_blob_indexes: "Extension blobs before the first data blob, and direct reads." => [
            light "indexed file" => probe_blob_indexes,
        ];
    }
}

/// Run `each` over the scenarios of `operation`, named `operation: mode`. Light
/// scenarios share one set of inputs; a heavy one takes a ticket of its
/// own and is skipped (environmentally) when not admitted. Collects every
/// failure and fails the test once with all of them.
fn sweep(test: &str, operation: &str, mut each: impl FnMut(&str, Command, &Inputs) -> Vec<String>) {
    let light = Inputs::new();
    let mut failures = Vec::new();
    let entry = swept()
        .into_iter()
        .find(|entry| entry.operation == operation)
        .expect("the operation of the test is swept");
    for scenario in entry.scenarios {
        let name = format!("{operation}: {}", scenario.mode);
        if scenario.heavy {
            // The heavy inputs end with the scenario, inside its ticket.
            let found = crate::common::with_heavy_ticket(1, test, |ticket| {
                each(
                    &name,
                    scenario.run,
                    &Inputs::build(Some(std::sync::Arc::clone(ticket))),
                )
            });
            failures.extend(found.unwrap_or_default());
        } else {
            failures.extend(each(&name, scenario.run, &light));
        }
    }
    assert!(failures.is_empty(), "{}", failures.join("\n"));
}

fn entries(dir: &Path) -> Vec<String> {
    let mut names: Vec<String> = std::fs::read_dir(dir)
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    names.sort();
    names
}

/// Run `command` once under `cancel`, in fresh output and scratch
/// directories, and check what is left: on `Cancelled`, nothing in either.
/// Returns whether the run was cancelled (it can complete when the token is
/// set to trip at a checkpoint the run never reaches).
fn run_once(
    name: &str,
    command: Command,
    inputs: &Inputs,
    cancel: pbfhogg::host::Invocation,
) -> Result<bool, String> {
    let out = crate::common::test_scratch();
    let scratch = crate::common::test_scratch();
    #[cfg(pbfhogg_test_hooks)]
    let token = cancel.clone();
    let host = host_with(cancel, inputs);
    let result = command(inputs, out.path(), scratch.path(), &host);
    drop(host);
    // Every command, whatever its outcome, leaves its invocation with no
    // call guard, no permit and nothing in its census once it has returned
    // and everything it handed out is gone.
    #[cfg(pbfhogg_test_hooks)]
    {
        let rest = token.capabilities();
        if rest != pbfhogg::host::Capabilities::default() {
            return Err(format!("{name}: capabilities left at rest: {rest:?}"));
        }
    }
    match result {
        Ok(()) => Ok(false),
        Err(e) if e.is_cancelled() => {
            if !entries(out.path()).is_empty() {
                return Err(format!(
                    "{name}: a cancelled run left {:?} in the output directory",
                    entries(out.path())
                ));
            }
            if !entries(scratch.path()).is_empty() {
                return Err(format!(
                    "{name}: a cancelled run left {:?} in the scratch parent",
                    entries(scratch.path())
                ));
            }
            Ok(true)
        }
        Err(e) => Err(format!(
            "{name}: expected Cancelled, got {:?}: {}",
            e.kind(),
            e.report()
        )),
    }
}

/// A token tripped before the call stops every scenario of `operation`.
fn sweep_before_start(test: &str, operation: &str) {
    sweep(test, operation, |name, command, inputs| {
        let cancel = pbfhogg::host::Invocation::new();
        cancel.cancel();
        match run_once(name, command, inputs, cancel) {
            Ok(true) => Vec::new(),
            Ok(false) => vec![format!("{name}: completed under a tripped token")],
            Err(e) => vec![e],
        }
    });
}

/// What a run emits.
#[derive(Default)]
struct Emitted(std::sync::Mutex<Vec<(String, Option<i64>)>>);

impl Emitted {
    fn note(&self, name: &str, value: Option<i64>) {
        self.0.lock().unwrap().push((name.to_owned(), value));
    }

    /// Whether `shown` was emitted: `name`, or `name=value` for a counter; for
    /// `!name`, whether it was not.
    fn shows(&self, shown: &str) -> bool {
        if let Some(absent) = shown.strip_prefix('!') {
            return !self.shows(absent);
        }
        let (name, value) = match shown.split_once('=') {
            Some((name, value)) => (name, Some(value.parse::<i64>().expect("a counter's value"))),
            None => (shown, None),
        };
        self.0
            .lock()
            .unwrap()
            .iter()
            .any(|(n, v)| n == name && (value.is_none() || *v == value))
    }
}

impl pbfhogg::debug::InstrumentSink for Emitted {
    fn marker(&self, name: &str) {
        self.note(name, None);
    }
    fn counter(&self, name: &str, value: i64) {
        self.note(name, Some(value));
    }
}

/// Every scenario of `operation` completes when nothing trips its token, and
/// emits what it says tells its mode.
fn sweep_shown(test: &str, operation: &str) {
    let shown: std::collections::BTreeMap<String, _> = swept()
        .into_iter()
        .filter(|entry| entry.operation == operation)
        .flat_map(|entry| entry.scenarios)
        .map(|scenario| (format!("{operation}: {}", scenario.mode), scenario.shows))
        .collect();
    sweep(test, operation, |name, command, inputs| {
        let kept = std::sync::Arc::new(Emitted::default());
        let emitted = std::sync::Arc::<Emitted>::clone(&kept);
        let token = pbfhogg::host::Invocation::with_sink(emitted);
        match run_once(name, command, inputs, token) {
            Ok(false) => shown[name]
                .iter()
                .filter(|shown| !kept.shows(shown))
                .map(|shown| format!("{name}: did not show {shown}"))
                .collect(),
            Ok(true) => vec![format!("{name}: cancelled by nobody")],
            Err(e) => vec![e],
        }
    });
}

/// Trips the token at the first emission of one marker, and keeps the names of
/// all. It holds the token only until then, or until [`Tripped`] drops: the
/// invocation owns its sink.
#[cfg(pbfhogg_test_hooks)]
struct TripAt {
    marker: Option<&'static str>,
    token: std::sync::Mutex<Option<pbfhogg::host::Invocation>>,
    seen: Emitted,
}

#[cfg(pbfhogg_test_hooks)]
impl pbfhogg::debug::InstrumentSink for TripAt {
    fn marker(&self, name: &str) {
        self.seen.note(name, None);
        if self.marker == Some(name) {
            let token = self.token.lock().unwrap().take();
            if let Some(token) = token {
                token.cancel();
            }
        }
    }
    fn counter(&self, _: &str, _: i64) {}
}

/// Clears the token a [`TripAt`] still holds.
#[cfg(pbfhogg_test_hooks)]
struct Tripped(std::sync::Arc<TripAt>);

#[cfg(pbfhogg_test_hooks)]
impl Drop for Tripped {
    fn drop(&mut self) {
        self.0.token.lock().unwrap().take();
    }
}

/// Simplifying keeps all its changes in memory between reading and writing, in
/// stages with a checkpoint after each. A token tripped in one of them stops the
/// run before the next: after the first rendered batch, on either side of the
/// sort, after the first section is encoded, and while the output is written,
/// which for gzip is after everything is encoded. The sort itself has no
/// checkpoint, nor do the jobs that render and encode.
#[cfg(pbfhogg_test_hooks)]
#[test]
fn simplify_stops_in_the_stage_the_token_is_tripped_in() {
    use std::sync::atomic::Ordering::SeqCst;

    enum At {
        Marker(&'static str),
        Member,
        Group,
    }
    let run = |command: Command, inputs: &Inputs, at: Option<&At>| {
        let sink = std::sync::Arc::new(TripAt {
            marker: match at {
                Some(At::Marker(name)) => Some(name),
                _ => None,
            },
            token: std::sync::Mutex::default(),
            seen: Emitted::default(),
        });
        let handed = std::sync::Arc::<TripAt>::clone(&sink);
        let token = pbfhogg::host::Invocation::with_sink(handed);
        *sink.token.lock().unwrap() = Some(token.clone());
        let tripped = Tripped(sink);
        let faults = token.faults();
        faults
            .simplify_cancel_at_member
            .store(matches!(at, Some(At::Member)), SeqCst);
        faults
            .simplify_cancel_at_group
            .store(matches!(at, Some(At::Group)), SeqCst);
        let cancelled = run_once("simplify", command, inputs, token.clone()).unwrap();
        assert!(token.instrumented(), "the sink failed");
        assert!(!faults.simplify_cancel_at_member.load(SeqCst));
        assert!(!faults.simplify_cancel_at_group.load(SeqCst));
        (cancelled, tripped)
    };

    let inputs = Inputs::new();
    let out = crate::common::test_scratch();
    let host = crate::common::test_host();
    simplify_plain(&inputs, out.path(), out.path(), &host).expect("simplify");
    let xml = std::fs::read_to_string(out.path().join("simplified.osc")).expect("read");
    for section in ["<create>", "<modify>", "<delete>"] {
        assert_eq!(xml.matches(section).count(), 1, "{section}: {xml}");
    }

    // Where the token is tripped, and the first marker the run no longer gets
    // to.
    let stages = [
        (
            At::Marker("MERGECHANGES_PARALLEL_PARSE_START"),
            "MERGECHANGES_PARALLEL_PARSE_END",
        ),
        (At::Member, "MERGECHANGES_PARALLEL_PARSE_END"),
        (
            At::Marker("MERGECHANGES_PARALLEL_PARSE_END"),
            "MERGECHANGES_SIMPLIFY_START",
        ),
        (
            At::Marker("MERGECHANGES_SIMPLIFY_START"),
            "MERGECHANGES_PARALLEL_EMIT_START",
        ),
        (
            At::Marker("MERGECHANGES_SIMPLIFY_END"),
            "MERGECHANGES_PARALLEL_EMIT_START",
        ),
        (
            At::Marker("MERGECHANGES_PARALLEL_EMIT_START"),
            "MERGECHANGES_PARALLEL_EMIT_END",
        ),
        (At::Group, "MERGECHANGES_PARALLEL_EMIT_END"),
        (
            At::Marker("MERGECHANGES_PARALLEL_EMIT_END"),
            "MERGECHANGES_DRAIN_END",
        ),
        (
            At::Marker("MERGECHANGES_DRAIN_START"),
            "MERGECHANGES_DRAIN_END",
        ),
    ];
    for (name, command) in [
        ("gzip", simplify_gzip as Command),
        ("plain", simplify_plain as Command),
    ] {
        let (cancelled, whole) = run(command, &inputs, None);
        assert!(!cancelled, "{name}");
        for (at, never) in &stages {
            assert!(whole.0.seen.shows(never), "{name}: {never} is gone");
            let what = match at {
                At::Marker(marker) => *marker,
                At::Member => "the first rendered batch",
                At::Group => "the first section",
            };
            let (cancelled, tripped) = run(command, &inputs, Some(at));
            assert!(cancelled, "{name}, {what}: completed");
            if let At::Marker(marker) = at {
                assert!(tripped.0.seen.shows(marker), "{name}: {marker} is gone");
            }
            assert!(
                !tripped.0.seen.shows(never),
                "{name}, {what}: the run went on to {never}"
            );
        }
    }
}

/// The result of targeting one ordinal of a fixture's counting run.
/// A missing callback is a coverage failure, not a successful cancellation.
#[cfg(pbfhogg_test_hooks)]
#[derive(Debug)]
enum CheckpointRun {
    Unreached { observed: u64 },
    Cancelled,
    CompletedAfterDecision { authorized: u64 },
}

#[cfg(pbfhogg_test_hooks)]
fn run_at_checkpoint(
    name: &str,
    command: Command,
    inputs: &Inputs,
    k: u64,
) -> Result<CheckpointRun, String> {
    let token = pbfhogg::host::Invocation::new();
    let outcome = std::sync::Arc::new(std::sync::Mutex::new(None));
    let seen = std::sync::Arc::clone(&outcome);
    token.on_check(move |ordinal, token| {
        if ordinal == k {
            *seen.lock().unwrap() = Some(token.cancel());
        }
    });
    let cancelled = run_once(name, command, inputs, token.clone())?;
    let fired = *outcome.lock().unwrap();
    match (fired, cancelled) {
        (None, _) => Ok(CheckpointRun::Unreached {
            observed: token.checks_passed(),
        }),
        (Some(_), true) => Ok(CheckpointRun::Cancelled),
        (Some(pbfhogg::CancelOutcome::AfterDecision { authorized }), false) => {
            // Success is allowed only with evidence that publication had
            // already been authorized when this callback tripped the token.
            Ok(CheckpointRun::CompletedAfterDecision { authorized })
        }
        (Some(outcome), false) => Err(format!(
            "{name}: checkpoint {k} fired but the run completed after {outcome:?}"
        )),
    }
}

/// A strict per-scenario replay budget, independent of checkpoint count.
#[cfg(pbfhogg_test_hooks)]
fn checkpoint_sample(count: u64) -> Vec<u64> {
    if count <= 64 {
        (1..=count).collect()
    } else {
        (0..64_u64)
            .map(|n| 1 + (count - 1) / 63 * n + (count - 1) % 63 * n / 63)
            .collect()
    }
}

#[cfg(pbfhogg_test_hooks)]
#[test]
fn checkpoint_sampling_has_a_strict_budget_and_includes_endpoints() {
    for count in [0, 1, 63, 64, 65, 127, 128, 1000, u64::MAX] {
        let sample = checkpoint_sample(count);
        assert_eq!(
            sample.len(),
            usize::try_from(count.min(64)).expect("bounded length")
        );
        assert!(sample.windows(2).all(|pair| pair[0] < pair[1]));
        if count > 0 {
            assert_eq!(sample.first(), Some(&1));
            assert_eq!(sample.last(), Some(&count));
        }
    }
}

/// Sample fixture checkpoint ordinals for every scenario of `operation`. Each
/// reached target must cancel or report an already decided publication.
#[cfg(pbfhogg_test_hooks)]
fn sweep_sampled_ordinals(test: &str, operation: &str) {
    sweep(test, operation, |name, command, inputs| {
        let mut failures = Vec::new();
        let counter = pbfhogg::host::Invocation::new();
        counter.on_check(|_, _| {});
        match run_once(name, command, inputs, counter.clone()) {
            Ok(false) => {}
            Ok(true) => return vec![format!("{name}: counting run unexpectedly cancelled")],
            Err(e) => return vec![e],
        }
        let count = counter.checks_passed();
        if count == 0 {
            return vec![format!("{name}: passed no checkpoint")];
        }
        let mut cancelled = 0_u64;
        // Exhaust at most 64 ordinals; otherwise sample exactly 64 evenly
        // spaced targets including first and last. Callback ordinals are not
        // source-site coverage and parallel scheduling can change reachability.
        for k in checkpoint_sample(count) {
            match run_at_checkpoint(name, command, inputs, k) {
                Ok(CheckpointRun::Cancelled) => cancelled += 1,
                Ok(CheckpointRun::CompletedAfterDecision { authorized }) => {
                    assert!(authorized > 0, "publication ordinals start at one");
                }
                Ok(CheckpointRun::Unreached { observed }) => failures.push(format!(
                    "{name}: target checkpoint {k} of {count} was not reached; observed {observed}"
                )),
                Err(e) => failures.push(format!("{e} (target checkpoint {k} of {count})")),
            }
        }
        if cancelled == 0 {
            failures.push(format!("{name}: no tripped checkpoint cancelled the run"));
        }
        failures
    });
}

/// At observed checkpoints of every scenario of `operation`, the census of
/// issued outputs, writers, readers and buffers is empty. This cannot rule
/// out a value issued and retired entirely between two observations.
#[cfg(pbfhogg_test_hooks)]
fn sweep_census(test: &str, operation: &str) {
    use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
    sweep(test, operation, |name, command, inputs| {
        let mut failures = Vec::new();
        let token = pbfhogg::host::Invocation::new();
        let issued = std::sync::Arc::new(AtomicU64::new(0));
        let seen = std::sync::Arc::clone(&issued);
        let observations = std::sync::Arc::new(AtomicU64::new(0));
        let observed = std::sync::Arc::clone(&observations);
        token.on_check(move |_, token| {
            observed.fetch_add(1, Relaxed);
            let c = token.capabilities();
            seen.fetch_max(c.session + c.writer + c.output + c.buffer, Relaxed);
        });
        match run_once(name, command, inputs, token) {
            Ok(false) => {}
            Ok(true) => failures.push(format!("{name}: census run unexpectedly cancelled")),
            Err(e) => failures.push(e),
        }
        if observations.load(Relaxed) == 0 {
            failures.push(format!("{name}: census callback observed no checkpoints"));
        }
        if issued.load(Relaxed) != 0 {
            failures.push(format!("{name}: issued a value of its own to the census"));
        }
        failures
    });
}

/// Refuse sampled scoped thread spawns of every scenario of `operation`, one
/// per run (`FaultPlan::scoped_spawn_refuse_at`), as the OS refusing the
/// thread would. Each run that reaches its refusal must end - a run left
/// with a born thread parked on a peer the refusal kept from existing hangs
/// here, and the watchdog reports it - with the refusal as a typed I/O
/// error, never a panic, publishing nothing and leaving no scratch and no
/// capability behind. Ordinals count every scope of the invocation, and
/// concurrent scopes share the count, so one ordinal can name a different
/// logical thread from run to run; a target the run did not reach is
/// tolerated for that reason, but every scenario that spawns must refuse.
#[cfg(pbfhogg_test_hooks)]
fn sweep_spawn_refusals(test: &str, operation: &str) {
    use std::sync::atomic::Ordering::SeqCst;
    sweep(test, operation, |name, command, inputs| {
        let counter = pbfhogg::host::Invocation::new();
        match run_once(name, command, inputs, counter.clone()) {
            Ok(false) => {}
            Ok(true) => return vec![format!("{name}: counting run unexpectedly cancelled")],
            Err(e) => return vec![e],
        }
        let spawns = counter.faults().scoped_spawns.load(SeqCst) as u64;
        let mut failures = Vec::new();
        let mut refused = 0_u64;
        for k in checkpoint_sample(spawns) {
            let token = pbfhogg::host::Invocation::new();
            token
                .faults()
                .scoped_spawn_refuse_at
                .store(usize::try_from(k - 1).unwrap(), SeqCst);
            match run_refused(name, command, inputs, &token) {
                Ok(true) => refused += 1,
                Ok(false) => {}
                Err(e) => failures.push(format!("{e} (refused spawn {k} of {spawns})")),
            }
        }
        if spawns > 0 && refused == 0 {
            failures.push(format!("{name}: no refused spawn was reached"));
        }
        failures
    });
}

/// One run of `command` under `token`, whose fault plan arms a scoped spawn
/// refusal. `Ok(true)` when the refusal was delivered and the run ended as
/// it must; `Ok(false)` when the run never reached the armed ordinal and
/// completed.
#[cfg(pbfhogg_test_hooks)]
fn run_refused(
    name: &str,
    command: Command,
    inputs: &Inputs,
    token: &pbfhogg::host::Invocation,
) -> Result<bool, String> {
    use std::sync::atomic::Ordering::SeqCst;
    let out = crate::common::test_scratch();
    let scratch = crate::common::test_scratch();
    let host = host_with(token.clone(), inputs);
    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        command(inputs, out.path(), scratch.path(), &host)
    }));
    drop(host);
    let fired = token.faults().scoped_spawn_refused.load(SeqCst);
    let rest = token.capabilities();
    if rest != pbfhogg::host::Capabilities::default() {
        return Err(format!("{name}: capabilities left at rest: {rest:?}"));
    }
    match result {
        // any-error-deliberate: any unwind is the failure this arm reports
        Err(_) => Err(format!(
            "{name}: a refused spawn unwound instead of returning"
        )),
        Ok(Ok(())) if !fired => Ok(false),
        Ok(Ok(())) => Err(format!("{name}: completed despite a refused spawn")),
        Ok(Err(e)) => {
            let report = e.report();
            if !fired {
                return Err(format!("{name}: failed without a refusal: {report}"));
            }
            if !matches!(e.kind(), pbfhogg::ErrorKind::Io(_))
                || !report.contains(pbfhogg::test_hooks::INJECTED_SCOPED_SPAWN_REFUSAL)
            {
                return Err(format!(
                    "{name}: expected the refusal as an I/O error, got {:?}: {report}",
                    e.kind()
                ));
            }
            for (what, dir) in [
                ("output directory", out.path()),
                ("scratch parent", scratch.path()),
            ] {
                if !entries(dir).is_empty() {
                    return Err(format!(
                        "{name}: a refused run left {:?} in the {what}",
                        entries(dir)
                    ));
                }
            }
            Ok(true)
        }
    }
}

/// A public entry reached from inside a command (`renumber` reads the header
/// through a `BlobReader`) is a nested entry: it mints its own call guard
/// while the command's is held, so a checkpoint inside it sees two, and both
/// retire.
#[cfg(pbfhogg_test_hooks)]
#[test]
fn a_nested_entry_mints_its_own_guard() {
    use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
    let inputs = Inputs::new();
    let token = pbfhogg::host::Invocation::new();
    let guards = std::sync::Arc::new([AtomicU64::new(0), AtomicU64::new(0)]);
    let seen = std::sync::Arc::clone(&guards);
    token.on_check(move |ordinal, token| {
        // The first checkpoint is the command's own, the second the walk's to
        // the header, before any writer (whose methods are entries too) or
        // worker exists.
        let slot = usize::try_from(ordinal - 1).ok().and_then(|i| seen.get(i));
        if let Some(slot) = slot {
            slot.store(token.capabilities().guards, Relaxed);
        }
    });
    assert_eq!(
        run_once("renumber", renumber, &inputs, token.clone()),
        Ok(false)
    );
    assert_eq!(guards[0].load(Relaxed), 1, "the command's own entry");
    assert_eq!(guards[1].load(Relaxed), 2, "the header read nested in it");
    assert_eq!(token.capabilities(), pbfhogg::host::Capabilities::default());
}

/// Publication checks the token once, as its decision. A token tripped after
/// that (here, by a `before_publish` hook, which runs after the decision)
/// does not interrupt it.
#[test]
fn a_decided_publication_completes() {
    let dir = crate::common::test_scratch();
    let dest = dir.path().join("out.osm.pbf");
    let host = crate::common::test_host();
    let output = crate::common::out(&dest).bind(&host.invocation).unwrap();
    let mut writer = output
        .pbf_writer(
            Default::default(),
            &pbfhogg::write::HeaderBuilder::new().build().unwrap(),
            pbfhogg::OutputBackend::Buffered,
            &host,
        )
        .unwrap();
    writer.flush().unwrap();
    drop(writer);
    let cancel = host.invocation.clone();
    let tripped = host.invocation.clone();
    let outcome = std::sync::Arc::new(std::sync::Mutex::new(None));
    let seen = std::sync::Arc::clone(&outcome);
    output
        .before_publish(move || *seen.lock().unwrap() = Some(tripped.cancel()))
        .publish()
        .expect("a decided publication runs to completion");
    assert!(cancel.is_cancelled());
    assert!(dest.is_file());
    assert_eq!(
        *outcome.lock().unwrap(),
        Some(pbfhogg::CancelOutcome::AfterDecision { authorized: 1 })
    );
}

/// The decision refuses an output whose token was tripped before
/// publication: `Cancelled`, nothing installed, the staging entry gone.
#[test]
fn publication_refuses_once_the_token_is_tripped() {
    let dir = crate::common::test_scratch();
    let dest = dir.path().join("out.osc");
    let cancel = pbfhogg::host::Invocation::new();
    let output = crate::common::out(&dest).bind(&cancel).unwrap();
    let mut writer = output.writer().unwrap();
    std::io::Write::write_all(&mut writer, b"data").unwrap();
    writer.finish().unwrap();
    assert_eq!(
        cancel.cancel(),
        pbfhogg::CancelOutcome::BeforeDecision { refused: 1 }
    );
    let err = output.publish().expect_err("refused");
    assert!(err.is_cancelled(), "{err}");
    assert!(entries(dir.path()).is_empty(), "{:?}", entries(dir.path()));
}

#[test]
fn a_cancelled_pbf_writer_refuses_to_write_the_header() {
    use pbfhogg::write::{HeaderBuilder, PbfWriter};

    let invocation = pbfhogg::host::Invocation::new();
    let mut writer =
        PbfWriter::new_in(Vec::new(), Default::default(), invocation.clone()).expect("writer");
    let header = HeaderBuilder::new().build().expect("header");
    invocation.cancel();

    let err = writer.write_header(&header).expect_err("cancelled write");
    assert!(err.is_cancelled(), "{err}");
    assert!(writer.into_inner().expect("synchronous sink").is_empty());
}

/// A write through a cancelled `OutputWriter` fails the session, so even a
/// caller that ignores the error cannot publish what it wrote.
#[test]
fn a_cancelled_output_writer_cannot_be_published() {
    let dir = crate::common::test_scratch();
    let cancel = pbfhogg::host::Invocation::new();
    let output = crate::common::out(dir.path().join("out.txt"))
        .bind(&cancel)
        .unwrap();
    let writer = output.writer().unwrap();
    // The writer is no owner: tripping the token decides the output.
    cancel.cancel();
    let err = writer.finish().expect_err("finish observes the token");
    assert!(err.is_cancelled(), "{err}");
    let err = output
        .publish()
        .expect_err("a cancelled output is not published");
    assert!(err.is_cancelled(), "{err}");
    assert!(entries(dir.path()).is_empty(), "{:?}", entries(dir.path()));
}

/// After the decision, publication's own outcome stands: an unsynced
/// directory is reported as such, not turned into a cancellation.
#[cfg(pbfhogg_test_hooks)]
#[test]
fn a_publication_failure_after_the_decision_is_not_a_cancellation() {
    let dir = crate::common::test_scratch();
    let dest = dir.path().join("out.osc");
    let cancel = pbfhogg::host::Invocation::new();
    let output = crate::common::out(&dest).bind(&cancel).unwrap();
    cancel
        .faults()
        .arm_publish_fault(pbfhogg::test_hooks::PublishFault::DirSync);
    let mut writer = output.writer().unwrap();
    std::io::Write::write_all(&mut writer, b"data").unwrap();
    writer.finish().unwrap();
    let tripped = cancel.clone();
    let err = output
        .before_publish(move || {
            tripped.cancel();
        })
        .publish()
        .expect_err("the injected directory sync failure");
    assert!(!err.is_cancelled(), "{err}");
    assert!(
        matches!(
            err.kind(),
            pbfhogg::ErrorKind::Output(pbfhogg::OutputError::Unsynced { .. })
        ),
        "{err}"
    );
    assert!(dest.is_file(), "the output was published");
}

/// Each invocation observes its own token: two sorts running at once, one
/// cancelled mid-run, the other completing.
#[cfg(pbfhogg_test_hooks)]
#[test]
fn a_token_stops_only_the_runs_that_observe_it() {
    let inputs = Inputs::new();
    let stopped = pbfhogg::host::Invocation::new();
    stopped.on_check(|ordinal, token| {
        if ordinal == 3 {
            token.cancel();
        }
    });
    // No HangBound: each scoped run cancels itself from its own check and
    // waits on nothing the test or the other run supplies, so the scope is
    // two operations as unbounded as one on the test thread.
    let (cancelled, completed) = std::thread::scope(|scope| {
        let a = scope.spawn(|| run_once("sort a", sort, &inputs, stopped.clone()));
        let b = scope.spawn(|| run_once("sort b", sort, &inputs, pbfhogg::host::Invocation::new()));
        (a.join().unwrap(), b.join().unwrap())
    });
    assert_eq!(cancelled, Ok(true));
    assert_eq!(completed, Ok(false));
}
