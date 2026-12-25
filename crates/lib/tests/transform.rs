//! What `pbfhogg::transform` promises about its options, beside the tests of
//! what each operation writes.

use std::path::Path;

use pbfhogg::host::Host;
use pbfhogg::transform::{ConcatenateOptions, ConcatenateStats, concatenate};
use pbfhogg::{CleanAttrs, ErrorKind, TypeFilter};

use crate::common::{
    read_normalized, test_host, test_scratch, write_base_pbf, write_base_pbf_non_indexed,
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
