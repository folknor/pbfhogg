//! What `pbfhogg::transform` promises about its options, beside the tests of
//! what each operation writes.

use std::path::{Path, PathBuf};

use pbfhogg::host::Host;
use pbfhogg::transform::{
    AddLocationsToWaysOptions, AddLocationsToWaysStats, ConcatenateOptions, ConcatenateStats,
    LocationIndex, RepackOptions, add_locations_to_ways, concatenate, repack,
};
use pbfhogg::{CleanAttrs, ErrorKind, TypeFilter};

use crate::common::{
    generate_nodes, generate_relations, generate_ways, heavy_host, read_normalized, test_host,
    test_scratch, with_heavy_ticket, write_base_pbf, write_base_pbf_non_indexed,
    write_multi_block_non_indexed_pbf, write_multi_block_test_pbf,
};

const NODES: TypeFilter = TypeFilter {
    nodes: true,
    ways: false,
    relations: false,
};

fn run(
    input: &Path,
    output: &Path,
    options: &ConcatenateOptions,
    host: &Host,
) -> pbfhogg::Result<ConcatenateStats> {
    concatenate(&[input], crate::common::out(output), options, host)
}

/// Selecting every kind is no filter: input without indexdata needs no
/// permission, and its blobs are copied, not encoded anew.
#[test]
fn every_kind_is_no_filter() {
    let dir = test_scratch();
    let input = dir.path().join("in.osm.pbf");
    write_base_pbf_non_indexed(&input);
    let output = dir.path().join("out.osm.pbf");
    let options = ConcatenateOptions {
        type_filter: "node,way,relation".parse().expect("filter"),
        ..ConcatenateOptions::default()
    };
    let stats = run(&input, &output, &options, &test_host()).expect("concatenate");
    assert!(stats.blobs_copied > 0);
    assert_eq!(stats.blobs_opened, stats.blobs_copied);
    assert_eq!(stats.blobs_reencoded, 0);
    crate::common::assert_every_data_blob_indexed(&output);

    let one_kind = ConcatenateOptions {
        type_filter: NODES,
        ..ConcatenateOptions::default()
    };
    let refused = dir.path().join("refused.osm.pbf");
    let err = run(&input, &refused, &one_kind, &test_host())
        .expect_err("one kind of an unindexed input needs permission");
    assert!(
        matches!(err.kind(), ErrorKind::MissingIndexdata { .. }),
        "{err:?}"
    );
    assert!(!refused.exists());
}

/// Selecting no kind writes a header and no elements, and has no use for
/// indexdata that it could ask permission to do without.
#[test]
fn no_kind_writes_no_elements() {
    let dir = test_scratch();
    let indexed = dir.path().join("indexed.osm.pbf");
    write_base_pbf(&indexed);
    let unindexed = dir.path().join("unindexed.osm.pbf");
    write_base_pbf_non_indexed(&unindexed);
    for (name, input) in [("indexed", &indexed), ("unindexed", &unindexed)] {
        for clean in [false, true] {
            for repair_repeated_info in [false, true] {
                let what = format!("{name}, clean {clean}, repair {repair_repeated_info}");
                let output = dir.path().join("out.osm.pbf");
                let options = ConcatenateOptions {
                    type_filter: TypeFilter::none(),
                    clean: CleanAttrs {
                        user: clean,
                        ..CleanAttrs::default()
                    },
                    repair_repeated_info,
                    ..ConcatenateOptions::default()
                };
                let stats = run(input, &output, &options, &test_host())
                    .unwrap_or_else(|e| panic!("{what}: {}", e.report()));
                assert_eq!(stats.elements_reencoded, 0, "{what}");
                let written = read_normalized(&output);
                assert!(
                    written.nodes.is_empty()
                        && written.ways.is_empty()
                        && written.relations.is_empty(),
                    "{what}"
                );
                std::fs::remove_file(&output).expect("remove output");
            }
        }
    }
}

/// Repair needs to decode what it writes, which a filter for some kinds does
/// not unless something is cleaned. The refusal comes before any file is
/// looked for, and `validate` gives it without a run.
#[test]
fn repair_with_a_filter_for_some_kinds_needs_cleaning() {
    let dir = test_scratch();
    let repair = ConcatenateOptions {
        repair_repeated_info: true,
        ..ConcatenateOptions::default()
    };
    repair.validate().expect("every kind");
    let some = ConcatenateOptions {
        type_filter: NODES,
        ..repair
    };
    let missing = dir.path().join("missing.osm.pbf");
    let output = dir.path().join("out.osm.pbf");
    for err in [
        some.validate().err(),
        run(&missing, &output, &some, &test_host()).err(),
    ] {
        let err = err.expect("refused");
        assert!(
            matches!(err.kind(), ErrorKind::InvalidArgument { .. }),
            "{err:?}"
        );
    }
    ConcatenateOptions {
        clean: CleanAttrs {
            uid: true,
            ..CleanAttrs::default()
        },
        ..some
    }
    .validate()
    .expect("cleaning decodes every blob it writes");
}

/// The options no route can serve are refused before any file is looked for,
/// and `validate` gives the refusal without a run.
#[test]
fn locations_without_indexdata_need_a_route_that_can_do_without() {
    let dir = test_scratch();
    let permitted = AddLocationsToWaysOptions {
        allow_unindexed: true,
        ..AddLocationsToWaysOptions::default()
    };
    permitted
        .validate()
        .expect("auto can take the sparse index");
    for options in [
        AddLocationsToWaysOptions {
            index: LocationIndex::External,
            ..permitted.clone()
        },
        AddLocationsToWaysOptions {
            inject_prepass: true,
            ..permitted
        },
    ] {
        let run = add_locations_to_ways(
            &dir.path().join("missing.osm.pbf"),
            crate::common::out(dir.path().join("out.osm.pbf")),
            crate::common::scratch_in(dir.path()),
            &options,
            &test_host(),
        );
        for err in [options.validate().err(), run.err()] {
            let err = err.expect("refused");
            assert!(
                matches!(err.kind(), ErrorKind::InvalidArgument { .. }),
                "{err:?}"
            );
        }
    }
}

/// Blobs of 10 elements: three of nodes, of which only the first has one with
/// tags, one of ways and one of relations.
struct Located {
    dir: pbfhogg_test_scratch::TestScratch,
    indexed: PathBuf,
    unindexed: PathBuf,
}

impl Located {
    fn new() -> Self {
        let dir = test_scratch();
        let mut nodes = generate_nodes(30, 1);
        nodes[0].tags = vec![("name", "kept")];
        let ways = generate_ways(4, 1, 3, 1);
        let relations = generate_relations(2, 1, 2, 1);
        let indexed = dir.path().join("indexed.osm.pbf");
        write_multi_block_test_pbf(&indexed, &nodes, &ways, &relations, 10);
        let unindexed = dir.path().join("unindexed.osm.pbf");
        write_multi_block_non_indexed_pbf(&unindexed, &nodes, &ways, &relations, 10);
        Self {
            dir,
            indexed,
            unindexed,
        }
    }

    /// Run on `input` and check that the figures together are what is in the
    /// output.
    fn run(
        &self,
        input: &Path,
        (index, keep_untagged_nodes, inject_prepass): (LocationIndex, bool, bool),
        host: &Host,
    ) -> AddLocationsToWaysStats {
        let output = self.dir.path().join("out.osm.pbf");
        let stats = add_locations_to_ways(
            input,
            crate::common::out_replace(&output),
            crate::common::scratch_in(self.dir.path()),
            &AddLocationsToWaysOptions {
                keep_untagged_nodes,
                index,
                inject_prepass,
                allow_unindexed: input == self.unindexed,
                ..AddLocationsToWaysOptions::default()
            },
            host,
        )
        .expect("locations");
        let nodes = read_normalized(&output).nodes.len() as u64;
        assert_eq!(stats.nodes_written + stats.nodes_copied_claimed, nodes);
        assert_eq!(
            stats.nodes_dropped + stats.nodes_dropped_claimed,
            30 - nodes
        );
        assert_eq!(stats.ways_written, 4);
        assert_eq!(stats.relations_written + stats.relations_copied_claimed, 2);
        assert_eq!(stats.missing_locations, 0);
        assert_eq!(stats.total_blobs(), 5);
        stats
    }
}

/// What a run made sure of is counted, and what it copied or left out on the
/// word of the indexdata is in the `claimed` fields, on every route.
#[test]
fn location_figures_keep_claims_apart_from_counts() {
    use LocationIndex::{Auto, External, Sparse};

    with_heavy_ticket(
        1,
        "location_figures_keep_claims_apart_from_counts",
        |ticket| {
            let fixture = Located::new();
            let (indexed, unindexed) = (&fixture.indexed, &fixture.unindexed);
            // The options are the index, keep_untagged_nodes and inject_prepass.
            // The claims are nodes copied, nodes dropped and relations copied, the
            // blobs those copied, rewritten and omitted.
            for (input, options, claims, blobs) in [
                // A scan for relation members checks every blob of relations.
                (indexed, (Sparse, false, false), [0, 0, 0], [1, 4, 0]),
                (indexed, (Sparse, true, false), [0, 0, 2], [4, 1, 0]),
                (indexed, (Sparse, true, true), [0, 0, 0], [4, 1, 0]),
                (indexed, (External, false, false), [0, 20, 0], [1, 2, 2]),
                (indexed, (External, true, false), [30, 0, 2], [4, 1, 0]),
                (indexed, (External, true, true), [30, 0, 0], [4, 1, 0]),
                (unindexed, (Auto, false, false), [0, 0, 0], [0, 5, 0]),
                (unindexed, (Auto, true, false), [0, 0, 0], [0, 5, 0]),
            ] {
                let stats = fixture.run(input, options, &heavy_host(ticket));
                let what = format!("{options:?}, {}: {stats:?}", input.display());
                assert_eq!(
                    [
                        stats.nodes_copied_claimed,
                        stats.nodes_dropped_claimed,
                        stats.relations_copied_claimed
                    ],
                    claims,
                    "{what}"
                );
                assert_eq!(
                    [
                        stats.blobs_copied,
                        stats.blobs_rewritten,
                        stats.blobs_omitted
                    ],
                    blobs,
                    "{what}"
                );
            }

            let mut summary = Vec::new();
            fixture
                .run(indexed, (External, true, false), &heavy_host(ticket))
                .write_summary(&mut summary)
                .expect("summary");
            assert_eq!(
                String::from_utf8(summary).expect("utf-8"),
                "add-locations-to-ways: counted 0 nodes (0 written, 0 dropped), 4 ways, \
             0 relations, 0 missing locations\n  \
             plus, per blob indexdata (unverified): 30 nodes written, 2 relations\n  \
             Blobs: 4 passthrough, 1 decoded\n"
            );
        },
    );
}

/// A claim is not added to what was counted, however large it is, and one that
/// no blob can be true to is no indexdata, for nodes that are copied and for nodes
/// that are left out.
#[test]
fn location_claims_are_kept_apart_or_refused() {
    with_heavy_ticket(1, "location_claims_are_kept_apart_or_refused", |ticket| {
        let fixture = Located::new();
        let input = fixture.dir.path().join("claims.osm.pbf");
        // The second and third blob of nodes, which no way refers to.
        let run = |counts: [u64; 2], keep_untagged_nodes| {
            let mut bytes = std::fs::read(&fixture.indexed).expect("read");
            for (blob, (first, last), count) in [(2, (11, 20), counts[0]), (3, (21, 30), counts[1])]
            {
                bytes = crate::common::adversarial::forge_indexdata_range(
                    &bytes,
                    blob,
                    first,
                    last,
                    Some(count),
                );
            }
            std::fs::write(&input, bytes).expect("write");
            add_locations_to_ways(
                &input,
                crate::common::out_replace(fixture.dir.path().join("out.osm.pbf")),
                crate::common::scratch_in(fixture.dir.path()),
                &AddLocationsToWaysOptions {
                    keep_untagged_nodes,
                    index: LocationIndex::External,
                    ..AddLocationsToWaysOptions::default()
                },
                &heavy_host(ticket),
            )
        };
        let stats = run([20_000_000, 7], false).expect("run");
        assert_eq!(stats.nodes_dropped_claimed, 20_000_007);
        assert_eq!((stats.nodes_written, stats.nodes_dropped), (1, 9));
        stats.write_summary(&mut Vec::new()).expect("summary");
        for keep in [false, true] {
            for impossible in [0, 1, u64::MAX] {
                let err = run([10, impossible], keep).expect_err("the claim is false");
                assert!(
                    matches!(
                        err.kind(),
                        ErrorKind::MissingIndexdata { partial: true, .. }
                    ),
                    "{err:?}"
                );
                assert_eq!(err.source_path(), Some(input.as_path()), "{err}");
                assert_eq!(err.blob_index(), Some(3), "{err}");
            }
        }
    });
}

/// The maximum holds for every blob, an input blob over it keeps its remainder
/// to itself, and small ones are put together.
#[test]
fn repack_divides_and_joins_blobs() {
    let dir = test_scratch();
    let input = dir.path().join("in.osm.pbf");
    write_multi_block_test_pbf(
        &input,
        &generate_nodes(25, 1),
        &generate_ways(4, 1, 3, 1),
        &generate_relations(2, 1, 2, 1),
        10,
    );
    // Node blobs of 10, 10 and 5 elements.
    let cases: [(Option<usize>, &[u64]); 3] = [
        (Some(4), &[4, 4, 2, 4, 4, 2, 4, 1, 4, 2]),
        (Some(20), &[20, 5, 4, 2]),
        (None, &[25, 4, 2]),
    ];
    for (cap, blobs) in cases {
        let mut options = RepackOptions::default();
        if let Some(cap) = cap {
            options.elements_per_blob = std::num::NonZeroUsize::new(cap).expect("not zero");
        }
        let output = dir.path().join("out.osm.pbf");
        let stats = repack(
            &input,
            crate::common::out_replace(&output),
            &options,
            &test_host(),
        )
        .expect("repack");
        assert_eq!(
            (
                stats.nodes_written,
                stats.ways_written,
                stats.relations_written
            ),
            (25, 4, 2)
        );
        assert_eq!(stats.elements_written(), 31);
        assert_eq!(stats.blobs_written, blobs.len() as u64, "{cap:?}");
        let mut held = Vec::new();
        for blob in pbfhogg::BlobReader::from_path(&output).expect("open") {
            if let pbfhogg::BlobDecode::OsmData(block) =
                blob.expect("blob").decode().expect("decode")
            {
                held.push(block.elements().count() as u64);
            }
        }
        assert_eq!(held, blobs, "{cap:?}");
        assert_eq!(
            format!("{:?}", read_normalized(&output)),
            format!("{:?}", read_normalized(&input))
        );
    }
}
