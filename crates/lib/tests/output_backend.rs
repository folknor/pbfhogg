//! The `backend` option: a backend that is named is the one that writes, and
//! one left open is the operation's own choice. Which one wrote is told from
//! the counters that only it records, and whichever it was, the file is the
//! same.
//!
//! Every place where a route picks its writer has a case here, save that
//! `extract_many`, which opens a file per region, has none, and that
//! external add-locations-to-ways, which costs more than the rest, has only
//! the two backends with buffered I/O.

use std::path::Path;

use pbfhogg::OutputBackend;
use pbfhogg::host::{Host, Invocation};

use crate::common;

const ALL: [OutputBackend; 4] = [
    OutputBackend::Buffered,
    OutputBackend::Parallel,
    OutputBackend::Direct,
    OutputBackend::Uring,
];

/// The backends that wrote in the run behind `invocation`.
pub(crate) fn backends_used(invocation: &Invocation) -> Vec<OutputBackend> {
    let mut used = Vec::new();
    let mut known = 0;
    invocation.for_each_counter(|name, value| {
        let backend = match name {
            "writer_buffered_write_calls" => OutputBackend::Buffered,
            "writer_pool_write_ns" => OutputBackend::Parallel,
            "writer_direct_write_calls" => OutputBackend::Direct,
            // The submissions, since the ring is set up before it writes.
            "writer_uring_submit_calls" | "writer_uring_submit_and_wait_calls" => {
                OutputBackend::Uring
            }
            _ => return,
        };
        known += 1;
        if value > 0 && !used.contains(&backend) {
            used.push(backend);
        }
    });
    assert_eq!(known, 5, "a counter of a backend is gone");
    used
}

/// Whether `error` is this host refusing `backend`, which leaves the cell out.
#[cfg_attr(
    not(any(feature = "linux-direct-io", feature = "linux-io-uring")),
    expect(unused_variables, reason = "such a build has no backend to refuse")
)]
fn refused(backend: Option<OutputBackend>, error: &pbfhogg::Error) -> bool {
    match backend {
        #[cfg(feature = "linux-direct-io")]
        Some(OutputBackend::Direct) => common::direct_io_unavailable(error),
        #[cfg(feature = "linux-io-uring")]
        Some(OutputBackend::Uring) => common::is_uring_unavailable(error),
        _ => false,
    }
}

/// Run `write` with the backend left open, when `open` has to be the one that
/// writes, and with each of `named` that this build has. The files must be
/// equal.
fn check(
    what: &str,
    dir: &Path,
    open: OutputBackend,
    named: &[OutputBackend],
    host: impl Fn() -> Host,
    write: impl Fn(Option<OutputBackend>, pbfhogg::Output, &Host) -> pbfhogg::Result<()>,
) {
    let _bound = pbfhogg_test_scratch::HangBound::arm(
        pbfhogg::TEST_HANG_BOUND,
        pbfhogg::TEST_HANG_REPORT_GRACE,
        "an operation on every output backend",
    );
    let named = named.iter().copied().filter(|b| b.is_compiled());
    let mut expected: Option<Vec<u8>> = None;
    for backend in std::iter::once(None).chain(named.map(Some)) {
        let _lease =
            (backend == Some(OutputBackend::Uring)).then(pbfhogg_test_scratch::locked_memory_lease);
        let host = host();
        let output = dir.join(format!("{what} {backend:?}.osm.pbf"));
        if let Err(error) = write(backend, common::out(&output), &host) {
            if refused(backend, &error) {
                common::skip(format!("{what}, {backend:?}: {}", error.report()));
                continue;
            }
            panic!("{what}, {backend:?}: {}", error.report());
        }
        assert_eq!(
            backends_used(&host.invocation),
            [backend.unwrap_or(open)],
            "{what}, {backend:?}: the backends that wrote"
        );
        let bytes = std::fs::read(&output).expect("read output");
        assert!(
            *expected.get_or_insert_with(|| bytes.clone()) == bytes,
            "{what}, {backend:?}: another output"
        );
    }
}

/// [`check`] on every backend, for an operation that takes the buffered one
/// when left open.
#[cfg(any(feature = "subset", feature = "transform"))]
fn buffered_when_open(
    what: &str,
    dir: &Path,
    write: impl Fn(Option<OutputBackend>, pbfhogg::Output, &Host) -> pbfhogg::Result<()>,
) {
    check(
        what,
        dir,
        OutputBackend::Buffered,
        &ALL,
        common::test_host,
        write,
    );
}

/// A scratch directory with `base.osm.pbf` in it.
#[cfg(any(feature = "subset", feature = "transform"))]
fn with_base() -> (pbfhogg_test_scratch::TestScratch, std::path::PathBuf) {
    let dir = common::test_scratch();
    let base = dir.path().join("base.osm.pbf");
    common::write_base_pbf(&base);
    (dir, base)
}

#[cfg(feature = "changes")]
#[test]
fn apply_changes_writes_through_the_named_backend() {
    use pbfhogg::changes::{ApplyChangesOptions, apply_changes};

    let dir = common::test_scratch();
    let base = dir.path().join("base.osm.pbf");
    let changes = dir.path().join("changes.osc");
    common::write_base_pbf(&base);
    // One rewritten blob between copied ones, and a create after the last
    // node blob: ranges and owned frames alternate in the output.
    std::fs::write(
        &changes,
        r#"<osmChange version="0.6"><modify>
<node id="150" lat="1" lon="1" version="100"/>
</modify><create>
<node id="100000" lat="2" lon="2" version="1"/>
</create></osmChange>"#,
    )
    .expect("write changes");

    check(
        "apply_changes",
        dir.path(),
        OutputBackend::Parallel,
        &ALL,
        common::test_host,
        |backend, output, host| {
            let options = ApplyChangesOptions {
                backend,
                ..ApplyChangesOptions::default()
            };
            apply_changes(base.as_path(), &changes, output, &options, host).map(drop)
        },
    );
}

/// Run one add-locations-to-ways route over the input it takes.
#[cfg(feature = "transform")]
fn altw_route(
    index: pbfhogg::transform::LocationIndex,
    indexed: bool,
    open: OutputBackend,
    named: &[OutputBackend],
    host: impl Fn() -> Host,
) {
    use pbfhogg::transform::{AddLocationsToWaysOptions, add_locations_to_ways};

    let dir = common::test_scratch();
    let input = dir.path().join("input.osm.pbf");
    let nodes = common::generate_nodes(40, 1);
    let ways = common::generate_ways(8, 1, 3, 1);
    if indexed {
        common::write_multi_block_test_pbf(&input, &nodes, &ways, &[], 5);
    } else {
        common::write_multi_block_non_indexed_pbf(&input, &nodes, &ways, &[], 5);
    }
    check(
        "altw",
        dir.path(),
        open,
        named,
        host,
        |backend, output, host| {
            let options = AddLocationsToWaysOptions {
                keep_untagged_nodes: true,
                backend,
                allow_unindexed: !indexed,
                index,
                inject_prepass: false,
                ignore_missing_nodes: false,
                ..Default::default()
            };
            let scratch = common::scratch_in(dir.path());
            add_locations_to_ways(input.as_path(), output, scratch, &options, host).map(drop)
        },
    );
}

#[cfg(feature = "transform")]
#[test]
fn sparse_altw_writes_through_the_named_backend() {
    altw_route(
        pbfhogg::transform::LocationIndex::Sparse,
        true,
        OutputBackend::Parallel,
        &ALL,
        common::test_host,
    );
}

#[cfg(feature = "transform")]
#[test]
fn decode_all_altw_writes_through_the_named_backend() {
    altw_route(
        pbfhogg::transform::LocationIndex::Sparse,
        false,
        OutputBackend::Parallel,
        &ALL,
        common::test_host,
    );
}

#[cfg(feature = "transform")]
#[test]
fn external_altw_writes_through_the_named_backend() {
    common::with_heavy_ticket(
        1,
        "external_altw_writes_through_the_named_backend",
        |ticket| {
            altw_route(
                pbfhogg::transform::LocationIndex::External,
                true,
                OutputBackend::Buffered,
                &[OutputBackend::Buffered, OutputBackend::Parallel],
                || common::heavy_host(ticket),
            );
        },
    );
}

#[cfg(feature = "transform")]
#[test]
fn repack_writes_through_the_named_backend() {
    use pbfhogg::transform::{RepackOptions, repack};

    let (dir, input) = with_base();
    buffered_when_open("repack", dir.path(), |backend, output, host| {
        let options = RepackOptions {
            elements_per_blob: std::num::NonZeroUsize::new(3).expect("not zero"),
            backend,
            ..RepackOptions::default()
        };
        repack(&input, output, &options, host).map(drop)
    });
}

/// Both routes of `degrade`: the one that edits blob headers and copies the
/// data, and the one that encodes every element anew.
#[cfg(feature = "transform")]
#[test]
fn degrade_writes_through_the_named_backend() {
    use pbfhogg::transform::{DegradeFlags, DegradeOptions, Reencode, degrade};

    let (dir, input) = with_base();
    for (what, flags) in [
        (
            "headers",
            DegradeFlags {
                strip_indexdata: true,
                ..DegradeFlags::default()
            },
        ),
        (
            "reencode",
            DegradeFlags {
                reencode: Some(Reencode::default()),
                ..DegradeFlags::default()
            },
        ),
    ] {
        buffered_when_open(what, dir.path(), |backend, output, host| {
            let options = DegradeOptions {
                backend,
                ..DegradeOptions::default()
            };
            degrade(&input, output, flags, &options, host).map(drop)
        });
    }
}

/// All four routes of `concatenate`.
#[cfg(feature = "transform")]
#[test]
fn concatenate_writes_through_the_named_backend() {
    use pbfhogg::transform::{ConcatenateOptions, concatenate};

    let (dir, base) = with_base();
    let split = dir.path().join("split.osm.pbf");
    std::fs::write(&split, common::groups::split_info_pbf()).expect("write split");
    let ways = pbfhogg::TypeFilter {
        nodes: false,
        ways: true,
        relations: false,
    };
    let version = pbfhogg::CleanAttrs {
        version: true,
        ..Default::default()
    };
    for (what, options) in [
        ("copy", ConcatenateOptions::default()),
        (
            "repair",
            ConcatenateOptions {
                repair_repeated_info: true,
                ..Default::default()
            },
        ),
        (
            "one kind",
            ConcatenateOptions {
                type_filter: ways,
                ..Default::default()
            },
        ),
        (
            "clean",
            ConcatenateOptions {
                clean: version,
                ..Default::default()
            },
        ),
    ] {
        let repair = options.repair_repeated_info;
        buffered_when_open(what, dir.path(), |backend, output, host| {
            let options = ConcatenateOptions {
                backend,
                ..options.clone()
            };
            let inputs = [&split, &base];
            let inputs = if repair { &inputs[..] } else { &inputs[1..] };
            let stats = concatenate(inputs, output, &options, host)?;
            assert_eq!(stats.blobs_repaired, u64::from(repair), "{what}");
            Ok(())
        });
    }
}

#[cfg(feature = "transform")]
#[test]
fn reindex_writes_through_the_named_backend() {
    use pbfhogg::transform::{ReindexOptions, reindex};

    let (dir, input) = with_base();
    buffered_when_open("reindex", dir.path(), |backend, output, host| {
        let options = ReindexOptions {
            backend,
            ..Default::default()
        };
        reindex(&input, output, &options, host).map(drop)
    });
}

#[cfg(feature = "transform")]
#[test]
fn merge_writes_through_the_named_backend() {
    use pbfhogg::transform::{MergeOptions, merge};

    let (dir, base) = with_base();
    let changed = dir.path().join("changed.osm.pbf");
    common::write_changed_pbf(&changed);
    buffered_when_open("merge", dir.path(), |backend, output, host| {
        let options = MergeOptions {
            backend,
            ..Default::default()
        };
        merge(&[&base, &changed], output, &options, host).map(drop)
    });
}

/// Unsorted input, so that there is something to do: blobs whose IDs overlap
/// between others that are copied.
#[cfg(feature = "transform")]
#[test]
fn sort_writes_through_the_named_backend() {
    use pbfhogg::transform::{SortOptions, sort};

    let dir = common::test_scratch();
    let input = dir.path().join("unsorted.osm.pbf");
    let mut nodes = common::generate_nodes(60, 1);
    nodes.swap(12, 27);
    common::write_test_pbf_impl(&input, &nodes, &[], &[], false, Some(10));
    buffered_when_open("sort", dir.path(), |backend, output, host| {
        let options = SortOptions {
            backend,
            ..Default::default()
        };
        sort(&input, output, &options, host).map(drop)
    });
}

#[cfg(feature = "transform")]
#[test]
fn renumber_writes_through_the_named_backend() {
    use pbfhogg::transform::{RenumberOptions, renumber};

    let (dir, input) = with_base();
    buffered_when_open("renumber", dir.path(), |backend, output, host| {
        let options = RenumberOptions {
            backend,
            ..Default::default()
        };
        renumber(&input, output, &options, host).map(drop)
    });
}

/// Every strategy, and [`Simple`](pbfhogg::subset::ExtractStrategy::Simple)
/// on unsorted input too, which has a route of its own.
#[cfg(feature = "subset")]
#[test]
fn extract_writes_through_the_named_backend() {
    use pbfhogg::subset::{ExtractOptions, ExtractStrategy, extract};

    let (dir, base) = with_base();
    let unsorted = dir.path().join("unsorted.osm.pbf");
    let nodes = common::generate_nodes(40, 1);
    let ways = common::generate_ways(8, 1, 3, 1);
    common::write_test_pbf_impl(&unsorted, &nodes, &ways, &[], false, Some(10));
    let region = "-180,-90,180,90"
        .parse::<pbfhogg::geo::Bbox>()
        .expect("a box")
        .into();
    for (what, input, strategy) in [
        ("simple", &base, ExtractStrategy::Simple),
        ("simple unsorted", &unsorted, ExtractStrategy::Simple),
        ("complete", &base, ExtractStrategy::CompleteWays),
        ("smart", &base, ExtractStrategy::Smart),
    ] {
        buffered_when_open(what, dir.path(), |backend, output, host| {
            let options = ExtractOptions {
                strategy,
                backend,
                ..Default::default()
            };
            extract(input, output, &region, &options, host).map(drop)
        });
    }
}

/// With references and without, which are two routes.
#[cfg(feature = "subset")]
#[test]
fn filter_by_tags_writes_through_the_named_backend() {
    use pbfhogg::subset::{FilterByTagsOptions, References, filter_by_tags};

    let (dir, input) = with_base();
    let expressions = ["w/highway".parse().expect("an expression")];
    for references in [References::Omit, References::Include] {
        let what = format!("{references:?}");
        buffered_when_open(&what, dir.path(), |backend, output, host| {
            let options = FilterByTagsOptions {
                references,
                backend,
                ..Default::default()
            };
            filter_by_tags(&input, output, &expressions, &options, host).map(drop)
        });
    }
}

/// With references and without, which are two routes.
#[cfg(feature = "subset")]
#[test]
fn select_by_id_writes_through_the_named_backend() {
    use pbfhogg::subset::{References, SelectByIdOptions, select_by_id};

    let (dir, input) = with_base();
    let ids = ids(&["n1", "w1", "r1"]);
    for references in [References::Omit, References::Include] {
        let what = format!("{references:?}");
        buffered_when_open(&what, dir.path(), |backend, output, host| {
            let options = SelectByIdOptions {
                references,
                backend,
                ..Default::default()
            };
            select_by_id(&input, output, &ids, &options, host).map(drop)
        });
    }
}

#[cfg(feature = "subset")]
#[test]
fn remove_by_id_writes_through_the_named_backend() {
    use pbfhogg::subset::{RemoveByIdOptions, remove_by_id};

    let (dir, input) = with_base();
    let ids = ids(&["n1", "w1", "r1"]);
    buffered_when_open("remove", dir.path(), |backend, output, host| {
        let options = RemoveByIdOptions {
            backend,
            ..Default::default()
        };
        remove_by_id(&input, output, &ids, &options, host).map(drop)
    });
}

#[cfg(feature = "subset")]
#[test]
fn select_parents_writes_through_the_named_backend() {
    use pbfhogg::subset::{SelectParentsOptions, select_parents};

    let (dir, input) = with_base();
    let ids = ids(&["n1", "w1"]);
    buffered_when_open("parents", dir.path(), |backend, output, host| {
        let options = SelectParentsOptions {
            backend,
            ..Default::default()
        };
        select_parents(&input, output, &ids, &options, host).map(drop)
    });
}

#[cfg(feature = "subset")]
#[test]
fn snapshot_at_writes_through_the_named_backend() {
    use pbfhogg::subset::{SnapshotAtOptions, snapshot_at};

    let dir = common::test_scratch();
    let input = dir.path().join("history.osm.pbf");
    let mut nodes = common::generate_nodes(40, 1);
    for node in &mut nodes {
        node.meta = Some(common::TestMeta::default());
    }
    common::write_multi_block_test_pbf(&input, &nodes, &[], &[], 10);
    buffered_when_open("snapshot", dir.path(), |backend, output, host| {
        let options = SnapshotAtOptions {
            backend,
            ..Default::default()
        };
        snapshot_at(&input, output, i64::MAX, &options, host).map(drop)
    });
}

#[cfg(feature = "subset")]
fn ids(texts: &[&str]) -> pbfhogg::subset::ElementIds {
    texts
        .iter()
        .map(|text| text.parse::<pbfhogg::ElementId>().expect("an ID"))
        .collect()
}
