//! Frame one large OSC on the calling thread, parse its spans on the host
//! executor, and apply every recorded change to one overlay in source order.

use std::cell::Cell;
use std::collections::VecDeque;
use std::path::Path;
use std::sync::mpsc;

use super::framer::frame_opened;
use super::{
    ArenaMeta, Body, CompactDiffOverlay, CompactSink, CompactTarget, ElementKind, Framing,
    HiddenUpserts, LexBatch, OscInput, ParseResult, Span, Staging, drive_opened, input_fault,
    read_osc_path,
};
use crate::Error;
use crate::Parallelism;
use crate::host::{Entered, ExecutorRef, Recorder};
use crate::osc::interner::StringInterner;
use crate::tunables::{
    APPLY_OSC_BATCH_BYTES, APPLY_OSC_INFLIGHT_BATCHES, APPLY_OSC_INFLIGHT_BYTES,
    APPLY_OSC_PARALLEL_GZIP_BYTES, APPLY_OSC_PARALLEL_XML_BYTES, OSC_SPAN_CEILING_BYTES,
};

pub(crate) fn parse_apply_osc_path(
    path: &Path,
    overlay: &mut CompactDiffOverlay,
    host: &Entered<'_>,
    parallelism: Parallelism,
) -> ParseResult<()> {
    parse(
        path,
        overlay,
        host,
        parallelism,
        Ingest {
            gzip_min: APPLY_OSC_PARALLEL_GZIP_BYTES,
            xml_min: APPLY_OSC_PARALLEL_XML_BYTES,
            framing: Framing {
                target: APPLY_OSC_BATCH_BYTES,
                ceiling: OSC_SPAN_CEILING_BYTES,
            },
        },
    )
}

#[derive(Clone, Copy)]
struct Ingest {
    gzip_min: u64,
    xml_min: u64,
    framing: Framing,
}

impl Ingest {
    fn parallel_file(self, input: &OscInput) -> bool {
        match input {
            OscInput::Inline { bytes, .. } => bytes.is_some_and(|n| n >= self.xml_min),
            OscInput::InflateAhead { bytes, .. } => *bytes >= self.gzip_min,
        }
    }
}

fn parse(
    path: &Path,
    overlay: &mut CompactDiffOverlay,
    host: &Entered<'_>,
    parallelism: Parallelism,
    ingest: Ingest,
) -> ParseResult<()> {
    let cancel = &host.invocation;
    read_osc_path(path, cancel, |input, total| {
        let window = parallelism.resolve(|| APPLY_OSC_INFLIGHT_BATCHES);
        if window == 1 || !ingest.parallel_file(&input) {
            let mut sink = CompactSink::new(overlay, HiddenUpserts::AsDelete);
            return drive_opened(input, &mut sink, path, cancel, total);
        }
        FrameRun {
            path,
            overlay,
            pending: VecDeque::new(),
            bytes: 0,
            window: window.min(APPLY_OSC_INFLIGHT_BATCHES),
            executor: host.executor.borrowed(),
        }
        .run(input, ingest.framing, cancel, total)
    })
}

struct FrameRun<'a> {
    path: &'a Path,
    overlay: &'a mut CompactDiffOverlay,
    pending: VecDeque<(usize, mpsc::Receiver<Parsed>)>,
    bytes: usize,
    window: usize,
    executor: ExecutorRef<'a>,
}

impl FrameRun<'_> {
    fn run(
        mut self,
        input: OscInput,
        framing: Framing,
        cancel: &Recorder,
        total: &Cell<u64>,
    ) -> (ParseResult<()>, u64) {
        self.executor.in_place_scope_fifo(|scope| {
            // A fallback may return its own terminal error after trying
            // to seal a final transcript. Keep an earlier replay error
            // discovered during that seal.
            let mut reduction_error = None;
            let (framed, read_ns) = frame_opened(
                input,
                self.path,
                framing,
                |batch| {
                    self.submit(scope, batch)
                        .inspect_err(|e| reduction_error = Some(e.clone()))
                },
                || false,
                cancel,
                total,
            );
            // A framing or read failure follows every span the framer
            // already sealed. Even a failing span may have earlier edits.
            let result = match reduction_error {
                Some(e) => Err(e),
                None => self.drain().and(framed),
            };
            (result, read_ns)
        })
    }

    fn submit<'scope>(
        &mut self,
        scope: &rayon::ScopeFifo<'scope>,
        batch: LexBatch,
    ) -> ParseResult<()>
    where
        Self: 'scope,
    {
        let bytes = batch.bytes();
        // The framer's fallback transcribes the rest of the input on this
        // thread. Replay that piece here, and likewise any oversized span.
        let span = match batch.body {
            Body::Span(span) if bytes <= APPLY_OSC_INFLIGHT_BYTES => span,
            _ => {
                self.drain()?;
                let mut sink = CompactSink::new(self.overlay, HiddenUpserts::AsDelete);
                return batch.replay(&mut sink, self.path);
            }
        };
        while self.pending.len() >= self.window || self.bytes + bytes > APPLY_OSC_INFLIGHT_BYTES {
            self.reduce_next()?;
        }
        let (tx, rx) = mpsc::channel();
        let path = self.path;
        scope.spawn_fifo(move |_| {
            tx.send(Parsed::of(&span, path)).ok(); // ok-deliberate: a refused apply dropped its receiver
        });
        self.pending.push_back((bytes, rx));
        self.bytes += bytes;
        Ok(())
    }

    fn drain(&mut self) -> ParseResult<()> {
        while !self.pending.is_empty() {
            self.reduce_next()?;
        }
        Ok(())
    }

    fn reduce_next(&mut self) -> ParseResult<()> {
        let (bytes, rx) = self
            .pending
            .pop_front()
            .ok_or_else(|| Error::internal("OSC ingest waited without a pending span"))?;
        self.bytes -= bytes;
        recv(&rx, self.executor)?.replay(self.overlay, self.path)
    }
}

fn recv(rx: &mpsc::Receiver<Parsed>, executor: ExecutorRef<'_>) -> ParseResult<Parsed> {
    let lost = || Error::internal("OSC ingest worker exited without a result");
    // loop-ends: run queued jobs if already on this executor, then wait.
    // Every job this receiver can need has already been queued.
    loop {
        match rx.try_recv() {
            Ok(batch) => return Ok(batch),
            Err(mpsc::TryRecvError::Disconnected) => return Err(lost()),
            Err(mpsc::TryRecvError::Empty) => {
                if executor.yield_now() != Some(rayon::Yield::Executed) {
                    return rx.recv().map_err(|_| lost());
                }
            }
        }
    }
}

struct Parsed {
    changes: Changes,
    result: ParseResult<()>,
}

impl Parsed {
    fn of(span: &Span, path: &Path) -> Self {
        let mut changes = Changes {
            edits: Vec::new(),
            strings: StringInterner::new(),
        };
        let mut sink = CompactSink::new(&mut changes, HiddenUpserts::AsDelete);
        let result = span.parse(&mut sink, path);
        Self { changes, result }
    }

    fn replay(self, overlay: &mut CompactDiffOverlay, path: &Path) -> ParseResult<()> {
        self.changes
            .replay(overlay)
            .map_err(|e| input_fault(path, e))?;
        self.result
    }
}

struct Changes {
    /// Each edit carries the number of strings interned by its position.
    edits: Vec<(usize, Edit)>,
    strings: StringInterner,
}

enum Edit {
    Upsert(Staging),
    Delete(ElementKind, i64, ArenaMeta),
}

impl CompactTarget for Changes {
    fn intern(&mut self, s: &str) -> ParseResult<u32> {
        // Only spans within the byte budget use a local interner. Decoded
        // attribute values cannot be larger than the source span.
        self.strings.intern(s)
    }

    fn delete(&mut self, kind: ElementKind, id: i64, meta: &ArenaMeta) -> ParseResult<()> {
        self.edits
            .push((self.strings.strings().len(), Edit::Delete(kind, id, *meta)));
        Ok(())
    }

    fn push(&mut self, st: Staging) -> ParseResult<()> {
        self.edits
            .push((self.strings.strings().len(), Edit::Upsert(st)));
        Ok(())
    }
}

impl Changes {
    fn replay(self, overlay: &mut CompactDiffOverlay) -> ParseResult<()> {
        let strings = self.strings.into_strings();
        let mut ids = Vec::with_capacity(strings.len());
        ids.push(0);
        let mut remaining = strings.iter().skip(1);
        for (interned, edit) in self.edits {
            // An interner overflow competes with version refusals and
            // XML or attribute errors at its original source position.
            for s in remaining.by_ref().take(interned - ids.len()) {
                ids.push(overlay.intern(s)?);
            }
            edit.apply(&ids, overlay)?;
        }
        // The span may have failed after interning part of an object.
        for s in remaining {
            overlay.intern(s)?;
        }
        Ok(())
    }
}

impl Edit {
    fn apply(self, ids: &[u32], overlay: &mut CompactDiffOverlay) -> ParseResult<()> {
        // These slots come from the span's string interner. The signed
        // numeric uid is parsed separately and never enters this table.
        let remap = |slot: u32| -> ParseResult<u32> {
            let index = usize::try_from(slot)
                .map_err(|_| Error::internal("OSC ingest string slot does not fit usize"))?;
            Ok(ids[index])
        };
        match self {
            Self::Upsert(mut st) => {
                st.meta.user_id = remap(st.meta.user_id)?;
                for key in &mut st.tag_keys {
                    *key = remap(*key)?;
                }
                for (_, _, role) in &mut st.members {
                    *role = remap(*role)?;
                }
                overlay.push(st)
            }
            Self::Delete(kind, id, mut meta) => {
                meta.user_id = remap(meta.user_id)?;
                overlay.delete(kind, id, &meta)
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use std::io::Write;

    use super::*;
    use crate::host::Host;
    use crate::osc::parse::parse_osc_file_into_until;
    use crate::osc::sorted::SortedDiff;

    const SMALL_BATCHES: Ingest = Ingest {
        gzip_min: 0,
        xml_min: 0,
        framing: Framing {
            target: 128,
            ceiling: OSC_SPAN_CEILING_BYTES,
        },
    };

    fn parse_both(
        path: &Path,
        allow_regression: bool,
    ) -> (ParseResult<SortedDiff>, ParseResult<SortedDiff>) {
        let host = Host::for_tests();
        let entered = host.entered();
        let mut serial = CompactDiffOverlay::new();
        let mut parallel = CompactDiffOverlay::new();
        serial.allow_version_regression(allow_regression);
        parallel.allow_version_regression(allow_regression);
        let serial_result = parse_osc_file_into_until(
            path,
            &mut serial,
            HiddenUpserts::AsDelete,
            &entered.invocation,
        );
        let parallel_result = host.executor.install(|| {
            parse(
                path,
                &mut parallel,
                &entered,
                Parallelism::from_jobs(2),
                SMALL_BATCHES,
            )
        });
        (
            serial_result.map(|()| serial.into_sorted()),
            parallel_result.map(|()| parallel.into_sorted()),
        )
    }

    fn write_gzip(path: &Path, xml: &str) {
        let mut encoder = flate2::write::GzEncoder::new(
            std::fs::File::create(path).expect("create gzip fixture"),
            flate2::Compression::fast(),
        );
        encoder
            .write_all(xml.as_bytes())
            .expect("write gzip fixture");
        encoder.finish().expect("finish gzip fixture");
    }

    #[test]
    fn parallel_and_serial_freeze_the_same_diff() {
        let scratch = crate::path_guard::tests::scratch();
        let text = "a>b".repeat(128);
        // The first batch target falls inside the first tag's quoted value.
        // The next span can only begin after that node, so the later edits
        // of node 7 have to resolve across a span boundary.
        let xml = format!(
            r#"<osmChange version='0.6'><modify>
            <node id="7" version="9" lat="1" lon="2" user="one">
                <tag k="name" v="{text}"/>
            </node>
            <node id="7" version="9" lat="3" lon="4" user="two"><tag k="name" v="second"/></node>
            <way id="8" version="4" user="one"><nd ref="7"/><tag k="name" v="way"/></way>
            <relation id="9" version="3"><member type="way" ref="8" role="name"/></relation>
            <node id="10" version="3" lat="5" lon="6"/>
            <relation id="9"><member type="node" ref="7" role="second"/></relation>
            <node id="10" version="4" visible="&#102;alse"><tag k="discard" v="valid"/></node>
            </modify><delete><node id="7" user="two"/></delete></osmChange>"#,
        );
        for gzip in [false, true] {
            let path = scratch
                .path()
                .join(if gzip { "input.osc.gz" } else { "input.osc" });
            if gzip {
                write_gzip(&path, &xml);
            } else {
                std::fs::write(&path, &xml).expect("write plain OSC fixture");
            }
            let (serial, parallel) = parse_both(&path, false);
            let parallel = parallel.expect("parse with the executor");
            assert_eq!(parallel, serial.expect("parse serially"));
            assert_eq!(parallel.deleted(ElementKind::Node), &[7, 10]);
            crate::test_support::assert_err_kind!(
                parallel.check_base_version(ElementKind::Node, 7, Err(0), Some(10)),
                crate::ErrorKind::VersionRegression {
                    version: 9,
                    held: 10,
                    in_base: true,
                    ..
                }
            );
        }
    }

    #[test]
    fn parallel_reports_the_first_serial_error() {
        let scratch = crate::path_guard::tests::scratch();
        let path = scratch.path().join("bad.osc");
        let text = "x".repeat(256);
        let head = format!(
            r#"<osmChange version='0.6'><modify><node id="7" version="8" lat="1" lon="2">
            <tag k="name" v="{text}"/></node>"#,
        );
        for (tail, version_wins) in [
            // The version check for a hidden upsert happens at its start.
            (
                r#"<node id="7" version="7" visible="false"><tag k="missing"/></node>"#,
                true,
            ),
            // A regular upsert validates children before its version check.
            (
                r#"<node id="7" version="7" lat="1" lon="2"><tag k="missing"/></node>"#,
                false,
            ),
            // A later version must not hide the earlier cross-span regression.
            (
                r#"<node id="7" version="7" lat="1" lon="2"/><node id="7" version="9" lat="1" lon="2"/>"#,
                true,
            ),
            // A framer fallback may see a later XML failure before replay
            // finds the earlier malformed attribute.
            (
                r#"<!----><node id="8" lat="1" lon="2"><tag k="missing"/></node>"#,
                false,
            ),
        ] {
            let xml = format!("{head}{tail}</wrong></osmChange>");
            std::fs::write(&path, xml).expect("write malformed OSC fixture");
            let (serial, parallel) = parse_both(&path, false);
            let serial = serial.expect_err("serial parser must refuse");
            let parallel = parallel.expect_err("parallel parser must refuse");
            assert_eq!(parallel.report(), serial.report());
            if version_wins {
                assert!(matches!(
                    parallel.kind(),
                    crate::ErrorKind::VersionRegression {
                        id: 7,
                        held: 8,
                        version: 7,
                        ..
                    }
                ));
            } else {
                assert!(matches!(
                    parallel.kind(),
                    crate::ErrorKind::InvalidData { .. }
                ));
                assert!(parallel.report().contains("missing attribute 'v'"));
            }
        }

        std::fs::write(
            &path,
            format!(r#"{head}<node id="7" version="7" lat="5" lon="6"/></modify></osmChange>"#),
        )
        .expect("write version regression fixture");
        let (serial, parallel) = parse_both(&path, true);
        assert_eq!(
            parallel.expect("parallel parser allows regression"),
            serial.expect("serial parser allows regression")
        );
    }

    #[test]
    fn parallel_reports_an_earlier_span_before_later_xml_and_gzip_failures() {
        let scratch = crate::path_guard::tests::scratch();
        let path = scratch.path().join("bad.osc.gz");
        let text = "x".repeat(256);
        let xml = format!(
            r#"<osmChange version='0.6'><modify>
            <node id="1" lat="1" lon="2"><tag k="name" v="{text}"/></node>
            <node id="2" lat="1" lon="2"><tag k="missing"/><tag k="name" v="{text}"/></node>
            <node id="3" lat="1" lon="2"></way></modify></osmChange>"#,
        );
        write_gzip(&path, &xml);
        let mut compressed = std::fs::read(&path).expect("read gzip fixture");
        let checksum = compressed.len() - 8;
        compressed[checksum] ^= 1;
        std::fs::write(&path, compressed).expect("write corrupt gzip fixture");
        let (serial, parallel) = parse_both(&path, false);
        let parallel = parallel.expect_err("parallel parser must refuse");
        assert_eq!(
            parallel.report(),
            serial.expect_err("serial parser must refuse").report()
        );
        assert!(parallel.report().contains("missing attribute 'v'"));
    }
}
