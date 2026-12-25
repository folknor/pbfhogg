//! In-process host isolation has no CLI expression, so these tests call the
//! hidden command entries as well as the public host API.
use crate::fifo_capture;

use pbfhogg::host::{ProcessActions, Resources};
use pbfhogg::process::FdReservation;
use std::sync::{
    Arc,
    atomic::{AtomicUsize, Ordering::Relaxed},
};

/// Counts requests and grants from an admitted heavy ticket, since the
/// test's external join needs a heavy grant.
struct Actions {
    fd: AtomicUsize,
    ticket: Arc<crate::common::FdTicket>,
}
impl ProcessActions for Actions {
    fn fd_allowance(&self, wanted: u64) -> FdReservation {
        self.fd.fetch_add(1, Relaxed);
        self.ticket.fd_allowance(wanted)
    }
}
/// The bound over a scenario whose scoped threads wait on another party (a
/// rendezvous, a test-owned reader). Scopes whose threads only run an
/// operation each, waiting on nothing the test or a sibling supplies, carry
/// none: a scoped run is then no different from a run on the test thread.
fn hang_bound(label: &'static str) -> pbfhogg_test_scratch::HangBound {
    pbfhogg_test_scratch::HangBound::arm(
        pbfhogg::TEST_HANG_BOUND,
        pbfhogg::TEST_HANG_REPORT_GRACE,
        label,
    )
}
fn input(dir: &std::path::Path) -> std::path::PathBuf {
    let path = dir.join("base.osm.pbf");
    crate::common::write_base_pbf(&path);
    path
}
#[test]
fn process_actions_fire_once_at_each_hook_site() {
    crate::common::with_heavy_ticket(1, "process_actions_fire_once_at_each_hook_site", |ticket| {
        let dir = crate::common::test_scratch();
        let base = input(dir.path());
        let actions = Arc::new(Actions {
            fd: AtomicUsize::new(0),
            ticket: Arc::clone(ticket),
        });
        let mut host = crate::common::test_host();
        host.process = Arc::clone(&actions) as Arc<dyn ProcessActions>;
        let overrides = pbfhogg::HeaderOverrides::default();
        let clean = pbfhogg::CleanAttrs {
            version: true,
            ..Default::default()
        };
        pbfhogg::cat::cat(
            &[&base],
            crate::common::out(dir.path().join("clean.pbf")),
            None,
            &clean,
            &Default::default(),
            &overrides,
            &host,
        )
        .expect("cat clean");
        // cat asks for one descriptor per pinned input before pinning them.
        assert_eq!(actions.fd.load(Relaxed), 1);
        actions.fd.store(0, Relaxed);
        external_join(
            &base,
            &dir.path().join("external.pbf"),
            &host,
            crate::common::scratch_in(dir.path()),
        )
        .expect("external");
        assert_eq!(actions.fd.load(Relaxed), 1);
        actions.fd.store(0, Relaxed);
        pbfhogg::cat::cat(
            &[&base],
            crate::common::out(dir.path().join("cat.pbf")),
            None,
            &Default::default(),
            &Default::default(),
            &overrides,
            &host,
        )
        .expect("cat");
        assert_eq!(actions.fd.load(Relaxed), 1);
    });
}
struct CountingResources(AtomicUsize);
impl Resources for CountingResources {
    fn parallelism(&self) -> Option<std::num::NonZeroUsize> {
        self.0.fetch_add(1, Relaxed);
        crate::common::fixed_resources().parallelism()
    }
    fn memory_available(&self) -> Option<u64> {
        crate::common::fixed_resources().memory_available()
    }
}
#[test]
fn resources_provider_is_consulted() {
    let dir = crate::common::test_scratch();
    let base = input(dir.path());
    let resources = Arc::new(CountingResources(AtomicUsize::new(0)));
    let mut host = crate::common::test_host();
    host.resources = Arc::clone(&resources) as Arc<dyn Resources>;
    pbfhogg::repack::repack(
        &base,
        crate::common::out(dir.path().join("repack.pbf")),
        pbfhogg::block_builder::DEFAULT_ELEMENT_CAP,
        &Default::default(),
        &Default::default(),
        &host,
    )
    .expect("repack");
    assert!(resources.0.load(Relaxed) > 0);
}

#[derive(Default)]
struct Recording(std::sync::Mutex<Vec<(String, String)>>);
impl pbfhogg::host::DiagnosticSink for Recording {
    fn event(&self, event: &pbfhogg::host::Event<'_>) {
        self.0
            .lock()
            .expect("sink")
            .push((event.key.to_owned(), event.args.to_string()));
    }
}
#[test]
fn diagnostics_are_per_run() {
    std::thread::scope(|scope| {
        for count in [3, 5] {
            scope.spawn(move || {
                let dir = crate::common::test_scratch();
                let raw = dir.path().join("raw.pbf");
                let indexed = dir.path().join("indexed.pbf");
                let nodes: Vec<_> = (1..=count)
                    .map(|id| crate::common::TestNode {
                        id,
                        lat: 0,
                        lon: 0,
                        tags: vec![],
                        meta: None,
                    })
                    .collect();
                crate::common::write_multi_block_test_pbf(&raw, &nodes, &[], &[], 1);
                let mut host = crate::common::test_host();
                pbfhogg::cat::cat(
                    &[&raw],
                    crate::common::out(&indexed),
                    None,
                    &Default::default(),
                    &Default::default(),
                    &Default::default(),
                    &host,
                )
                .expect("index");
                let sink = Arc::new(Recording::default());
                host.diagnostics = pbfhogg::host::Diagnostics::new(
                    Arc::clone(&sink) as Arc<dyn pbfhogg::host::DiagnosticSink>
                );
                pbfhogg::sort::sort(
                    &indexed,
                    crate::common::out(dir.path().join("sorted.pbf")),
                    &Default::default(),
                    &Default::default(),
                    &host,
                )
                .expect("sort");
                let lines: Vec<_> = sink
                    .0
                    .lock()
                    .expect("sink")
                    .iter()
                    .filter(|(key, _)| key == "sort.indexed")
                    .map(|(_, text)| text.clone())
                    .collect();
                assert_eq!(lines, [format!("  {count} OSMData blobs indexed")]);
            });
        }
    });
}
/// The value `invocation` holds for counter `name`.
fn counter(invocation: &pbfhogg::host::Invocation, name: &str) -> u64 {
    let mut found = None;
    invocation.for_each_counter(|n, value| {
        if n == name {
            found = Some(value);
        }
    });
    found.unwrap_or_else(|| panic!("no counter named {name}"))
}

/// A reader opened under a host evicts its input only under
/// `PageCachePolicy::Evict`, and every eviction it asks for counts into the
/// host's invocation as `fadvise_input_evictions`: none under `Keep`.
#[cfg(target_os = "linux")]
#[test]
fn input_evictions_follow_the_page_cache_policy() {
    use pbfhogg::host::PageCachePolicy;
    let dir = crate::common::test_scratch();
    let base = input(dir.path());
    let mut counted = Vec::new();
    for policy in [PageCachePolicy::Keep, PageCachePolicy::Evict] {
        let mut host = crate::common::test_host();
        host.page_cache = policy;
        host.invocation = pbfhogg::host::Invocation::new();
        let mut elements = 0_u64;
        pbfhogg::ElementReader::open_with(&base, false, &host)
            .expect("open")
            .for_each(|_| elements += 1)
            .expect("read");
        assert!(elements > 0);
        counted.push(counter(&host.invocation, "fadvise_input_evictions"));
    }
    assert_eq!(counted[0], 0, "Keep evicted: {counted:?}");
    assert!(counted[1] > 0, "Evict asked for no eviction: {counted:?}");
}

/// Scratch eviction is library scratch management (ADR-0016), so it runs
/// whatever the page-cache policy and never counts as an input eviction.
/// Under `Keep`, an external join drops every scratch byte it reads back:
/// each ID extent after its last stage 2 read, each slot bucket once stage 2 has
/// written it back and again after stage 3 loads it. Every advice the
/// invocation counts in `fadvise_scratch_evictions` is one of those three
/// stage counters' (a completed run; a failed stage emits no stage counters
/// though the advice it issued still counts), so a site that stops evicting,
/// or a new uncounted one, fails here.
#[cfg(target_os = "linux")]
#[test]
fn external_join_evicts_its_scratch_and_no_input() {
    crate::common::with_heavy_ticket(
        1,
        "external_join_evicts_its_scratch_and_no_input",
        |ticket| {
            let dir = crate::common::test_scratch();
            let base = input(dir.path());
            let sink = Arc::new(RecordingSink::default());
            let mut host = crate::common::heavy_host(ticket);
            host.page_cache = pbfhogg::host::PageCachePolicy::Keep;
            host.invocation = pbfhogg::host::Invocation::with_sink(
                Arc::clone(&sink) as Arc<dyn pbfhogg::debug::InstrumentSink>
            );
            run_external_join(
                &base,
                &dir.path().join("external.pbf"),
                &host,
                crate::common::scratch_in(dir.path()),
            )
            .expect("external join");

            let samples = sink.counters.lock().expect("sink").clone();
            // Stage-end counters are emitted once each; a second sample would hide
            // behind any last-value reading.
            let emitted = |name: &str| -> u64 {
                let values: Vec<i64> = samples
                    .iter()
                    .filter(|(n, _)| n == name)
                    .map(|&(_, v)| v)
                    .collect();
                assert_eq!(values.len(), 1, "{name} emitted {values:?}");
                u64::try_from(values[0]).expect("non-negative")
            };
            let request_files = emitted("extjoin_total_id_shard_files");
            let request_extents = emitted("s2_fadvise_calls");
            assert!(request_files > 0);
            assert!(request_files <= emitted("extjoin_num_shard_workers"));
            assert_eq!(emitted("s2_open_calls"), request_files);
            assert_eq!(emitted("s2_stat_calls"), 0);
            assert_eq!(emitted("s2_request_preads"), request_extents);
            let slot_written = emitted("s2_slot_fadvise_calls");
            let slot_read = emitted("s3_fadvise_calls");
            let slot_bytes = emitted("s2_slot_bytes_written");

            assert!(request_extents > 0, "no ID extent advised away");
            assert_eq!(
                emitted("s2_fadvise_bytes"),
                emitted("s1a_id_shard_bytes_written"),
                "every request byte written is advised away after readback"
            );
            assert!(emitted("s2_fadvise_bytes") > 0);
            assert_eq!(slot_written, emitted("extjoin_slot_bucket_count"));
            assert!(slot_bytes > 0, "the fixture resolves no location");
            assert_eq!(emitted("s2_slot_fadvise_bytes"), slot_bytes);
            assert_eq!(slot_read, emitted("extjoin_slot_buckets_nonempty"));
            assert!(slot_read > 0);
            assert_eq!(emitted("s3_fadvise_bytes"), slot_bytes);
            assert_eq!(
                counter(&host.invocation, "fadvise_scratch_evictions"),
                request_extents + slot_written + slot_read,
                "an eviction no stage counter accounts for"
            );
            assert_eq!(counter(&host.invocation, "fadvise_input_evictions"), 0);
        },
    );
}

/// Each run's counters are its own invocation's: two runs at once, on inputs
/// of different sizes, each count exactly their own output, and a second run
/// under the same token adds into the same totals. When these were
/// process-global statics, the concurrent pair saw each other's bytes.
#[test]
fn counters_are_per_invocation() {
    let sizes: Vec<(pbfhogg::host::Invocation, u64)> = std::thread::scope(|scope| {
        let runs: Vec<_> = [3_i64, 40]
            .into_iter()
            .map(|count| {
                scope.spawn(move || {
                    let dir = crate::common::test_scratch();
                    let raw = dir.path().join("raw.pbf");
                    let nodes: Vec<_> = (1..=count)
                        .map(|id| crate::common::TestNode {
                            id,
                            lat: 0,
                            lon: 0,
                            tags: vec![],
                            meta: None,
                        })
                        .collect();
                    crate::common::write_multi_block_test_pbf(&raw, &nodes, &[], &[], 1);
                    let host = crate::common::test_host();
                    let out = dir.path().join("indexed.pbf");
                    pbfhogg::cat::cat(
                        &[&raw],
                        crate::common::out(&out),
                        None,
                        &Default::default(),
                        &Default::default(),
                        &Default::default(),
                        &host,
                    )
                    .expect("cat");
                    let size = std::fs::metadata(&out).expect("output").len();
                    (host.invocation, size)
                })
            })
            .collect();
        runs.into_iter()
            .map(|run| run.join().expect("run"))
            .collect()
    });
    assert_ne!(
        sizes[0].1, sizes[1].1,
        "the two outputs must differ to tell them apart"
    );
    for (invocation, size) in &sizes {
        assert_eq!(counter(invocation, "writer_bytes_written"), *size);
        assert!(counter(invocation, "writer_sync_all_calls") > 0);
    }

    // A second run under the same token is the same invocation.
    let dir = crate::common::test_scratch();
    let base = input(dir.path());
    let mut host = crate::common::test_host();
    let first = crate::common::out(dir.path().join("first.pbf"));
    let second = crate::common::out(dir.path().join("second.pbf"));
    host.invocation = sizes[0].0.clone();
    let before = counter(&host.invocation, "writer_bytes_written");
    for output in [first, second] {
        pbfhogg::cat::cat(
            &[&base],
            output,
            None,
            &Default::default(),
            &Default::default(),
            &Default::default(),
            &host,
        )
        .expect("cat");
    }
    let total = std::fs::metadata(dir.path().join("first.pbf"))
        .expect("first")
        .len()
        + std::fs::metadata(dir.path().join("second.pbf"))
            .expect("second")
            .len();
    assert_eq!(
        counter(&host.invocation, "writer_bytes_written") - before,
        total
    );
}

/// A sink that records what its invocation emitted.
#[derive(Default)]
struct RecordingSink {
    markers: std::sync::Mutex<Vec<String>>,
    counters: std::sync::Mutex<Vec<(String, i64)>>,
}
impl pbfhogg::debug::InstrumentSink for RecordingSink {
    fn marker(&self, name: &str) {
        self.markers.lock().expect("sink").push(name.to_owned());
    }
    fn counter(&self, name: &str, value: i64) {
        self.counters
            .lock()
            .expect("sink")
            .push((name.to_owned(), value));
    }
}

/// Run cat over a fresh input of `count` nodes under `invocation`, then the
/// end-of-invocation emitters, as the CLI does; returns the output size.
fn instrumented_cat(count: i64, invocation: pbfhogg::host::Invocation) -> u64 {
    let dir = crate::common::test_scratch();
    let raw = dir.path().join("raw.pbf");
    let nodes: Vec<_> = (1..=count)
        .map(|id| crate::common::TestNode {
            id,
            lat: 0,
            lon: 0,
            tags: vec![],
            meta: None,
        })
        .collect();
    crate::common::write_multi_block_test_pbf(&raw, &nodes, &[], &[], 1);
    let mut host = crate::common::test_host();
    host.invocation = invocation;
    let out = dir.path().join("indexed.pbf");
    pbfhogg::cat::cat(
        &[&raw],
        crate::common::out(&out),
        None,
        &Default::default(),
        &Default::default(),
        &Default::default(),
        &host,
    )
    .expect("cat");
    pbfhogg::write::emit_writer_counters(&host.invocation);
    pbfhogg::read::emit_read_counters(&host.invocation);
    std::fs::metadata(&out).expect("output").len()
}

/// Each invocation's markers and counters reach its own sink and no other:
/// two concurrent runs, each sink sees its run's markers and its run's
/// `writer_bytes_written`.
#[test]
fn instrumentation_reaches_only_the_invocations_own_sink() {
    let results: Vec<(Arc<RecordingSink>, u64)> = std::thread::scope(|scope| {
        let runs: Vec<_> = [3_i64, 40]
            .into_iter()
            .map(|count| {
                scope.spawn(move || {
                    let sink = Arc::new(RecordingSink::default());
                    let invocation = pbfhogg::host::Invocation::with_sink(
                        Arc::clone(&sink) as Arc<dyn pbfhogg::debug::InstrumentSink>
                    );
                    let size = instrumented_cat(count, invocation);
                    (sink, size)
                })
            })
            .collect();
        runs.into_iter()
            .map(|run| run.join().expect("run"))
            .collect()
    });
    for (sink, size) in &results {
        let markers = sink.markers.lock().expect("sink");
        assert_eq!(
            markers.iter().filter(|m| *m == "CAT_SCAN_START").count(),
            1,
            "{markers:?}"
        );
        let counters = sink.counters.lock().expect("sink");
        let written: Vec<i64> = counters
            .iter()
            .filter(|(name, _)| name == "writer_bytes_written")
            .map(|(_, value)| *value)
            .collect();
        assert_eq!(written, [i64::try_from(*size).expect("size")]);
    }
}

/// Two concurrent calls write one real FIFO through their own `CallSink`s
/// beside the untagged process stream: every line is whole, at most 512
/// bytes, carries its own call's tag, and each call's stream holds its own
/// markers and its own `writer_bytes_written`. A 512-byte tagged line goes
/// out; a 513-byte one does not.
#[cfg(unix)]
#[test]
fn call_sinks_share_one_fifo_and_keep_their_lines_apart() {
    use pbfhogg::debug::{CallId, InstrumentSink, MarkerFifo};
    // The FIFO writes never block (a full FIFO drops the line), but the
    // capture's reader thread is released and joined by the test, in
    // `finish` or on drop; armed first, the bound covers that join.
    let _hang = hang_bound("the FIFO capture did not end");
    let dir = crate::common::test_scratch();
    let drain = fifo_capture::FifoCapture::new(dir.path());
    let fifo = MarkerFifo::open(&drain.path).expect("write end");
    let start = fifo.now_us();
    fifo.marker("PROCESS_START");
    let sizes: Vec<(String, u64, (usize, u64))> = std::thread::scope(|scope| {
        let runs: Vec<_> = [("small", 3_i64), ("large", 40)]
            .into_iter()
            .map(|(id, count)| {
                let sink = fifo
                    .call(CallId::new(id).expect("call id"))
                    .expect("a fresh id");
                scope.spawn(move || {
                    let invocation = pbfhogg::host::Invocation::with_call_sink(sink, None);
                    let size = instrumented_cat(count, invocation.clone());
                    let pbfhogg::host::SealOutcome::Sealed(snapshot) = invocation.seal() else {
                        panic!("{id}: nothing of the run is left to hold it open");
                    };
                    let account = invocation.stream_account().expect("a call sink");
                    assert_eq!(account.state, pbfhogg::debug::StreamState::Sealed, "{id}");
                    (id.to_owned(), size, (snapshot.len(), account.drops))
                })
            })
            .collect();
        runs.into_iter()
            .map(|run| run.join().expect("run"))
            .collect()
    });
    let reissued = fifo
        .call(CallId::new("small").expect("call id"))
        .err()
        .expect("an id is issued once");
    assert!(
        matches!(reissued.kind(), pbfhogg::ErrorKind::InvalidArgument { .. })
            && reissued.to_string().contains("already issued"),
        "{reissued}"
    );
    let edge_whole = write_edge_lines(&fifo);
    assert!(fifo.now_us() >= start, "the clock is monotonic");
    drop(fifo);

    let text = drain.finish();
    let lines: Vec<&str> = text.lines().collect();
    assert!(text.ends_with('\n'), "no fragment");
    for line in &lines {
        assert!(line.len() < 512, "line over budget: {}", line.len());
    }
    assert!(
        lines
            .iter()
            .any(|l| l.ends_with(" PROCESS_START") && !l.contains('%'))
    );
    assert!(
        !edge_whole
            || lines
                .iter()
                .any(|l| l.contains(" %eeee") && l.ends_with('n') && l.len() == 511),
        "the 512-byte tagged line, newline included, goes out whole"
    );
    assert!(
        !lines.iter().any(|l| l.ends_with('o')),
        "513 bytes must drop"
    );
    for (id, size, sealed) in &sizes {
        assert_own_sealed_stream(&lines, id, *size, *sealed);
    }
}

/// Write a 512-byte and a 513-byte tagged line on a call of 64-byte id;
/// whether nothing but the 513-byte lines was dropped.
#[cfg(unix)]
fn write_edge_lines(fifo: &pbfhogg::debug::MarkerFifo) -> bool {
    use pbfhogg::debug::{CallId, InstrumentSink};
    let edge = fifo
        .call(CallId::new(&"e".repeat(64)).expect("call id"))
        .expect("a fresh id");
    // The width of the timestamp the line will carry: retry if the clock
    // crossed a power of ten between sizing and emitting (that attempt's
    // line is 513 bytes and dropped).
    let mut attempts = 0;
    for _ in 0..5 {
        attempts += 1;
        let before = fifo.now_us();
        let fixed = format!("{before} %{} \n", edge.id().as_str()).len();
        edge.marker(&"n".repeat(512 - fixed));
        edge.marker(&"o".repeat(513 - fixed));
        if fifo.now_us().to_string().len() == before.to_string().len() {
            break;
        }
    }
    // Each attempt drops its 513-byte line; any further drop was a full
    // FIFO, which can take the 512-byte line too.
    edge.account().drops == attempts
}

/// Call `id`'s stream holds its own markers and `writer_bytes_written`, and
/// the seal ended it: every snapshot counter as a sealing emission, then the
/// terminal record, last, with no ordinary record after sealing began.
/// `sealed` is the snapshot's size and the account's drops; with drops
/// counted (the FIFO filled), only what no drop excuses is checked.
fn assert_own_sealed_stream(lines: &[&str], id: &str, size: u64, sealed: (usize, u64)) {
    let (sealed, drops) = sealed;
    let tag = format!(" %{id} ");
    let mine: Vec<&str> = lines
        .iter()
        .filter_map(|l| l.split_once(&tag).map(|(_, body)| body))
        .collect();
    let scans = mine.iter().filter(|b| **b == "CAT_SCAN_START").count();
    let written: Vec<&str> = mine
        .iter()
        .filter_map(|b| b.strip_prefix("@writer_bytes_written="))
        .collect();
    if drops == 0 {
        assert_eq!(scans, 1, "{id}: {mine:?}");
        assert_eq!(written, [size.to_string()], "{id}");
    } else {
        assert!(scans <= 1, "{id}: {mine:?}");
        assert!(written.iter().all(|w| *w == size.to_string()), "{id}");
    }
    // Whatever was dropped: one terminal record at most, last, carrying the
    // account, and no ordinary record after a sealing one.
    let terminals: Vec<&&str> = mine.iter().filter(|b| b.starts_with('!')).collect();
    assert!(terminals.len() <= 1, "{id}: {mine:?}");
    if let Some(terminal) = terminals.first() {
        assert_eq!(**terminal, format!("!sealed drops={drops}"), "{id}");
        assert_eq!(mine.last(), Some(*terminal), "{id}: {mine:?}");
    }
    if let Some(first) = mine.iter().position(|b| b.starts_with("@@")) {
        assert!(
            mine[first..]
                .iter()
                .all(|b| b.starts_with("@@") || b.starts_with('!')),
            "{id}: an ordinary record after sealing began"
        );
    }
    if drops == 0 {
        let emissions = mine.iter().filter(|b| b.starts_with("@@")).count();
        assert_eq!(emissions, sealed, "{id}");
        assert_eq!(terminals.len(), 1, "{id}: {mine:?}");
    }
}

/// A sink that panics is switched off, and the run it observes completes.
///
/// The sink unwinds with `resume_unwind`, which does not run the panic hook:
/// a `panic!` on a pool thread prints its message past libtest's capture,
/// and this test shares the `all` binary, so it cannot install a quiet
/// process-wide hook. The library's containment (`catch_unwind` in
/// `Invocation::deliver`) sees the same unwind either way. The payload
/// counts its own drops: the library must forget a caught payload, not drop
/// it, because the payload's destructor is caller code too.
#[test]
fn a_panicking_sink_does_not_fail_the_run() {
    struct Payload(Arc<AtomicUsize>);
    impl Drop for Payload {
        fn drop(&mut self) {
            self.0.fetch_add(1, Relaxed);
        }
    }
    struct Panicking {
        calls: AtomicUsize,
        payload_drops: Arc<AtomicUsize>,
    }
    impl Panicking {
        fn fail(&self) -> ! {
            self.calls.fetch_add(1, Relaxed);
            std::panic::resume_unwind(Box::new(Payload(Arc::clone(&self.payload_drops))))
        }
    }
    impl pbfhogg::debug::InstrumentSink for Panicking {
        fn marker(&self, _name: &str) {
            self.fail()
        }
        fn counter(&self, _name: &str, _value: i64) {
            self.fail()
        }
    }
    let sink = Arc::new(Panicking {
        calls: AtomicUsize::new(0),
        payload_drops: Arc::new(AtomicUsize::new(0)),
    });
    let invocation = pbfhogg::host::Invocation::with_sink(
        Arc::clone(&sink) as Arc<dyn pbfhogg::debug::InstrumentSink>
    );
    assert!(invocation.instrumented());
    assert!(instrumented_cat(5, invocation.clone()) > 0);
    assert!(!invocation.instrumented(), "the sink must be latched off");
    assert_eq!(sink.calls.load(Relaxed), 1, "no call after the first panic");
    assert_eq!(
        sink.payload_drops.load(Relaxed),
        0,
        "a caught sink panic's payload must be forgotten, not dropped"
    );
}

/// Records the publication events of its invocation, and holds the first
/// `PUBLISH_START` until the second publication waits on the lock (a
/// bounded fault-plan wait), so two publications that could overlap do.
#[cfg(pbfhogg_test_hooks)]
struct PublishOrder {
    events: std::sync::Mutex<Vec<(String, Option<i64>)>>,
    starts: std::sync::atomic::AtomicUsize,
    /// The invocation the sink reports for, set once it exists and taken
    /// back at the end, so the sink and the invocation do not keep each
    /// other alive.
    invocation: std::sync::Mutex<Option<pbfhogg::host::Invocation>>,
}
#[cfg(pbfhogg_test_hooks)]
impl pbfhogg::debug::InstrumentSink for PublishOrder {
    fn marker(&self, name: &str) {
        if !name.starts_with("PUBLISH_") {
            return;
        }
        self.events
            .lock()
            .expect("events")
            .push((name.to_owned(), None));
        if name == "PUBLISH_START" {
            use std::sync::atomic::Ordering::SeqCst;
            // The first span stays open until the other publication is seen
            // waiting on the execution lock, or (without the lock) has
            // started its own span. The second span passes straight on.
            if self.starts.fetch_add(1, SeqCst) == 0 {
                let invocation = self
                    .invocation
                    .lock()
                    .expect("invocation")
                    .clone()
                    .expect("invocation set");
                let faults = invocation.faults();
                // Only the lock wait rings the plan. Without the lock the
                // second publication never waits on it, this wait ends at
                // its bound, and the spans interleave, which the test's
                // order assertions refuse.
                assert!(
                    faults.wait_for(|| faults.publication_lock_waits.load(SeqCst) > 0),
                    "the second publication never waited on the lock"
                );
            }
        }
    }
    fn counter(&self, name: &str, value: i64) {
        if name.starts_with("publish_sync_") {
            self.events
                .lock()
                .expect("events")
                .push((name.to_owned(), Some(value)));
        }
    }
}

/// Two publications of one invocation, at once: each `PUBLISH_START` is
/// followed by its own `publish_sync_calls`, `publish_sync_ns` and
/// `PUBLISH_END` before the other publication's span begins, so a stream
/// reader can pair every sample with its span. Both runs start together, and
/// the sink holds the first span open until the second is waiting on the
/// invocation's publication execution lock, so without that lock the two
/// spans interleave on the stream. The lock is taken before the decision, so
/// the `before_publish` hooks (which run after it) never overlap either.
#[cfg(pbfhogg_test_hooks)]
#[test]
fn concurrent_publications_of_one_invocation_do_not_interleave() {
    // The start barrier cannot be released if one thread fails before it.
    let _hang = hang_bound("the concurrent publications did not end");
    let sink = Arc::new(PublishOrder {
        events: std::sync::Mutex::new(Vec::new()),
        starts: std::sync::atomic::AtomicUsize::new(0),
        invocation: std::sync::Mutex::new(None),
    });
    let mut host = crate::common::test_host();
    host.invocation = pbfhogg::host::Invocation::with_sink(
        Arc::clone(&sink) as Arc<dyn pbfhogg::debug::InstrumentSink>
    );
    *sink.invocation.lock().expect("invocation") = Some(host.invocation.clone());
    let dir = crate::common::test_scratch();
    let base = input(dir.path());
    let at_start = Arc::new(std::sync::Barrier::new(2));
    let in_hook = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let overlapped = Arc::new(std::sync::atomic::AtomicBool::new(false));
    std::thread::scope(|scope| {
        for name in ["a.pbf", "b.pbf"] {
            let at_start = Arc::clone(&at_start);
            let (in_hook, overlapped) = (Arc::clone(&in_hook), Arc::clone(&overlapped));
            let (host, base, output) = (&host, &base, dir.path().join(name));
            scope.spawn(move || {
                use std::sync::atomic::Ordering::SeqCst;
                let output = crate::common::out(output).before_publish(move || {
                    if in_hook.swap(true, SeqCst) {
                        overlapped.store(true, SeqCst);
                    }
                    in_hook.store(false, SeqCst);
                });
                at_start.wait();
                pbfhogg::cat::cat(
                    &[base],
                    output,
                    None,
                    &Default::default(),
                    &Default::default(),
                    &Default::default(),
                    host,
                )
                .expect("cat");
            });
        }
    });
    sink.invocation.lock().expect("invocation").take();
    assert!(
        !overlapped.load(std::sync::atomic::Ordering::SeqCst),
        "two before_publish hooks of one invocation ran at once"
    );
    let events = sink.events.lock().expect("events");
    let names: Vec<&str> = events.iter().map(|(name, _)| name.as_str()).collect();
    let span = [
        "PUBLISH_START",
        "publish_sync_calls",
        "publish_sync_ns",
        "PUBLISH_END",
    ];
    assert_eq!(names, [span, span].concat(), "{events:?}");
    let calls: Vec<i64> = events
        .iter()
        .filter(|(name, _)| name == "publish_sync_calls")
        .filter_map(|(_, value)| *value)
        .collect();
    assert!(
        calls.iter().all(|&n| n > 0),
        "each publication syncs its own output: {calls:?}"
    );
    assert!(
        calls.iter().sum::<i64>()
            <= i64::try_from(counter(&host.invocation, "writer_sync_all_calls")).expect("calls"),
        "a publication's syncs are part of its invocation's writer_sync_all_calls"
    );
}

/// The once-only unrecognised-indexdata warning is once per invocation, not
/// per `Diagnostics` handle: readers under separate invocations each warn,
/// even through clones of one handle (two runs given clones of one
/// `Diagnostics` used to suppress each other's warning), and readers under
/// one invocation warn once between them, whichever handle they report to.
#[test]
fn unrecognised_indexdata_warning_is_per_invocation() {
    let sink = Arc::new(Recording::default());
    let first = pbfhogg::host::Diagnostics::new(
        Arc::clone(&sink) as Arc<dyn pbfhogg::host::DiagnosticSink>
    );
    let second = pbfhogg::host::Diagnostics::new(
        Arc::clone(&sink) as Arc<dyn pbfhogg::host::DiagnosticSink>
    );
    let dir = crate::common::test_scratch();
    let bad = dir.path().join("bad-indexdata.osm.pbf");
    crate::common::write_bad_indexdata_pbf(&bad);
    let read = |diagnostics: &pbfhogg::host::Diagnostics,
                invocation: &pbfhogg::host::Invocation| {
        let reader = pbfhogg::BlobReader::from_path(&bad)
            .expect("reader")
            .diagnostics(diagnostics.clone())
            .invocation(invocation.clone());
        for blob in reader {
            blob.expect("blob");
        }
        sink.0.lock().expect("sink").len()
    };
    // Separate invocations, one handle and its clone: each warns.
    assert_eq!(read(&first, &pbfhogg::host::Invocation::new()), 1);
    assert_eq!(read(&first.clone(), &pbfhogg::host::Invocation::new()), 2);
    // One invocation, either handle: one warning between them.
    let shared = pbfhogg::host::Invocation::new();
    assert_eq!(read(&first, &shared), 3);
    assert_eq!(read(&second, &shared), 3);
    assert_eq!(read(&first, &shared.clone()), 3);
}

/// The public readers opened under a host report a malformed indexdata
/// through its diagnostics, as commands' readers do. Parallel map/reduce
/// and the unfiltered pipeline skip indexdata parsing, so they stay silent:
/// that fast path is kept, its lack of a warning included. The blob
/// reader's warning names the file and the data blob's byte offset.
#[test]
fn public_readers_under_a_host_report_unrecognised_indexdata() {
    let dir = crate::common::test_scratch();
    let bad = dir.path().join("bad-indexdata.osm.pbf");
    crate::common::write_bad_indexdata_pbf(&bad);
    let warnings = |read: &dyn Fn(&pbfhogg::host::Host)| {
        let sink = Arc::new(Recording::default());
        let host = pbfhogg::host::Host {
            diagnostics: pbfhogg::host::Diagnostics::new(
                Arc::clone(&sink) as Arc<dyn pbfhogg::host::DiagnosticSink>
            ),
            ..crate::common::test_host()
        };
        read(&host);
        let events = sink.0.lock().expect("sink").clone();
        events
            .into_iter()
            .map(|(_, message)| message)
            .filter(|message| message.contains("indexdata has an unrecognised length"))
            .collect::<Vec<_>>()
    };
    let open = |host: &pbfhogg::host::Host| {
        pbfhogg::ElementReader::open_with(bad.as_path(), false, host).expect("open")
    };
    let sequential = warnings(&|host| open(host).for_each(|_| {}).expect("sequential"));
    let parallel = warnings(&|host| {
        open(host)
            .par_map_reduce(|_| 0u64, || 0, |a, b| a + b)
            .expect("parallel");
    });
    let pipelined = warnings(&|host| open(host).for_each_pipelined(|_| {}).expect("pipelined"));
    let blobs = warnings(&|host| {
        for blob in pbfhogg::BlobReader::open_with(bad.as_path(), false, host).expect("open") {
            blob.expect("blob");
        }
    });
    assert_eq!(sequential.len(), 1, "{sequential:?}");
    assert!(parallel.is_empty(), "{parallel:?}");
    assert!(pipelined.is_empty(), "{pipelined:?}");
    assert_eq!(blobs.len(), 1, "{blobs:?}");
    assert!(
        blobs[0].contains("bad-indexdata.osm.pbf") && blobs[0].contains("at byte offset"),
        "{blobs:?}"
    );
}

fn one_thread_pool() -> Arc<rayon::ThreadPool> {
    Arc::new(
        rayon::ThreadPoolBuilder::new()
            .num_threads(1)
            .build()
            .expect("pool"),
    )
}
/// A minimal but real PrimitiveBlock: one empty PrimitiveGroup (field 2).
const EMPTY_BLOCK: [u8; 2] = [0x12, 0x00];
fn empty_header() -> Vec<u8> {
    pbfhogg::block_builder::HeaderBuilder::new()
        .build()
        .expect("header")
}
fn count_data_blobs(path: &std::path::Path) -> usize {
    pbfhogg::BlobReader::from_path(path)
        .expect("reader")
        .filter(|blob| blob.as_ref().expect("blob").get_type() == pbfhogg::BlobType::OsmData)
        .count()
}
/// More blocks than the writer has dispatch permits, so the producer must
/// wait for framing work queued on its own (only) thread.
const POOL_BLOCKS: usize = 200;
#[test]
fn writer_on_a_one_thread_pool_flushes() {
    let dir = crate::common::test_scratch();
    let path = dir.path().join("pool.pbf");
    let pool = one_thread_pool();
    pool.install(|| -> pbfhogg::Result<()> {
        let mut writer = pbfhogg::writer::PbfWriter::to_path(
            &path,
            Default::default(),
            &empty_header(),
            pbfhogg::host::Executor::Pool(Arc::clone(&pool)),
        )?;
        for _ in 0..POOL_BLOCKS {
            writer.write_primitive_block(&EMPTY_BLOCK)?;
        }
        writer.flush()
    })
    .expect("flush on a one-thread pool");
    assert_eq!(count_data_blobs(&path), POOL_BLOCKS);
}
#[test]
fn writer_on_a_one_thread_pool_drops_unflushed() {
    let dir = crate::common::test_scratch();
    let path = dir.path().join("dropped.pbf");
    let pool = one_thread_pool();
    // Completing at all is the assertion: a blocking join from the pool's
    // only thread would never let the queued framing work run. An unflushed
    // drop on a non-panicking path is the error-bail-out shape, which the
    // library allows (its unit-test-only flush assertion does not apply to
    // integration tests).
    pool.install(|| -> pbfhogg::Result<()> {
        let mut writer = pbfhogg::writer::PbfWriter::to_path(
            &path,
            Default::default(),
            &empty_header(),
            pbfhogg::host::Executor::Pool(Arc::clone(&pool)),
        )?;
        for _ in 0..POOL_BLOCKS {
            writer.write_primitive_block(&EMPTY_BLOCK)?;
        }
        drop(writer);
        Ok(())
    })
    .expect("writes on a one-thread pool");
    assert_eq!(count_data_blobs(&path), POOL_BLOCKS);
}
/// The framed payload count and the subset framed on the writer's executor,
/// read from the writer's invocation after it ended.
fn framed_where(invocation: &pbfhogg::host::Invocation) -> (u64, u64) {
    (
        counter(invocation, "writer_payload_framed_items"),
        counter(invocation, "writer_payload_framed_on_executor_items"),
    )
}
/// A pipelined writer handed a caller's pool frames every payload on that
/// pool, whether it is driven from off any pool or from a worker of another
/// pool (whose workers are not the executor's).
#[test]
fn pipelined_framing_runs_on_the_callers_pool() {
    let dir = crate::common::test_scratch();
    let pool = Arc::new(
        rayon::ThreadPoolBuilder::new()
            .num_threads(2)
            .build()
            .expect("pool"),
    );
    let write = |path: &std::path::Path| -> pbfhogg::Result<pbfhogg::host::Invocation> {
        let mut writer = pbfhogg::writer::PbfWriter::to_path(
            path,
            Default::default(),
            &empty_header(),
            pbfhogg::host::Executor::Pool(Arc::clone(&pool)),
        )?;
        let invocation = writer.invocation().clone();
        for _ in 0..POOL_BLOCKS {
            writer.write_primitive_block(&EMPTY_BLOCK)?;
        }
        writer.flush()?;
        Ok(invocation)
    };
    let off_pool = write(&dir.path().join("off.pbf")).expect("off any pool");
    let other = one_thread_pool();
    let from_other = other
        .install(|| write(&dir.path().join("other.pbf")))
        .expect("from another pool");
    let blocks = u64::try_from(POOL_BLOCKS).expect("count");
    assert_eq!(framed_where(&off_pool), (blocks, blocks));
    assert_eq!(framed_where(&from_other), (blocks, blocks));
}
/// A synchronous writer frames on its caller, so nothing it frames counts as
/// framed on an executor: the proof above fails for a path that ignores it.
#[test]
fn synchronous_framing_is_never_counted_on_an_executor() {
    let invocation = pbfhogg::host::Invocation::new();
    let mut writer =
        pbfhogg::writer::PbfWriter::new_in(Vec::new(), Default::default(), invocation.clone())
            .expect("writer");
    // Driven from a worker of a pool, too: still the caller's thread.
    one_thread_pool().install(|| {
        for _ in 0..POOL_BLOCKS {
            writer.write_primitive_block(&EMPTY_BLOCK).expect("write");
        }
    });
    writer.flush().expect("flush");
    let blocks = u64::try_from(POOL_BLOCKS).expect("count");
    assert_eq!(framed_where(&invocation), (blocks, 0));
}
#[test]
fn ambient_writer_inside_a_foreign_pool_flushes() {
    let dir = crate::common::test_scratch();
    let path = dir.path().join("ambient.pbf");
    one_thread_pool()
        .install(|| -> pbfhogg::Result<()> {
            let mut writer = pbfhogg::writer::PbfWriter::to_path(
                &path,
                Default::default(),
                &empty_header(),
                pbfhogg::host::Executor::Ambient, // ambient-deliberate: Ambient inside a foreign pool is the subject
            )?;
            for _ in 0..POOL_BLOCKS {
                writer.write_primitive_block(&EMPTY_BLOCK)?;
            }
            writer.flush()
        })
        .expect("flush under Ambient inside a one-thread pool");
    assert_eq!(count_data_blobs(&path), POOL_BLOCKS);
}
#[cfg(pbfhogg_test_hooks)]
#[test]
fn swallowed_framing_panic_surfaces_at_flush() {
    let dir = crate::common::test_scratch();
    let pool = Arc::new(
        rayon::ThreadPoolBuilder::new()
            .num_threads(2)
            .panic_handler(|_| {})
            .build()
            .expect("pool"),
    );
    let mut writer = pbfhogg::writer::PbfWriter::to_path(
        &dir.path().join("panic.pbf"),
        Default::default(),
        &empty_header(),
        pbfhogg::host::Executor::Pool(pool),
    )
    .expect("writer");
    writer.test_faults().framing_panic_at.store(3, Relaxed);
    let err = write_then_flush(&mut writer, 10)
        .expect_err("a swallowed framing panic must not flush as a complete file");
    assert!(
        err.to_string()
            .contains("output item 3 ended without a result"),
        "got: {err}"
    );
}

/// Write `count` empty blocks, then flush; the first error from either.
/// A framing panic is an ordered error at its position, so it may surface
/// on a later write (once the writer thread has stopped on it) or at flush.
#[cfg(pbfhogg_test_hooks)]
fn write_then_flush<W: std::io::Write>(
    writer: &mut pbfhogg::writer::PbfWriter<W>,
    count: usize,
) -> pbfhogg::Result<()> {
    for _ in 0..count {
        writer.write_primitive_block(&EMPTY_BLOCK)?;
    }
    writer.flush()
}
/// A swallowed panic must return its permit even when flush itself has to
/// run the framing job on the pool's only worker. Cover an interior item, the
/// final one, and a stream whose only task panics.
#[cfg(pbfhogg_test_hooks)]
#[test]
fn swallowed_framing_panics_on_one_worker_fail_flush() {
    let dir = crate::common::test_scratch();
    let panics = Arc::new(AtomicUsize::new(0));
    let seen = Arc::clone(&panics);
    let pool = Arc::new(
        rayon::ThreadPoolBuilder::new()
            .num_threads(1)
            .panic_handler(move |_| {
                seen.fetch_add(1, Relaxed);
            })
            .build()
            .expect("pool"),
    );
    for (count, panic_at, message) in [
        (10, 3, "output item 3 ended without a result"),
        (10, 9, "output item 9 ended without a result"),
        (1, 0, "output item 0 ended without a result"),
    ] {
        pool.install(|| {
            let mut writer = pbfhogg::writer::PbfWriter::to_path(
                &dir.path().join(format!("panic-{count}-{panic_at}.pbf")),
                Default::default(),
                &empty_header(),
                pbfhogg::host::Executor::Pool(Arc::clone(&pool)),
            )
            .expect("writer");
            writer
                .test_faults()
                .framing_panic_at
                .store(panic_at, Relaxed);
            let err = write_then_flush(&mut writer, count).expect_err("the output is incomplete");
            assert!(err.to_string().contains(message), "got: {err}");
        });
    }
    assert_eq!(
        panics.load(Relaxed),
        3,
        "every panic reaches the caller's handler"
    );
}
fn run_external_join(
    input: &std::path::Path,
    output: &std::path::Path,
    host: &pbfhogg::host::Host,
    scratch: pbfhogg::scratch::RunScratch,
) -> Result<(), String> {
    external_join(input, output, host, scratch)
        .map(drop)
        .map_err(|e| e.to_string())
}

/// add-locations-to-ways on the external backend, keeping untagged nodes.
fn external_join(
    input: &std::path::Path,
    output: &std::path::Path,
    host: &pbfhogg::host::Host,
    scratch: pbfhogg::scratch::RunScratch,
) -> pbfhogg::Result<pbfhogg::altw::Stats> {
    pbfhogg::altw::add_locations_to_ways(
        input,
        crate::common::out(output),
        &pbfhogg::altw::AltwOptions {
            keep_untagged_nodes: true,
            write: Default::default(),
            index_type: pbfhogg::altw::IndexType::External,
            inject_prepass: false,
            ignore_missing_nodes: false,
        },
        &Default::default(),
        host,
        scratch,
    )
}
/// altw external builds its output writer in stage 4, on a scoped thread of
/// its own. A backend setup refusal there must reach the caller as the typed
/// `PlatformUnsupported` (the CLI's exit 3), not flattened at the stage join.
/// The real-refusal test of the same contract
/// (`external_backend_output_refusal_stays_typed_across_stage_join`, below)
/// cannot force the refusal without a host assumption, so the fault plan
/// injects it at the one place a backend becomes a writer. Buffered reads, so no genuine input-side refusal can stand in for
/// the injected one; its source message proves which refusal arrived.
#[cfg(pbfhogg_test_hooks)]
#[test]
fn external_join_stage4_backend_refusal_stays_typed_across_the_join() {
    crate::common::with_heavy_ticket(
        1,
        "external_join_stage4_backend_refusal_stays_typed_across_the_join",
        |ticket| {
            let dir = crate::common::test_scratch();
            let base = input(dir.path());
            let host = crate::common::heavy_host(ticket);
            let faults = host.invocation.faults();
            faults.refuse_output_backend.store(true, Relaxed);
            let output = dir.path().join("refused.pbf");
            let Err(err) =
                external_join(&base, &output, &host, crate::common::scratch_in(dir.path()))
            else {
                panic!("an injected backend refusal must fail the run");
            };
            match err.kind() {
                pbfhogg::ErrorKind::PlatformUnsupported { source, .. } => assert_eq!(
                    source.to_string(),
                    pbfhogg::test_hooks::INJECTED_BACKEND_REFUSAL,
                    "a different platform refusal arrived: {err}"
                ),
                other => panic!("the stage 4 refusal lost its type at the join: {other:?} ({err})"),
            }
            assert_eq!(
                faults.output_backend_refusals.load(Relaxed),
                1,
                "the refusal must come from stage 4's single writer construction"
            );
            assert!(!output.exists(), "a refused run published an output");
        },
    );
}

/// The same stage 4 contract on the real O_DIRECT refusal path.
///
/// This drives the library with a direct output and buffered reads
/// (`direct_reads: false`), a combination the CLI cannot express (its
/// `--direct-io` sets both, so an input-side refusal would fire first on the
/// main thread and never reach stage 4). With reads buffered, the only way
/// the run can fail with a refusal is stage 4's output open. A host whose
/// filesystem accepts O_DIRECT output completes the run instead, so the test
/// cannot force the refusal there; it then announces a skip without
/// exercising the join, and only a failure is held to the contract. The
/// injected twin above covers the join on every host with `test-hooks`.
#[cfg(feature = "linux-direct-io")]
#[test]
fn external_backend_output_refusal_stays_typed_across_stage_join() {
    crate::common::with_heavy_ticket(
        1,
        "external_backend_output_refusal_stays_typed_across_stage_join",
        |ticket| {
            let dir = crate::common::test_scratch();
            let input = dir.path().join("input.osm.pbf");
            let output = dir.path().join("output.osm.pbf");

            let nodes = crate::common::generate_nodes(6, 1);
            let mut ways = crate::common::generate_ways(1, 1_000, 3, 1);
            ways[0].refs = vec![1, 2, 3];
            crate::common::write_multi_block_test_pbf(&input, &nodes, &ways, &[], 3);

            let result = pbfhogg::altw::add_locations_to_ways(
                &input,
                crate::common::out(&output),
                &pbfhogg::altw::AltwOptions {
                    keep_untagged_nodes: true,
                    write: pbfhogg::write::WriteOptions {
                        backend: Some(pbfhogg::write::OutputBackend::Direct),
                        direct_reads: false,
                        ..pbfhogg::write::WriteOptions::default()
                    },
                    index_type: pbfhogg::altw::IndexType::External,
                    inject_prepass: false,
                    ignore_missing_nodes: false,
                },
                &pbfhogg::HeaderOverrides::default(),
                &crate::common::heavy_host(ticket),
                crate::common::scratch_in(dir.path()),
            );
            match result {
                Ok(_) => crate::common::skip("O_DIRECT output accepted on this filesystem"),
                Err(error) => assert!(
                    matches!(
                        error.kind(),
                        pbfhogg::ErrorKind::PlatformUnsupported {
                            feature: "direct-io",
                            ..
                        }
                    ),
                    "an output-side O_DIRECT refusal must stay typed; got: {}",
                    error.report(),
                ),
            }
        },
    );
}

#[test]
fn concurrent_external_joins_use_distinct_scratch() {
    // Two joins run at once.
    crate::common::with_heavy_ticket(
        2,
        "concurrent_external_joins_use_distinct_scratch",
        |ticket| {
            let dir = crate::common::test_scratch();
            let base = input(dir.path());
            let host = crate::common::heavy_host(ticket);
            let reference = dir.path().join("reference.pbf");
            run_external_join(
                &base,
                &reference,
                &host,
                crate::common::scratch_in(dir.path()),
            )
            .expect("sequential external join");
            // Both outputs share one parent, so both runs place their scratch
            // directory beside each other under the same pid.
            let outputs = [dir.path().join("a.pbf"), dir.path().join("b.pbf")];
            struct Overlap(std::sync::Barrier, Arc<crate::common::FdTicket>);
            impl ProcessActions for Overlap {
                // Both requests meet at the barrier before either is granted, so
                // the runs overlap; each grant is the ticket's fixed grant, never a
                // live probe that the other run's descriptors would move.
                fn fd_allowance(&self, wanted: u64) -> FdReservation {
                    self.0.wait();
                    self.1.fd_allowance(wanted)
                }
            }
            let mut host = host;
            host.process = Arc::new(Overlap(std::sync::Barrier::new(2), Arc::clone(ticket)));
            // The barrier cannot be released if one run fails before reaching it.
            // Armed after admission and the sequential run, which are not the
            // scenario's hang.
            let _hang = hang_bound("the concurrent external joins did not end");
            std::thread::scope(|scope| {
                let handles: Vec<_> = outputs
                    .iter()
                    .map(|output| {
                        scope.spawn(|| {
                            run_external_join(
                                &base,
                                output,
                                &host,
                                crate::common::scratch_in(dir.path()),
                            )
                        })
                    })
                    .collect();
                for handle in handles {
                    handle
                        .join()
                        .expect("external join thread")
                        .expect("concurrent external join");
                }
            });
            let expected = crate::common::read_all_elements_with_coords(&reference);
            for output in &outputs {
                let got = crate::common::read_all_elements_with_coords(output);
                assert_eq!(got.nodes, expected.nodes, "{}", output.display());
                assert_eq!(got.ways, expected.ways, "{}", output.display());
                assert_eq!(got.relations, expected.relations, "{}", output.display());
            }
        },
    );
}
#[test]
fn a_missing_scratch_parent_is_refused_before_anything_is_created() {
    let dir = crate::common::test_scratch();
    let missing = dir.path().join("missing");
    let host = crate::common::test_host();
    let err = pbfhogg::scratch::RunScratch::create(&missing, &host)
        .expect_err("a missing scratch parent must fail");
    assert!(
        err.to_string().contains(&missing.display().to_string()),
        "the error must name the scratch parent, got: {err}"
    );
    assert!(!missing.exists(), "the scratch parent must not be created");
}
/// Auto routes a sorted, indexed input on the memory the host supplies:
/// plenty routes its small store to sparse; one byte above the sparse run's
/// fixed 3 GiB anon allowance leaves a one-byte page-cache budget, which the
/// store exceeds, so it routes external; memory unknown or at the allowance
/// cannot justify external and keeps sparse without a store estimate.
#[test]
fn fixed_memory_routes_auto() {
    // One of the routes runs an external join.
    crate::common::with_heavy_ticket(1, "fixed_memory_routes_auto", |ticket| {
        let dir = crate::common::test_scratch();
        let base = input(dir.path());
        let allowance: u64 = 3 << 30;
        for (memory, backend, prefix) in [
            (Some(8 << 30), "sparse", "(store estimate"),
            (Some(allowance + 1), "external", "(store estimate"),
            (Some(allowance), "sparse", "(sorted=true, indexed=true;"),
            (Some(0), "sparse", "(sorted=true, indexed=true;"),
            (
                None,
                "sparse",
                "(sorted=true, indexed=true; available memory unknown",
            ),
        ] {
            let sink = Arc::new(Recording::default());
            let mut host = crate::common::heavy_host(ticket);
            host.diagnostics = pbfhogg::host::Diagnostics::new(
                Arc::clone(&sink) as Arc<dyn pbfhogg::host::DiagnosticSink>
            );
            host.resources = Arc::new(pbfhogg::host::Fixed {
                parallelism: std::num::NonZeroUsize::new(4),
                memory_available: memory,
            });
            let opts = pbfhogg::altw::AltwOptions {
                keep_untagged_nodes: true,
                write: Default::default(),
                index_type: pbfhogg::altw::IndexType::Auto,
                inject_prepass: false,
                ignore_missing_nodes: false,
            };
            pbfhogg::altw::add_locations_to_ways(
                &base,
                crate::common::out(dir.path().join(format!("auto-{memory:?}.pbf"))),
                &opts,
                &Default::default(),
                &host,
                crate::common::scratch_in(dir.path()),
            )
            .expect("auto");
            let prefix = format!("auto-selected index type {backend} {prefix}");
            assert!(
                sink.0
                    .lock()
                    .expect("sink")
                    .iter()
                    .any(|(key, text)| key == "altw.auto_select" && text.starts_with(&prefix)),
                "{memory:?} bytes must route {backend}"
            );
        }
    });
}

/// A sorted, indexed file `name` in `dir`: untagged nodes `nodes`, one way
/// over `refs`.
fn one_way_file(
    dir: &std::path::Path,
    name: &str,
    nodes: &[i64],
    refs: &[i64],
) -> std::path::PathBuf {
    use crate::common::{TestNode, TestWay};
    let path = dir.join(name);
    let nodes: Vec<TestNode> = nodes
        .iter()
        .map(|&id| TestNode {
            id,
            lat: 550_000_000,
            lon: 120_000_000,
            tags: vec![],
            meta: None,
        })
        .collect();
    let way = [TestWay {
        id: 1,
        refs: refs.to_vec(),
        tags: vec![],
        meta: None,
    }];
    crate::common::write_indexed_pbf(&path, &nodes, &way, &[]);
    path
}

/// Auto's two decisions against one known budget. A way referencing six
/// node IDs of which the file holds four has a 32-byte header estimate and
/// a 48-byte exact store: with a 40-byte budget (80 % is 32 bytes) the
/// estimate routes sparse and the post-pass-0 recheck re-routes external,
/// whose output then carries the two placeholders asked for. A file holding
/// negative node IDs routes the same way, and external joins it exactly. A
/// file whose node keys need the external index's wide record keeps sparse
/// up front and says why: auto does not choose that record, which only an
/// explicit `--index-type external` runs.
#[test]
fn auto_rechecks_the_exact_store_and_never_routes_to_a_refusal() {
    crate::common::with_heavy_ticket(1, "auto_rechecks_the_exact_store", |ticket| {
        let dir = crate::common::test_scratch();
        let file =
            |name: &str, nodes: &[i64], refs: &[i64]| one_way_file(dir.path(), name, nodes, refs);
        let dangling = file("dangling.osm.pbf", &[1, 2, 3, 4], &[1, 2, 3, 4, 5, 6]);
        let negative = file("negative.osm.pbf", &[0, -1, 1, 2], &[-1, 0, 1, 2]);
        let wide = file("wide.osm.pbf", &[1, 2, 3, 1 << 39], &[1, 2, 3, 1 << 39]);
        let memory = (3_u64 << 30) + 40;
        for (input, notes, missing) in [
            (
                &dangling,
                &[
                    (
                        "altw.auto_select",
                        "auto-selected index type sparse (store estimate",
                    ),
                    ("altw.auto_recheck", "auto re-routed to index type external"),
                ][..],
                2,
            ),
            (
                &negative,
                &[
                    (
                        "altw.auto_select",
                        "auto-selected index type sparse (store estimate",
                    ),
                    ("altw.auto_recheck", "auto re-routed to index type external"),
                ][..],
                0,
            ),
            (
                &wide,
                &[(
                    "altw.auto_select",
                    "auto-selected index type sparse (sorted=true, indexed=true; auto does not \
                 route this input to the external index: its node keys reach",
                )][..],
                0,
            ),
        ] {
            let sink = Arc::new(Recording::default());
            let mut host = crate::common::heavy_host(ticket);
            host.diagnostics = pbfhogg::host::Diagnostics::new(
                Arc::clone(&sink) as Arc<dyn pbfhogg::host::DiagnosticSink>
            );
            host.resources = Arc::new(pbfhogg::host::Fixed {
                parallelism: std::num::NonZeroUsize::new(4),
                memory_available: Some(memory),
            });
            let opts = pbfhogg::altw::AltwOptions {
                keep_untagged_nodes: true,
                write: Default::default(),
                index_type: pbfhogg::altw::IndexType::Auto,
                inject_prepass: false,
                ignore_missing_nodes: true,
            };
            let stats = pbfhogg::altw::add_locations_to_ways(
                input,
                crate::common::out(input.with_extension("out.pbf")),
                &opts,
                &Default::default(),
                &host,
                crate::common::scratch_in(dir.path()),
            )
            .expect("auto");
            assert_eq!(stats.missing_locations, missing, "{}", input.display());
            let seen = sink.0.lock().expect("sink").clone();
            for (key, prefix) in notes {
                assert!(
                    seen.iter()
                        .any(|(k, text)| k == key && text.starts_with(prefix)),
                    "{}: no {key} note starting {prefix:?} in {seen:?}",
                    input.display()
                );
            }
            let rechecked = seen.iter().any(|(k, _)| k == "altw.auto_recheck");
            assert_eq!(rechecked, notes.len() == 2, "{seen:?}");
        }
    });
}

/// A mid-write refusal discards the staged output. Exercise it here where
/// the library's unit-test-only assertion on unflushed writer drops is off.
#[test]
fn all_node_sparse_defers_the_same_coordinate_and_missing_refusals() {
    use crate::common::{TestNode, TestWay};
    use pbfhogg::altw::{AltwOptions, IndexType, add_locations_to_ways};

    let dir = crate::common::test_scratch();
    // The first duplicate must fail on its domain. The second duplicate
    // spans a blob boundary and must fail on its conflicting coordinates.
    let nodes =
        [(1, 1), (5, 910_000_000), (5, 500), (20, 900), (20, 700)].map(|(id, lat)| TestNode {
            id,
            lat,
            lon: 100,
            tags: vec![],
            meta: None,
        });
    for (id, message) in [
        (5, Some("outside the geographic domain")),
        (20, Some("different coordinates")),
        (-6, None),
    ] {
        let input = dir.path().join(format!("fixture-{id}.pbf"));
        let way = TestWay {
            id: 100,
            refs: vec![id],
            tags: vec![],
            meta: None,
        };
        crate::common::write_multi_block_test_pbf(&input, &nodes, &[way], &[], 2);
        let before = crate::common::snapshot_dir(dir.path());
        for (memory, all_nodes) in [(Some(8 << 30), 1), (None, 0)] {
            let sink = Arc::new(RecordingSink::default());
            let mut host = crate::common::test_host();
            host.resources = Arc::new(pbfhogg::host::Fixed {
                memory_available: memory,
                ..crate::common::fixed_resources()
            });
            host.invocation = pbfhogg::host::Invocation::with_sink(Arc::clone(&sink) as _);
            let output = dir.path().join("refused.pbf");
            let Err(error) = add_locations_to_ways(
                &input,
                crate::common::out(&output),
                &AltwOptions {
                    keep_untagged_nodes: true,
                    write: Default::default(),
                    index_type: IndexType::Sparse,
                    inject_prepass: false,
                    ignore_missing_nodes: false,
                },
                &Default::default(),
                &host,
                crate::common::scratch_in(dir.path()),
            ) else {
                panic!("referenced coordinates or missing location must refuse");
            };
            assert!(
                sink.counters
                    .lock()
                    .expect("sink")
                    .iter()
                    .any(|(name, value)| name == "altw_sparse_all_nodes" && *value == all_nodes),
                "expected all-node mode {all_nodes}"
            );
            if let Some(message) = message {
                assert!(matches!(
                    error.kind(),
                    pbfhogg::ErrorKind::InvalidData { .. }
                ));
                assert!(error.to_string().contains(message), "{error}");
            } else {
                assert!(matches!(
                    error.kind(),
                    pbfhogg::ErrorKind::MissingNodeLocations { count: 1, .. }
                ));
            }
            assert!(!output.exists());
            crate::common::assert_scratch_unchanged(
                &before,
                &crate::common::snapshot_dir(dir.path()),
            );
        }
    }
}

/// Every scratch-producing backend works in the run directory it is handed
/// and leaves its parent exactly as it found it.
#[test]
fn scratch_backends_use_the_given_directory_and_leave_nothing() {
    let dir = crate::common::test_scratch();
    let scratch = dir.path().join("scratch");
    std::fs::create_dir(&scratch).expect("scratch directory");
    let base = input(dir.path());
    let changed = dir.path().join("changed.osm.pbf");
    crate::common::write_changed_pbf(&changed);
    for (command, jobs) in [("sparse", 1), ("osc", 1), ("osc", 2)] {
        let output = dir.path().join(format!("{command}-{jobs}.osc"));
        let host = crate::common::test_host();
        run_scratch_backend(
            command,
            jobs,
            &base,
            &changed,
            &output,
            &host,
            crate::common::scratch_in(&scratch),
        )
        .expect("valid scratch");
        assert_eq!(
            std::fs::read_dir(&scratch).expect("scratch").count(),
            0,
            "{command} must remove its scratch directory"
        );
    }
}

/// A text diff takes no scratch and writes none at any worker count, verbose
/// or not, and gives the same text at each; `diff_stats` likewise.
#[test]
fn diff_writes_no_scratch_at_any_worker_count() {
    let dir = crate::common::test_scratch();
    let base = input(dir.path());
    let changed = dir.path().join("changed.osm.pbf");
    crate::common::write_changed_pbf(&changed);
    let before = crate::common::snapshot_dir(dir.path());
    for verbose in [false, true] {
        let mut texts = Vec::new();
        for jobs in [0, 1, 2, 4] {
            let options = pbfhogg::changes::DiffOptions {
                compare: pbfhogg::changes::CompareOptions {
                    parallelism: pbfhogg::Parallelism::from_jobs(jobs),
                    ..pbfhogg::changes::CompareOptions::default()
                },
                verbose,
                ..pbfhogg::changes::DiffOptions::default()
            };
            let mut text = Vec::new();
            pbfhogg::changes::diff(
                &base,
                &changed,
                &mut text,
                &options,
                &crate::common::test_host(),
            )
            .expect("diff");
            texts.push(text);
        }
        assert!(
            texts.windows(2).all(|w| w[0] == w[1]),
            "verbose {verbose}: the text differs by worker count"
        );
    }
    for jobs in [0, 2, 4] {
        let stats = pbfhogg::changes::diff_stats(
            &base,
            &changed,
            &pbfhogg::changes::CompareOptions {
                parallelism: pbfhogg::Parallelism::from_jobs(jobs),
                ..pbfhogg::changes::CompareOptions::default()
            },
            &crate::common::test_host(),
        )
        .expect("diff_stats");
        assert!(stats.has_differences(), "jobs {jobs}: {stats:?}");
    }
    assert_eq!(crate::common::snapshot_dir(dir.path()), before);
}

/// Scratch-producing modes put their files inside the supplied run
/// directory. Deny writes after creating the directory to exercise those
/// file opens and require a failure naming a path inside it.
#[test]
fn scratch_backends_write_inside_the_run_directory() {
    let dir = crate::common::test_scratch();
    let base = input(dir.path());
    let changed = dir.path().join("changed.osm.pbf");
    crate::common::write_changed_pbf(&changed);
    for (command, jobs) in [("sparse", 1), ("osc", 1), ("osc", 2)] {
        let parent = dir.path().join(format!("parent-{command}-{jobs}"));
        std::fs::create_dir(&parent).expect("parent");
        let scratch = crate::common::scratch_in(&parent);
        let run_dir = scratch.path().to_path_buf();
        let denial = match dir.deny_write(&run_dir) {
            Ok(guard) => guard,
            Err(reason) => {
                crate::common::skip(reason);
                return;
            }
        };
        let output = dir.path().join(format!("locked-{command}-{jobs}.osc"));
        let host = crate::common::test_host();
        let result = run_scratch_backend(command, jobs, &base, &changed, &output, &host, scratch);
        drop(denial);
        let err = result.expect_err("creating scratch in the locked run directory must fail");
        assert!(
            err.contains(&run_dir.display().to_string()),
            "{command} jobs {jobs}: {err}"
        );
    }
}

fn run_scratch_backend(
    command: &str,
    jobs: usize,
    base: &std::path::Path,
    changed: &std::path::Path,
    output: &std::path::Path,
    host: &pbfhogg::host::Host,
    scratch: pbfhogg::scratch::RunScratch,
) -> Result<(), String> {
    match command {
        "osc" => pbfhogg::changes::derive_changes(
            base,
            changed,
            crate::common::out(output),
            scratch,
            &pbfhogg::changes::DeriveChangesOptions {
                parallelism: pbfhogg::Parallelism::from_jobs(jobs),
                ..pbfhogg::changes::DeriveChangesOptions::default()
            },
            host,
        )
        .map(drop)
        .map_err(|e| e.to_string()),
        "sparse" => {
            let options = pbfhogg::altw::AltwOptions {
                keep_untagged_nodes: true,
                write: Default::default(),
                index_type: pbfhogg::altw::IndexType::Sparse,
                // Exercise the reference-selected mode's scratch file.
                inject_prepass: true,
                ignore_missing_nodes: false,
            };
            pbfhogg::altw::add_locations_to_ways(
                base,
                crate::common::out(output),
                &options,
                &Default::default(),
                host,
                scratch,
            )
            .map(drop)
            .map_err(|e| e.to_string())
        }
        _ => unreachable!("test backend"),
    }
}

// The module groups the tests under their feature gate only: they are cheap and skip on a typed O_DIRECT
// refusal, so they run in tier 1 (reference/testing.md "Test placement").
#[cfg(feature = "linux-direct-io")]
mod direct_read {
    use crate::common::{self, TestNode};

    fn direct_input(path: &std::path::Path) {
        common::write_test_pbf_sorted(
            path,
            &[TestNode {
                id: 1,
                lat: 0,
                lon: 0,
                tags: vec![],
                meta: None,
            }],
            &[],
            &[],
        );
    }

    #[test]
    fn direct_reader_reads_a_pbf() {
        let dir = common::test_scratch();
        let path = dir.path().join("direct-reader.osm.pbf");
        direct_input(&path);

        // The host-bound constructor, whose invocation records the open, so
        // a selector that ignored `direct` cannot pass on the blob count.
        let host = common::test_host();
        let reader = match pbfhogg::BlobReader::open_with(&path, true, &host) {
            Ok(reader) => reader,
            Err(error) if common::direct_io_unavailable(&error) => {
                common::skip(format!("O_DIRECT not supported: {error}"));
                return;
            }
            Err(error) => panic!("open direct PBF reader: {error}"),
        };
        common::assert_direct_opened(&host.invocation, "read", "BlobReader::open_with");
        let mut count = 0;
        for blob in reader {
            blob.expect("read direct PBF blob");
            count += 1;
        }
        assert_eq!(count, 2, "header and data blobs must be readable");
        // `BlobReader::open` builds a token of its own that no caller can
        // read, so its selector is held to the same file only by reading it.
        let reader = pbfhogg::BlobReader::open(&path, true).expect("open direct PBF reader");
        assert_eq!(reader.count(), 2, "BlobReader::open reads the same file");
    }

    #[test]
    fn direct_skip_rejects_a_truncated_header_blob() {
        let dir = common::test_scratch();
        let path = dir.path().join("direct-skip-truncated.osm.pbf");
        direct_input(&path);
        let bytes = std::fs::read(&path).expect("read fixture");
        let header_blob = common::adversarial::locate_blobs(&bytes)
            .into_iter()
            .next()
            .expect("header blob");
        std::fs::write(&path, &bytes[..header_blob.blob_end - 1]).expect("truncate fixture");

        if let Some(error) = direct_probe(&path, "truncated header blob must fail while skipping") {
            assert_unexpected_eof(&error);
        }
    }

    /// The host-bound indexdata probe of `path`, direct, which must fail
    /// (`refused` says why) after an `O_DIRECT` open: a buffered probe also
    /// meets the EOF, so the error alone does not show the direct skip ran.
    /// `None` on the typed direct-io setup refusal, which skips.
    fn direct_probe(path: &std::path::Path, refused: &str) -> Option<pbfhogg::Error> {
        let host = common::test_host();
        match pbfhogg::has_indexdata_in(path, true, &host) {
            Ok(_) => panic!("{refused}"),
            Err(error) if common::direct_io_unavailable(&error) => {
                common::skip(format!("O_DIRECT not supported: {error}"));
                None
            }
            Err(error) => {
                common::assert_direct_opened(&host.invocation, "read", "has_indexdata_in");
                Some(error)
            }
        }
    }

    /// The skip error reaches the caller as a bare `io::Error` or wrapped in
    /// the crate error; either way it must be `UnexpectedEof`.
    fn assert_unexpected_eof(error: &(dyn std::error::Error + 'static)) {
        let kind = match error.downcast_ref::<pbfhogg::Error>() {
            Some(error) => match error.kind() {
                pbfhogg::ErrorKind::Io(source) => source.kind(),
                other => panic!("expected an I/O error, got {other:?}"),
            },
            None => error
                .downcast_ref::<std::io::Error>()
                .unwrap_or_else(|| panic!("expected an I/O error, got {error}"))
                .kind(),
        };
        assert_eq!(kind, std::io::ErrorKind::UnexpectedEof, "{error}");
    }

    /// The direct reader's page-aligned skip branch: seeking succeeds past
    /// EOF, so the target must be checked against the file length. The
    /// fixture is one bare frame header whose declared payload ends exactly
    /// on a page boundary (4-byte prefix + 14-byte header + 8174 = 8192),
    /// with no payload bytes on disk.
    #[test]
    fn direct_skip_rejects_a_page_aligned_target_past_eof() {
        let dir = common::test_scratch();
        let path = dir.path().join("direct-skip-aligned.osm.pbf");
        // BlobHeader: type "OSMHeader" (field 1), datasize 8174 (field 3,
        // varint 0xEE 0x3F).
        let mut frame = vec![0, 0, 0, 14, 0x0A, 9];
        frame.extend_from_slice(b"OSMHeader");
        frame.extend_from_slice(&[0x18, 0xEE, 0x3F]);
        assert_eq!(frame.len(), 18);
        std::fs::write(&path, &frame).expect("write fixture");

        if let Some(error) = direct_probe(&path, "aligned skip beyond EOF must fail") {
            assert_unexpected_eof(&error);
        }
    }
}
