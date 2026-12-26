//! What an operation says of an input whose header does not fit it: a missing
//! `LocationsOnWays` is `MissingFeature`, a declared history that the operation
//! cannot take with its options is `HistoryNotAccepted`, whichever operation
//! it is. Each is located at the file, and those that write leave no output.

use std::path::Path;

use pbfhogg::host::Host;
use pbfhogg::{Error, ErrorKind, HeaderBlock};

use crate::common::{out, test_host};

/// A sorted, indexed file of one node and one way without locations.
fn write_input(path: &Path, history: bool) {
    let mut header = pbfhogg::write::HeaderBuilder::new().sorted();
    if history {
        header = header
            .historical()
            .optional_feature(HeaderBlock::LOCATIONS_ON_WAYS);
    }
    let mut writer = pbfhogg::write::PbfWriter::new(Vec::new(), pbfhogg::Compression::None);
    writer
        .write_header(&header.build().expect("header"))
        .expect("write the header");
    let mut block = pbfhogg::write::BlockBuilder::new();
    block.add_node(1, 0, 0, [], None);
    writer
        .write_primitive_block(block.take().expect("build").expect("nodes"))
        .expect("write the nodes");
    block.add_way(10, [], &[1], None);
    writer
        .write_primitive_block(block.take().expect("build").expect("ways"))
        .expect("write the ways");
    std::fs::write(path, writer.into_inner().expect("bytes")).expect("write the fixture");
}

/// The error of an operation.
fn refused<T>(name: &str, result: pbfhogg::Result<T>) -> Error {
    result
        .err()
        .unwrap_or_else(|| panic!("{name} accepted the input"))
}

/// The error of an operation that was to write `output`, and did not.
fn unwritten<T>(name: &str, output: &Path, result: pbfhogg::Result<T>) -> Error {
    assert!(!output.exists(), "{name} published an output");
    refused(name, result)
}

fn apply(input: &Path, dir: &Path, output: &Path, located: bool, host: &Host) -> Error {
    let changes = dir.join("changes.osc");
    std::fs::write(&changes, "<osmChange version=\"0.6\"></osmChange>").expect("changes");
    let options = pbfhogg::changes::ApplyChangesOptions {
        locations_on_ways: located.then(Default::default),
        ..Default::default()
    };
    let result = pbfhogg::changes::apply_changes(input, &changes, out(output), &options, host);
    unwritten("apply_changes", output, result)
}

#[test]
fn a_missing_locations_declaration_is_one_kind_of_error() {
    let dir = crate::common::test_scratch();
    let host = test_host();
    let input = dir.path().join("in.osm.pbf");
    write_input(&input, false);
    let located = dir.path().join("located.osm.pbf");
    pbfhogg::transform::add_locations_to_ways(
        input.as_path(),
        out(&located),
        pbfhogg::scratch::RunScratch::create(dir.path(), &host).expect("scratch"),
        &pbfhogg::transform::AddLocationsToWaysOptions {
            keep_untagged_nodes: true,
            ..Default::default()
        },
        &host,
    )
    .expect("locate the ways");

    let output = dir.path().join("out.osm.pbf");
    let compare = pbfhogg::changes::CompareOptions {
        locations: true,
        ..Default::default()
    };
    let diff = |old: &Path, new: &Path| {
        let result = pbfhogg::changes::diff_stats(old, new, &compare, &host);
        refused("diff_stats", result)
    };
    let digest = pbfhogg::inspect::digest(
        input.as_path(),
        &pbfhogg::inspect::DigestOptions {
            form: pbfhogg::inspect::DigestForm::ContentLocations,
            ..Default::default()
        },
        &host,
    );
    let mut exported = Vec::new();
    let export = pbfhogg::geojson::export(
        input.as_path(),
        &mut exported,
        &pbfhogg::geojson::ExportOptions::default(),
        &host,
    );
    assert!(exported.is_empty(), "export wrote before it refused");
    let check = pbfhogg::inspect::check_way_locations(input.as_path(), &Default::default(), &host);
    for (context, err) in [
        (
            "cannot compare way locations, old PBF",
            diff(&input, &located),
        ),
        (
            "cannot compare way locations, new PBF",
            diff(&located, &input),
        ),
        (
            "cannot digest the locations of ways",
            refused("digest", digest),
        ),
        ("cannot export ways", refused("export", export)),
        (
            "cannot check way locations",
            refused("check_way_locations", check),
        ),
        (
            "cannot keep the locations of ways",
            apply(&input, dir.path(), &output, true, &host),
        ),
    ] {
        assert!(
            matches!(err.kind(), ErrorKind::MissingFeature(f) if *f == HeaderBlock::LOCATIONS_ON_WAYS),
            "{context}: {err:?}"
        );
        assert_eq!(
            err.report(),
            format!(
                "{context}: the input header does not declare LocationsOnWays (in {})",
                input.display()
            )
        );
        assert_eq!(
            std::io::Error::from(err).kind(),
            std::io::ErrorKind::InvalidData,
            "{context}"
        );
    }
}

#[test]
fn a_history_that_an_operation_cannot_take_is_one_kind_of_error() {
    let dir = crate::common::test_scratch();
    let host = test_host();
    let input = dir.path().join("in.osm.pbf");
    write_input(&input, true);
    let output = dir.path().join("out.osm.pbf");

    let locate = pbfhogg::transform::add_locations_to_ways(
        input.as_path(),
        out(&output),
        pbfhogg::scratch::RunScratch::create(dir.path(), &host).expect("scratch"),
        &Default::default(),
        &host,
    );
    let filter = pbfhogg::subset::filter_by_tags(
        input.as_path(),
        out(&output),
        &["highway".parse().expect("an expression")],
        &Default::default(),
        &host,
    );
    let check = pbfhogg::inspect::check_way_locations(input.as_path(), &Default::default(), &host);
    for (name, err) in [
        (
            "add_locations_to_ways",
            unwritten("add_locations_to_ways", &output, locate),
        ),
        (
            "filter_by_tags",
            unwritten("filter_by_tags", &output, filter),
        ),
        ("check_way_locations", refused("check_way_locations", check)),
        (
            "apply_changes",
            apply(&input, dir.path(), &output, false, &host),
        ),
    ] {
        assert!(
            matches!(err.kind(), ErrorKind::HistoryNotAccepted { .. }),
            "{name}: {err:?}"
        );
        assert_eq!(err.source_path(), Some(input.as_path()), "{name}: {err}");
        assert_eq!(
            std::io::Error::from(err).kind(),
            std::io::ErrorKind::InvalidData,
            "{name}"
        );
    }
}
