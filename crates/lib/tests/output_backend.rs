//! The `backend` option: a backend that is named is the one that writes, and
//! one left open is the operation's own choice. The parallel writer is told
//! from the buffered one by the time its pool spent in `pwrite`, which no other
//! backend records.

use pbfhogg::OutputBackend;

use crate::common;

/// Whether the run behind `invocation` wrote through the parallel writer.
pub(crate) fn wrote_in_parallel(invocation: &pbfhogg::host::Invocation) -> bool {
    let mut pool_ns = None;
    invocation.for_each_counter(|name, value| {
        if name == "writer_pool_write_ns" {
            pool_ns = Some(value);
        }
    });
    pool_ns.expect("the invocation has the parallel writer's pool counter") > 0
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

    let run = |backend, name: &str| {
        let host = common::test_host();
        let output = dir.path().join(name);
        apply_changes(
            base.as_path(),
            &changes,
            common::out(&output),
            &ApplyChangesOptions {
                backend,
                ..ApplyChangesOptions::default()
            },
            &host,
        )
        .unwrap_or_else(|e| panic!("{backend:?}: {}", e.report()));
        let bytes = std::fs::read(&output).expect("read output");
        (wrote_in_parallel(&host.invocation), bytes)
    };

    let (parallel, expected) = run(None, "open.osm.pbf");
    assert!(parallel, "left open, the backend is the parallel writer");
    for (backend, parallel) in [
        (OutputBackend::Buffered, false),
        (OutputBackend::Parallel, true),
    ] {
        let (wrote, bytes) = run(Some(backend), &format!("{backend:?}.osm.pbf"));
        assert_eq!(wrote, parallel, "{backend:?}: the named writer writes");
        assert!(bytes == expected, "{backend:?}: another output");
    }
}

/// Run one add-locations-to-ways route over the input it takes, with the
/// backend left open and with each buffered-I/O backend named.
#[cfg(feature = "transform")]
fn altw_route(
    index_type: pbfhogg::transform::LocationIndex,
    indexed: bool,
    parallel_when_open: bool,
    host: impl Fn() -> pbfhogg::host::Host,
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

    for (backend, parallel) in [
        (None, parallel_when_open),
        (Some(OutputBackend::Buffered), false),
        (Some(OutputBackend::Parallel), true),
    ] {
        let host = host();
        add_locations_to_ways(
            input.as_path(),
            common::out(dir.path().join(format!("{backend:?}.osm.pbf"))),
            common::scratch_in(dir.path()),
            &AddLocationsToWaysOptions {
                keep_untagged_nodes: true,
                backend,
                allow_unindexed: !indexed,
                index: index_type,
                inject_prepass: false,
                ignore_missing_nodes: false,
                ..Default::default()
            },
            &host,
        )
        .unwrap_or_else(|e| panic!("{backend:?}: {}", e.report()));
        assert_eq!(
            wrote_in_parallel(&host.invocation),
            parallel,
            "{backend:?}: written through the parallel writer"
        );
    }
}

#[cfg(feature = "transform")]
#[test]
fn sparse_altw_writes_through_the_named_backend() {
    altw_route(
        pbfhogg::transform::LocationIndex::Sparse,
        true,
        true,
        common::test_host,
    );
}

#[cfg(feature = "transform")]
#[test]
fn decode_all_altw_writes_through_the_named_backend() {
    altw_route(
        pbfhogg::transform::LocationIndex::Sparse,
        false,
        true,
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
                false,
                || common::heavy_host(ticket),
            );
        },
    );
}

/// Run `write` with the backend left open and with each buffered-I/O backend
/// named: the one named is the one that writes, left open it is the buffered
/// one, and the bytes are the same.
#[cfg(feature = "transform")]
fn buffered_when_open(
    what: &str,
    dir: &std::path::Path,
    write: impl Fn(Option<OutputBackend>, pbfhogg::Output, &pbfhogg::host::Host) -> pbfhogg::Result<()>,
) {
    let mut expected = None;
    for (backend, parallel) in [
        (None, false),
        (Some(OutputBackend::Buffered), false),
        (Some(OutputBackend::Parallel), true),
    ] {
        let host = common::test_host();
        let output = dir.join(format!("{what} {backend:?}.osm.pbf"));
        write(backend, common::out(&output), &host)
            .unwrap_or_else(|e| panic!("{what}, {backend:?}: {}", e.report()));
        assert_eq!(
            wrote_in_parallel(&host.invocation),
            parallel,
            "{what}, {backend:?}: written through the parallel writer"
        );
        let bytes = std::fs::read(&output).expect("read output");
        assert!(
            *expected.get_or_insert_with(|| bytes.clone()) == bytes,
            "{what}, {backend:?}: another output"
        );
    }
}

#[cfg(feature = "transform")]
#[test]
fn repack_writes_through_the_named_backend() {
    use pbfhogg::transform::{RepackOptions, repack};

    let dir = common::test_scratch();
    let input = dir.path().join("base.osm.pbf");
    common::write_base_pbf(&input);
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

    let dir = common::test_scratch();
    let input = dir.path().join("base.osm.pbf");
    common::write_base_pbf(&input);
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
