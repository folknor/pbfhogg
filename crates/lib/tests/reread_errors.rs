//! A blob that a run copies as it is can be read again in a later pass. A
//! failure of that read names the file, the blob and its offset, as a failure
//! of the work on any other blob does.
//!
//! The read fails here because the file is cut short, from an instrument
//! marker, once the pass before is over. That is not an input pbfhogg supports:
//! it stands for a device that stops reading.
#![allow(clippy::unwrap_used)]

use std::fs::OpenOptions;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use crate::common::adversarial::locate_blobs;

/// Cuts `path` to `len` bytes at the first `marker`.
struct Cut {
    marker: &'static str,
    path: PathBuf,
    len: u64,
    done: Mutex<bool>,
}

impl pbfhogg::debug::InstrumentSink for Cut {
    fn marker(&self, name: &str) {
        if name == self.marker {
            OpenOptions::new()
                .write(true)
                .open(&self.path)
                .unwrap()
                .set_len(self.len)
                .unwrap();
            *self.done.lock().unwrap() = true;
        }
    }

    fn counter(&self, _: &str, _: i64) {}
}

/// Run `run` on `input`, whose blob number `blob`, the last, loses its end at
/// `marker`.
fn check(
    input: &Path,
    blob: usize,
    marker: &'static str,
    run: impl FnOnce(&pbfhogg::host::Host) -> pbfhogg::Result<()>,
) {
    let blobs = locate_blobs(&std::fs::read(input).unwrap());
    assert_eq!(blobs.len(), blob + 1, "the blob to cut must be the last");
    let cut = Arc::new(Cut {
        marker,
        path: input.to_owned(),
        len: blobs[blob].blob_end as u64 - 1,
        done: Mutex::new(false),
    });
    let host = pbfhogg::host::Host {
        invocation: pbfhogg::host::Invocation::with_sink(Arc::clone(&cut) as Arc<_>),
        ..crate::common::test_host()
    };
    let error = run(&host).unwrap_err();
    assert!(*cut.done.lock().unwrap(), "{marker} was never reached");
    assert!(
        matches!(error.kind(), pbfhogg::ErrorKind::Io(io) if io.kind() == std::io::ErrorKind::UnexpectedEof),
        "{error:?}"
    );
    assert_eq!(error.source_path(), Some(input), "{error}");
    assert_eq!(error.blob_index(), Some(blob as u64), "{error}");
    assert_eq!(
        error.byte_offset().map(|at| at.0),
        Some(blobs[blob].frame_start as u64),
        "{error}"
    );
}

/// Three blobs of nodes, all of them in the region, so that each is copied. The
/// range that the last claims is that of the first, which rules out the pass that
/// reads each blob once. Returns the frame of the last.
#[cfg(feature = "subset")]
fn write_nodes(input: &Path) -> Vec<u8> {
    let nodes = crate::common::generate_nodes(30, 1);
    crate::common::write_multi_block_test_pbf(input, &nodes, &[], &[], 10);
    let pbf = std::fs::read(input).unwrap();
    let forged = crate::common::adversarial::forge_indexdata_range(&pbf, 3, 1, 10, None);
    std::fs::write(input, &forged).unwrap();
    forged[locate_blobs(&forged)[3].frame_start..].to_vec()
}

/// A run copies the last blob as it is, its false claim included, so the failing
/// read is the one of a copy.
#[cfg(feature = "subset")]
fn assert_copied(output: &Path, frame: &[u8]) {
    assert!(std::fs::read(output).unwrap().ends_with(frame));
}

#[cfg(feature = "subset")]
#[test]
fn extract_names_the_blob_it_could_not_read_again() {
    use pbfhogg::subset::{ExtractOptions, ExtractStrategy, Region, extract};

    let dir = crate::common::test_scratch();
    let input = dir.path().join("input.osm.pbf");
    let frame = write_nodes(&input);
    let region: Region = "0,0,1,1".parse::<pbfhogg::geo::Bbox>().unwrap().into();
    let run = |name: &str, host: &pbfhogg::host::Host| {
        extract(
            &input,
            crate::common::out(dir.path().join(name)),
            &region,
            &ExtractOptions {
                strategy: ExtractStrategy::Simple,
                ..ExtractOptions::default()
            },
            host,
        )
        .map(drop)
    };
    run("whole.osm.pbf", &crate::common::test_host()).unwrap();
    assert_copied(&dir.path().join("whole.osm.pbf"), &frame);
    check(&input, 3, "SIMPLE_NODE_WRITE_START", |host| {
        run("out.osm.pbf", host)
    });
}

#[cfg(feature = "subset")]
#[test]
fn an_extract_of_several_regions_names_the_blob_it_could_not_read_again() {
    use pbfhogg::subset::{ExtractManyOptions, ExtractStrategy, Region, extract_many};

    let dir = crate::common::test_scratch();
    let input = dir.path().join("input.osm.pbf");
    let frame = write_nodes(&input);
    let region = || -> Region { "0,0,1,1".parse::<pbfhogg::geo::Bbox>().unwrap().into() };
    let run = |names: [&str; 2], host: &pbfhogg::host::Host| {
        extract_many(
            &input,
            &[region(), region()],
            pbfhogg::OutputSet::files(
                names.map(|name| dir.path().join(name)),
                pbfhogg::Overwrite::Refuse,
                &host.diagnostics,
            )?,
            &ExtractManyOptions {
                strategy: ExtractStrategy::Simple,
                ..ExtractManyOptions::default()
            },
            host,
        )
        .map(drop)
    };
    let whole = ["whole-a.osm.pbf", "whole-b.osm.pbf"];
    run(whole, &crate::common::test_host()).unwrap();
    for name in whole {
        assert_copied(&dir.path().join(name), &frame);
    }
    check(&input, 3, "MULTI_NODE_WRITE_START", |host| {
        run(["a.osm.pbf", "b.osm.pbf"], host)
    });
}

#[cfg(feature = "transform")]
#[test]
fn add_locations_to_ways_names_the_blob_it_could_not_read_again() {
    use pbfhogg::transform::{AddLocationsToWaysOptions, LocationIndex, add_locations_to_ways};

    let dir = crate::common::test_scratch();
    let input = dir.path().join("input.osm.pbf");
    crate::common::write_multi_block_test_pbf(
        &input,
        &crate::common::generate_nodes(10, 1),
        &crate::common::generate_ways(2, 100, 3, 1),
        &crate::common::generate_relations(2, 200, 2, 100),
        10,
    );
    check(&input, 3, "ALTW_PASS2_START", |host| {
        add_locations_to_ways(
            &input,
            crate::common::out(dir.path().join("out.osm.pbf")),
            crate::common::scratch_in(dir.path()),
            &AddLocationsToWaysOptions {
                index: LocationIndex::Sparse,
                ..AddLocationsToWaysOptions::default()
            },
            host,
        )
        .map(drop)
    });
}
