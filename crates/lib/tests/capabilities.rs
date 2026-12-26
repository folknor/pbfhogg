//! The invocation's capabilities at rest: every public entry holds a call
//! guard for its extent, every value that can record outside a public call
//! holds a permit, every value of a census kind issued to the caller holds a
//! ticket, and nothing else does. At rest (no call in
//! progress) a live permit is therefore always accounted for by a live
//! ticket, so a seal can never find permits it cannot attribute.
//!
//! Read through the `test-hooks` accessor `Invocation::capabilities`.

#![allow(clippy::unwrap_used)]

use std::io::{Read, Write};
use std::sync::mpsc;

use pbfhogg::host::{Capabilities, Invocation};

/// At rest: no guard, and any permit is attributable to an issued value.
fn assert_quiescent(invocation: &Invocation) -> Capabilities {
    let c = invocation.capabilities();
    assert_eq!(c.guards, 0, "no call is in progress: {c:?}");
    assert!(!c.saturated, "{c:?}");
    assert!(
        c.permits == 0 || c.session + c.writer + c.output + c.buffer > 0,
        "a permit with nothing issued to account for it: {c:?}"
    );
    c
}

fn base_bytes() -> Vec<u8> {
    let dir = crate::common::test_scratch();
    let path = dir.path().join("base.osm.pbf");
    crate::common::write_base_pbf(&path);
    std::fs::read(path).unwrap()
}

/// A caller's stream: small reads, and every read off the thread that built
/// it parks until released, so the block iterator's background pipeline
/// blocks in the caller's `read`.
struct ParkingRead {
    bytes: std::io::Cursor<Vec<u8>>,
    owner: std::thread::ThreadId,
    parked: mpsc::SyncSender<()>,
    release: std::sync::Arc<std::sync::Mutex<mpsc::Receiver<()>>>,
    released: bool,
}

impl Read for ParkingRead {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        if !self.released && std::thread::current().id() != self.owner {
            self.parked.try_send(()).ok();
            let release = self
                .release
                .lock()
                .map_err(|_| std::io::Error::other("poisoned"))?;
            release.recv().ok();
            self.released = true;
        }
        let n = buf.len().min(64);
        self.bytes.read(&mut buf[..n])
    }
}

/// The bound over a parked-reader scenario, armed first: the iterator's
/// join of its pipeline thread after the release is otherwise unbounded.
fn hang_bound() -> pbfhogg_test_scratch::HangBound {
    pbfhogg_test_scratch::HangBound::arm(
        pbfhogg::TEST_HANG_BOUND,
        pbfhogg::TEST_HANG_REPORT_GRACE,
        "the released pipeline did not end",
    )
}

/// Release the caller's reader before dropping an iterator that joins it.
/// Declaration order cannot provide this during an assertion's unwind.
struct ReleasedBeforeJoin<T> {
    release: Option<mpsc::Sender<()>>,
    joined: T,
}

impl<T> ReleasedBeforeJoin<T> {
    fn release(&mut self) {
        if let Some(release) = self.release.take() {
            let _sent = release.send(());
        }
    }
}

impl<T> Drop for ReleasedBeforeJoin<T> {
    fn drop(&mut self) {
        self.release();
    }
}

/// A block iterator held by the caller while its pipeline is blocked in the
/// caller's stream holds the pipeline's permit and its session ticket, and
/// no call guard. Exhausted, it holds the ticket and no permit; its blocks,
/// kept past the end of the pipeline, hold the pool's permit and one buffer
/// ticket each until they are dropped.
#[test]
fn a_block_iterator_blocked_on_the_callers_stream() {
    let _bound = hang_bound();
    let invocation = Invocation::new();
    let (parked_tx, parked_rx) = mpsc::sync_channel(1);
    let (release_tx, release_rx) = mpsc::channel();
    let stream = ParkingRead {
        bytes: std::io::Cursor::new(base_bytes()),
        owner: std::thread::current().id(),
        parked: parked_tx,
        release: std::sync::Arc::new(std::sync::Mutex::new(release_rx)),
        released: false,
    };
    let blocks = pbfhogg::ElementReader::new(stream)
        .unwrap()
        .invocation(invocation.clone())
        .into_blocks_pipelined()
        .unwrap();
    let mut guarded = ReleasedBeforeJoin {
        release: Some(release_tx),
        joined: blocks,
    };
    parked_rx
        .recv_timeout(pbfhogg::TEST_OBSERVE_BOUND)
        .expect("the pipeline reached the caller's stream");
    let held = assert_quiescent(&invocation);
    assert!(held.permits >= 1, "{held:?}");
    assert_eq!((held.session, held.buffer), (1, 0), "{held:?}");

    guarded.release();
    let blocks = &mut guarded.joined;
    let kept: Vec<_> = blocks.by_ref().map(Result::unwrap).collect();
    assert!(!kept.is_empty());
    assert!(blocks.next().is_none());
    let finished = assert_quiescent(&invocation);
    assert_eq!(finished.session, 1);
    assert_eq!(finished.buffer, kept.len() as u64, "{finished:?}");
    assert_eq!(finished.permits, 1, "the pool's permit only: {finished:?}");

    drop(kept);
    let exhausted = assert_quiescent(&invocation);
    assert_eq!(
        (exhausted.permits, exhausted.session, exhausted.buffer),
        (0, 1, 0),
        "an exhausted iterator records nothing more: {exhausted:?}"
    );
    drop(guarded);
    assert_eq!(invocation.capabilities(), Capabilities::default());
}

/// The payload of the one unwind this test means to catch, so a setup
/// failure or a missed park cannot pass for it.
struct DeliberateUnwind;

#[test]
fn a_parked_reader_is_released_during_unwind() {
    let _bound = hang_bound();
    let invocation = Invocation::new();
    // Setup and the park observation run outside `catch_unwind`: their
    // failures fail the test, and the guard still releases the reader
    // before its join while they unwind.
    let (parked_tx, parked_rx) = mpsc::sync_channel(1);
    let (release_tx, release_rx) = mpsc::channel();
    let stream = ParkingRead {
        bytes: std::io::Cursor::new(base_bytes()),
        owner: std::thread::current().id(),
        parked: parked_tx,
        release: std::sync::Arc::new(std::sync::Mutex::new(release_rx)),
        released: false,
    };
    let blocks = pbfhogg::ElementReader::new(stream)
        .expect("reader")
        .invocation(invocation.clone())
        .into_blocks_pipelined()
        .expect("pipeline");
    let guarded = ReleasedBeforeJoin {
        release: Some(release_tx),
        joined: blocks,
    };
    parked_rx
        .recv_timeout(pbfhogg::TEST_OBSERVE_BOUND)
        .expect("the pipeline reached the caller's stream");
    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(move || {
        let _guarded = guarded;
        std::panic::resume_unwind(Box::new(DeliberateUnwind));
    }));
    match result {
        Err(payload) if payload.is::<DeliberateUnwind>() => {}
        Err(payload) => std::panic::resume_unwind(payload),
        Ok(()) => unreachable!("the closure always unwinds"),
    }
    assert_eq!(invocation.capabilities(), Capabilities::default());
}

/// A block handed to a block callback is issued: kept past the call, it
/// keeps the pool's permit and its buffer ticket. Elements lent by
/// `for_each_pipelined` issue nothing.
#[test]
fn blocks_kept_from_a_callback_are_issued() {
    let dir = crate::common::test_scratch();
    let path = dir.path().join("base.osm.pbf");
    crate::common::write_base_pbf(&path);
    let invocation = Invocation::new();
    let mut kept = Vec::new();
    pbfhogg::ElementReader::from_path(&path)
        .unwrap()
        .invocation(invocation.clone())
        .for_each_block_pipelined(|block| {
            kept.push(block);
            Ok(())
        })
        .unwrap();
    let c = assert_quiescent(&invocation);
    assert_eq!((c.buffer, c.permits), (kept.len() as u64, 1), "{c:?}");
    drop(kept);
    assert_eq!(invocation.capabilities(), Capabilities::default());

    let mut elements = 0_u64;
    pbfhogg::ElementReader::from_path(&path)
        .unwrap()
        .invocation(invocation.clone())
        .for_each_pipelined(|_| elements += 1)
        .unwrap();
    assert!(elements > 0);
    assert_eq!(invocation.capabilities(), Capabilities::default());
}

/// A seal while kept blocks are alive reports them as outstanding buffers
/// and seals nothing; once they are dropped, a retry seals. After that the
/// invocation admits nothing.
#[test]
fn an_outstanding_buffer_released_then_sealed() {
    use pbfhogg::host::SealOutcome;
    let dir = crate::common::test_scratch();
    let path = dir.path().join("base.osm.pbf");
    crate::common::write_base_pbf(&path);
    let invocation = Invocation::new();
    let mut kept = Vec::new();
    pbfhogg::ElementReader::from_path(&path)
        .unwrap()
        .invocation(invocation.clone())
        .for_each_block_pipelined(|block| {
            kept.push(block);
            Ok(())
        })
        .unwrap();
    match invocation.seal() {
        SealOutcome::Outstanding(census) => {
            let mut held = Vec::new();
            census.for_each_held(|kind, n| held.push((kind, n)));
            assert_eq!(held, [("buffer", kept.len() as u64)]);
        }
        other => panic!("kept blocks are outstanding: {other:?}"),
    }
    assert!(
        pbfhogg::ElementReader::from_path(&path)
            .unwrap()
            .invocation(invocation.clone())
            .for_each_pipelined(|_| {})
            .is_ok(),
        "an outstanding seal closes nothing"
    );
    drop(kept);
    let SealOutcome::Sealed(snapshot) = invocation.seal() else {
        panic!("released, the retry seals");
    };
    let mut counted = 0;
    invocation.for_each_counter(|name, value| {
        assert_eq!(snapshot.get(name), Some(value), "{name} is final");
        counted += 1;
    });
    assert_eq!(snapshot.len(), counted);
    let refused = pbfhogg::ElementReader::from_path(&path)
        .unwrap()
        .invocation(invocation.clone())
        .for_each_pipelined(|_| {})
        .unwrap_err();
    assert!(
        matches!(refused.kind(), pbfhogg::ErrorKind::Sealed),
        "{refused}"
    );
    assert_eq!(invocation.capabilities(), Capabilities::default());
}

/// A caller's `Write` wrapping an issued writer.
struct Adapter {
    _inner: pbfhogg::write::PbfWriter<Vec<u8>>,
}

impl Write for Adapter {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        Ok(buf.len())
    }
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

/// Two issued writers, one inside the other, are two values in the census.
/// Consuming the outer one retires its permit and ticket only; the inner
/// one, moved out through the caller's wrapper, keeps its own.
#[test]
fn a_writer_nested_in_a_callers_writer_is_counted_once_each() {
    let invocation = Invocation::new();
    let compression = pbfhogg::Compression::None;
    let inner =
        pbfhogg::write::PbfWriter::new_in(Vec::new(), compression, invocation.clone()).unwrap();
    let outer = pbfhogg::write::PbfWriter::new_in(
        Adapter { _inner: inner },
        compression,
        invocation.clone(),
    )
    .unwrap();
    let both = assert_quiescent(&invocation);
    assert_eq!((both.writer, both.permits), (2, 2), "{both:?}");
    let adapter = outer.into_inner().unwrap();
    let one = assert_quiescent(&invocation);
    assert_eq!((one.writer, one.permits), (1, 1), "{one:?}");
    drop(adapter);
    assert_eq!(invocation.capabilities(), Capabilities::default());
}

/// A bound output is issued at `bind` and keeps one ticket however it is
/// passed around; a command handed it consumes it. Dropped after a cancel,
/// it was decided by the cancel before its permit and ticket retired.
#[test]
fn bound_outputs_are_issued_once() {
    let dir = crate::common::test_scratch();
    let input = dir.path().join("base.osm.pbf");
    crate::common::write_base_pbf(&input);
    let invocation = Invocation::new();
    let host = pbfhogg::host::Host {
        invocation: invocation.clone(),
        ..crate::common::test_host()
    };

    let bound = crate::common::out(dir.path().join("sorted.osm.pbf"))
        .bind(&invocation)
        .unwrap();
    let c = assert_quiescent(&invocation);
    assert_eq!((c.output, c.permits), (1, 1), "{c:?}");
    pbfhogg::transform::sort(&input, bound, &Default::default(), &host).unwrap();
    assert_eq!(invocation.capabilities(), Capabilities::default());

    let pending = crate::common::out(dir.path().join("never.osm.pbf"))
        .bind(&invocation)
        .unwrap();
    let _outcome = invocation.cancel();
    let mut decided = 0;
    invocation.for_each_publication(|row| {
        if row.decision() == pbfhogg::Decision::RefusedCancelled
            && row
                .members()
                .iter()
                .any(|m| m.destination().ends_with("never.osm.pbf"))
        {
            decided += 1;
        }
    });
    assert_eq!(decided, 1, "decided while its owner is still held");
    let c = assert_quiescent(&invocation);
    assert_eq!((c.output, c.permits), (1, 1), "{c:?}");
    drop(pending);
    assert_eq!(invocation.capabilities(), Capabilities::default());
}

/// A found element is not of a census kind: it owns its block, whose buffer is
/// no pool's, and records nothing, so it holds neither a permit nor a ticket and
/// no seal waits for it. The writer shows that the invocation counts what does.
#[cfg(feature = "inspect")]
#[test]
fn a_found_element_is_not_issued() {
    let dir = crate::common::test_scratch();
    let path = dir.path().join("base.osm.pbf");
    crate::common::write_base_pbf(&path);
    let host = crate::common::test_host();
    let invocation = host.invocation.clone();
    let found =
        pbfhogg::inspect::find_element(&path, "n1".parse().unwrap(), &Default::default(), &host)
            .unwrap()
            .expect("node 1 is there");
    assert_eq!(invocation.capabilities(), Capabilities::default());

    let writer = pbfhogg::write::PbfWriter::new_in(
        Vec::new(),
        pbfhogg::Compression::None,
        invocation.clone(),
    )
    .unwrap();
    let c = assert_quiescent(&invocation);
    assert_eq!((c.writer, c.permits), (1, 1), "{c:?}");
    drop(writer);
    assert_eq!(invocation.capabilities(), Capabilities::default());
    drop(found);
    assert_eq!(invocation.capabilities(), Capabilities::default());
}
