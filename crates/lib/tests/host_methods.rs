//! The public methods that take a `&Host`, and what a tripped token does to what
//! they hand out.
//!
//! An operation is a function, and `cancel` sweeps all of them. A method hands
//! out a value instead, and what cancellation means depends on the value: a
//! reader and a writer stop, while a pinned input and a scratch directory have no
//! token and are given whether or not it is tripped. So each has a test of its
//! own here.
//!
//! The source-policy rule `cancel_sweeps` finds the methods in the library and
//! wants each called in a test of this file, by its full path and in a statement
//! of the test's own body. `ElementIds::from_pbf` reads a whole file, and is swept
//! with the operations.

use std::path::{Path, PathBuf};

use pbfhogg::ErrorKind;
use pbfhogg::host::Host;

use crate::common::{self, generate_nodes, write_multi_block_test_pbf};

/// Several blobs, so that a reader has something left to read.
fn input(dir: &Path) -> PathBuf {
    let path = dir.join("in.osm.pbf");
    write_multi_block_test_pbf(&path, &generate_nodes(50, 1), &[], &[], 5);
    path
}

fn tripped() -> Host {
    let host = common::test_host();
    host.invocation.cancel();
    host
}

fn sealed() -> Host {
    let host = common::test_host();
    let outcome = host.invocation.seal();
    assert!(
        matches!(outcome, pbfhogg::host::SealOutcome::Sealed(_)),
        "{outcome:?}"
    );
    host
}

fn assert_cancelled<T>(result: pbfhogg::Result<T>) {
    let error = result.map(drop).expect_err("the token is tripped");
    assert!(error.is_cancelled(), "{error:?}");
}

fn assert_sealed<T>(result: pbfhogg::Result<T>) {
    let error = result.map(drop).expect_err("the invocation is sealed");
    assert!(matches!(error.kind(), ErrorKind::Sealed), "{error:?}");
}

/// The values of the host are gone, and its invocation knows.
fn assert_at_rest(host: &Host) {
    #[cfg(pbfhogg_test_hooks)]
    assert_eq!(
        host.invocation.capabilities(),
        pbfhogg::host::Capabilities::default()
    );
    #[cfg(not(pbfhogg_test_hooks))]
    let _ = host;
}

/// Opening reads the header, so a token tripped before it is noticed at once.
#[test]
fn an_element_reader_stops() {
    let dir = common::test_scratch();
    let path = input(dir.path());
    let host = common::test_host();
    let reader = pbfhogg::ElementReader::open_with(&path, false, &host).expect("open");
    host.invocation.cancel();
    assert_cancelled(reader.for_each(|_| {}));
    assert_at_rest(&host);
    assert_cancelled(pbfhogg::ElementReader::open_with(&path, false, &tripped()));
    assert_sealed(pbfhogg::ElementReader::open_with(&path, false, &sealed()));
}

/// Opening reads nothing. The next blob is the error, and then there is none.
#[test]
fn a_blob_reader_stops() {
    let dir = common::test_scratch();
    let path = input(dir.path());
    let host = common::test_host();
    let mut reader = pbfhogg::BlobReader::open_with(&path, false, &host).expect("open");
    reader.next().expect("the header").expect("the header");
    host.invocation.cancel();
    assert_cancelled(reader.next().expect("the refusal"));
    assert!(reader.next().is_none());
    drop(reader);
    assert_at_rest(&host);
    let mut late = pbfhogg::BlobReader::open_with(&path, false, &tripped()).expect("open");
    assert_cancelled(late.next().expect("the refusal"));
    assert_sealed(pbfhogg::BlobReader::open_with(&path, false, &sealed()));
}

#[test]
fn a_seekable_blob_reader_stops() {
    let dir = common::test_scratch();
    let path = input(dir.path());
    let host = common::test_host();
    let mut reader = pbfhogg::SeekableBlobReader::open_with(&path, &host).expect("open");
    let first = reader.next_header_skip_blob().expect("the header");
    first.expect("the header");
    host.invocation.cancel();
    assert_cancelled(reader.next_header_skip_blob().expect("the refusal"));
    assert!(reader.next_header_skip_blob().is_none());
    drop(reader);
    assert_at_rest(&host);
    assert_sealed(pbfhogg::SeekableBlobReader::open_with(&path, &sealed()));
}

/// A pin has no token: the operation that reads it asks its own host.
#[test]
fn an_input_is_pinned_under_a_tripped_token() {
    let dir = common::test_scratch();
    let path = input(dir.path());
    let host = tripped();
    let pin = pbfhogg::PinnedInput::pin(&path, &host).expect("pin");
    let source = pbfhogg::InputSource::from(&path);
    let same = pbfhogg::InputSource::pin(source, &host).expect("pin");
    let shared = pbfhogg::InputSource::pin(pbfhogg::InputSource::from(&pin), &host).expect("pin");
    for pin in [pin, same, shared] {
        assert_eq!(pin.path(), path);
        let reader = pbfhogg::ElementReader::open_with(&pin, false, &common::test_host());
        let mut nodes = 0;
        reader
            .expect("open")
            .for_each(|_| nodes += 1)
            .expect("read");
        assert_eq!(nodes, 50);
    }
    assert_at_rest(&host);
    assert_sealed(pbfhogg::PinnedInput::pin(&path, &sealed()));
    let source = pbfhogg::InputSource::from(&path);
    assert_sealed(pbfhogg::InputSource::pin(source, &sealed()));
}

/// Nor has a scratch directory, which goes when it is dropped.
#[test]
fn a_scratch_directory_is_made_under_a_tripped_token() {
    let dir = common::test_scratch();
    let host = tripped();
    let scratch = pbfhogg::scratch::RunScratch::create(dir.path(), &host).expect("scratch");
    assert!(scratch.path().is_dir());
    assert_eq!(scratch.path().parent(), Some(dir.path()));
    drop(scratch);
    assert_at_rest(&host);
    assert_sealed(pbfhogg::scratch::RunScratch::create(dir.path(), &sealed()));
    assert!(common::snapshot_dir(dir.path()).is_empty());
}

/// The next write is refused, and so is the publication, which asks the token
/// itself.
#[test]
fn a_staged_writer_stops_and_its_output_is_refused() {
    let dir = common::test_scratch();
    let path = dir.path().join("out.osm.pbf");
    let host = common::test_host();
    let output = common::out(&path).bind(&host.invocation).expect("bind");
    let header = pbfhogg::write::HeaderBuilder::new()
        .build()
        .expect("header");
    let mut writer = pbfhogg::BoundOutput::pbf_writer(
        &output,
        pbfhogg::Compression::None,
        &header,
        pbfhogg::OutputBackend::Buffered,
        &host,
    )
    .expect("writer");
    writer.write_primitive_block(&block()).expect("write");
    host.invocation.cancel();
    assert_cancelled(writer.write_primitive_block(&block()));
    drop(writer);
    assert_cancelled(output.publish());
    assert_at_rest(&host);
    assert!(common::snapshot_dir(dir.path()).is_empty());
}

/// A writer that is given a path writes there and nowhere else, so what it has
/// written stays.
#[test]
fn a_writer_to_a_path_stops_and_leaves_its_file() {
    let dir = common::test_scratch();
    let path = dir.path().join("out.osm.pbf");
    let host = common::test_host();
    let header = pbfhogg::write::HeaderBuilder::new()
        .build()
        .expect("header");
    let none = pbfhogg::Compression::None;
    let mut writer =
        pbfhogg::write::PbfWriter::to_path_with(&path, none, &header, &host).expect("writer");
    writer.write_primitive_block(&block()).expect("write");
    host.invocation.cancel();
    assert_cancelled(writer.write_primitive_block(&block()));
    drop(writer);
    assert_at_rest(&host);
    assert!(path.is_file());
    assert_sealed(pbfhogg::write::PbfWriter::to_path_with(
        &path,
        none,
        &header,
        &sealed(),
    ));
}

fn block() -> Vec<u8> {
    let nodes = generate_nodes(5, 1);
    common::encode_fixture_blocks(&nodes, &[], &[], None).swap_remove(0)
}
