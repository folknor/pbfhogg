//! `merge-changes --simplify`: the last change per object, on the streaming
//! path's readers.
//!
//! # Shape
//!
//! 1. **Render.** The default path's readers lex every input into batches
//!    ([`stream::collect`]); pool workers replay each batch into an indexed
//!    [`ByteSink`], writing plain XML and recording, per element, its kind,
//!    ID, action, version claim and byte range. Every input is read and
//!    checked to its end before anything below runs, so an input failure
//!    always outranks a version regression.
//! 2. **Dedupe.** One key per change, `(kind, id, batch, element)`, where
//!    batches are numbered in input then batch order: the key's position
//!    part is the change's place in the concatenated input. A parallel sort
//!    groups each object's changes in that order. Per group the first claim
//!    seeds the [`VersionFloor`] and every later claim is admitted, then
//!    raised, exactly as a serial pass in input order would; the group's
//!    last change survives. When several objects regress, the one at the
//!    smallest position is reported: the one a serial pass meets first.
//!    With `--allow-version-regression` no floor is kept.
//! 3. **Emit.** Survivors come out in canonical OSM order (kind, then `0`,
//!    the negative IDs by magnitude, the positives), split into
//!    create, modify and delete groups. Each group is cut into chunks of
//!    `len.div_ceil(workers)` survivors (so at most one per worker); a chunk
//!    is one `<action>` section and, under gzip, one member. Plain output
//!    writes the surviving elements' rendered bytes through the staged
//!    writer's fixed-size buffer. Gzip compresses each chunk on a worker
//!    and drains the members in order. Differential tests hold both paths
//!    to the bytes produced by writing owned elements.
//!
//! # Memory
//!
//! The rendered XML of every input change plus a 40-byte record and 24-byte
//! key per change, instead of every change as owned strings and vectors. A
//! superseded change's bytes stay in their batch until the run ends. The
//! output bytes depend on the worker count (and through `-j 0` on the
//! host's core count) while the changes and their order do not.
//!
//! A packed descriptor was estimated to save about 1 GB on the
//! instrumented planet week. Revisit when the record and key materially
//! contribute to a clean-run peak that prevents the workload from fitting
//! its target host. The instrumented peak predates later tokenizer and
//! plain-output changes. See reference/performance/merge-changes.md.
//!
//! # Considered and declined
//!
//! - **Streaming the chunks to the output in order** as they finish (all
//!   three groups in one lane-capped window, the calling thread writing),
//!   instead of collecting them before the drain. Measured neutral on
//!   planet, a week of dailies, `.osc.gz`, 32 workers (2026-11-26, host
//!   bygg, against 5affed23): 4393 and 4498 ms baseline, 4403 and 4422 ms
//!   streamed, no lower peak, because the rendered batches dominate it;
//!   `reference/performance/merge-changes.md` has the cells, including
//!   the later plain output change that avoids a second uncompressed copy.
//! - **Rendering only survivors** from compact parsed records reduced per
//!   object. On that measured gzip workload 3.2 percent of changes were
//!   superseded and
//!   rendering overlaps the per-input lexing; dedupe as a whole (key
//!   build, sort, floor scan) took about 240 ms of 4.4 s. How much render
//!   work the losers carry, and how much smaller a record holding what is
//!   re-emitted would be than its XML, are not measured. Bounding memory
//!   outright needs scratch, which `--simplify` refuses by contract. The
//!   open memory lever is the per-change record and key, about 1.7 GB at
//!   26 M changes.

use std::io::Write;

use quick_xml::Writer;
use quick_xml::events::{BytesEnd, BytesStart, Event};
use rayon::prelude::*;

use super::emit::{ByteSink, Element};
use super::stream;
use super::{Action, OscWriter, action_tag, build_postlude_bytes, build_prelude_bytes};
use crate::ElementKind;
use crate::osc::version_floor::VersionFloor;
use crate::osc::xml_parse::LexBatch;

/// One rendered batch: plain XML and the elements written into it.
struct Rendered {
    xml: Vec<u8>,
    elements: Vec<Element>,
}

impl Rendered {
    fn bytes(&self, element: &Element) -> &[u8] {
        &self.xml[element.start..element.end]
    }
}

fn render_batch(batch: &LexBatch, path: &std::path::Path) -> crate::Result<Rendered> {
    let mut writer = OscWriter::new_buf(false);
    let mut open_action: Option<Action> = None;
    let mut count = 0u64;
    let mut elements = Vec::new();
    {
        let mut sink =
            ByteSink::with_index(&mut writer, &mut open_action, &mut count, &mut elements);
        batch.replay(&mut sink, path)?;
    }
    // The open action section is never closed: only element ranges are read.
    Ok(Rendered {
        xml: writer.writer.into_inner(),
        elements,
    })
}

/// A change's sort key: object (kind, then the ID's canonical ordinal, so
/// survivors come out in OSM order, negative IDs included), then place in
/// the concatenated input.
type Key = (ElementKind, u64, u32, u32);

/// Returns `(changes in, changes out)`.
pub(super) fn run(
    plan: &stream::Plan<'_>,
    output: &crate::output::BoundOutput,
    worker_count: usize,
    allow_version_regression: bool,
) -> crate::Result<(u64, u64)> {
    let cancel = plan.cancel;
    for path in plan.inputs {
        if let Ok(meta) = std::fs::metadata(path) {
            cancel.counter("merge_changes_input_bytes", meta.len());
        }
    }

    cancel.marker("MERGECHANGES_PARALLEL_PARSE_START");
    let per_input = stream::collect(plan, &render_batch)?;
    let mut batches: Vec<Rendered> = Vec::new();
    for input in per_input {
        let changes: usize = input.iter().map(|b| b.elements.len()).sum();
        cancel.counter("merge_changes_changes_per_osc", changes);
        batches.extend(input);
    }
    cancel.marker("MERGECHANGES_PARALLEL_PARSE_END");
    cancel.check()?;

    cancel.marker("MERGECHANGES_SIMPLIFY_START");
    let changes_in: usize = batches.iter().map(|b| b.elements.len()).sum();
    cancel.counter("merge_changes_changes_in", changes_in);
    let groups = dedupe(plan, &batches, changes_in, allow_version_regression)?;
    cancel.marker("MERGECHANGES_SIMPLIFY_END");
    // Stage boundary: the sort and scan above have no checkpoint of their own.
    cancel.check()?;

    let changes_out = groups.iter().map(Vec::len).sum::<usize>();
    cancel.marker("MERGECHANGES_PARALLEL_EMIT_START");
    if plan.is_gz {
        write_gzip(plan, output, worker_count, batches, &groups)?;
    } else {
        write_plain(plan, output, worker_count, batches, &groups)?;
    }
    cancel.marker("MERGECHANGES_DRAIN_END");
    cancel.marker("MERGECHANGES_WRITE_FINISH_START");
    cancel.marker("MERGECHANGES_WRITE_FINISH_END");

    Ok((changes_in as u64, changes_out as u64))
}

fn write_plain(
    plan: &stream::Plan<'_>,
    output: &crate::output::BoundOutput,
    worker_count: usize,
    batches: Vec<Rendered>,
    groups: &[Vec<(u32, u32)>; 3],
) -> crate::Result<()> {
    let cancel = plan.cancel;
    let mut out = output.writer()?;
    out.write_all(&build_prelude_bytes(false)?)?;
    for (action, group) in [Action::Create, Action::Modify, Action::Delete]
        .into_iter()
        .zip(groups)
    {
        if group.is_empty() {
            continue;
        }
        let chunk_len = group.len().div_ceil(worker_count).max(1);
        let tag = action_tag(action);
        for chunk in group.chunks(chunk_len) {
            // Reset the XML writer at each action boundary, as for a gzip
            // member. The staged writer buffers the borrowed element bytes.
            let mut writer = Writer::new_with_indent(&mut out, b' ', 2);
            writer.write_event(Event::Start(BytesStart::new(tag)))?;
            let sink = writer.get_mut();
            for &(batch, element) in chunk {
                let rendered = &batches[batch as usize];
                sink.write_all(rendered.bytes(&rendered.elements[element as usize]))?;
            }
            writer.write_event(Event::End(BytesEnd::new(tag)))?;
        }
        #[cfg(pbfhogg_test_hooks)]
        cancel_at_group(cancel);
        cancel.check()?;
    }
    drop(batches);
    cancel.marker("MERGECHANGES_PARALLEL_EMIT_END");

    cancel.marker("MERGECHANGES_DRAIN_START");
    out.write_all(&build_postlude_bytes(false)?)?;
    out.finish()
}

fn write_gzip(
    plan: &stream::Plan<'_>,
    output: &crate::output::BoundOutput,
    worker_count: usize,
    batches: Vec<Rendered>,
    groups: &[Vec<(u32, u32)>; 3],
) -> crate::Result<()> {
    let cancel = plan.cancel;
    let mut all_chunks: Vec<Vec<u8>> = Vec::new();
    for (action, group) in [Action::Create, Action::Modify, Action::Delete]
        .into_iter()
        .zip(groups)
    {
        if group.is_empty() {
            continue;
        }
        let chunk_len = group.len().div_ceil(worker_count).max(1);
        let chunks: crate::Result<Vec<Vec<u8>>> = group
            .par_chunks(chunk_len)
            .map(|chunk| -> crate::Result<Vec<u8>> {
                let mut writer = OscWriter::new_buf(true);
                writer.write_event(Event::Start(BytesStart::new(action_tag(action))))?;
                // Raw bytes, not events: an element leaves the writer's indent
                // state as it found it, so the closing tag below indents as it
                // would after writing the elements one event at a time.
                let buf = writer.writer.get_mut();
                for &(batch, element) in chunk {
                    let rendered = &batches[batch as usize];
                    buf.extend_from_slice(rendered.bytes(&rendered.elements[element as usize]));
                }
                writer.write_event(Event::End(BytesEnd::new(action_tag(action))))?;
                writer.into_inner()
            })
            .collect();
        all_chunks.extend(chunks?);
        #[cfg(pbfhogg_test_hooks)]
        cancel_at_group(cancel);
        cancel.check()?;
    }
    drop(batches);
    cancel.marker("MERGECHANGES_PARALLEL_EMIT_END");

    cancel.marker("MERGECHANGES_DRAIN_START");
    let mut out = output.writer()?;
    out.write_all(&build_prelude_bytes(true)?)?;
    for bytes in &all_chunks {
        out.write_all(bytes)?;
    }
    out.write_all(&build_postlude_bytes(true)?)?;
    out.finish()
}

/// Trip the token under `simplify_cancel_at_group`.
#[cfg(pbfhogg_test_hooks)]
fn cancel_at_group(cancel: &crate::host::Recorder) {
    let armed = &cancel.faults().simplify_cancel_at_group;
    if armed.swap(false, std::sync::atomic::Ordering::SeqCst) {
        cancel.cancel();
    }
}

/// Each object's surviving change as `(batch, element)`, in canonical OSM
/// order, grouped create, modify, delete.
fn dedupe(
    plan: &stream::Plan<'_>,
    batches: &[Rendered],
    changes_in: usize,
    allow_version_regression: bool,
) -> crate::Result<[Vec<(u32, u32)>; 3]> {
    let mut keys: Vec<Key> = Vec::with_capacity(changes_in);
    for (b, rendered) in batches.iter().enumerate() {
        let b = position(b)?;
        for (i, e) in rendered.elements.iter().enumerate() {
            keys.push((e.kind, crate::osm_id::osm_id_ordinal(e.id), b, position(i)?));
        }
    }
    if plan.lanes == usize::MAX {
        keys.par_sort_unstable();
    } else {
        sort_in_lanes(plan.executor, &mut keys, plan.lanes);
    }
    let element = |k: &Key| &batches[k.2 as usize].elements[k.3 as usize];

    let mut groups: [Vec<(u32, u32)>; 3] = [Vec::new(), Vec::new(), Vec::new()];
    // The regression a serial pass in input order would meet first.
    let mut first_regression: Option<(Key, i32, i32)> = None;
    for object in keys.chunk_by(|a, b| a.0 == b.0 && a.1 == b.1) {
        if !allow_version_regression {
            let mut floor = VersionFloor::default();
            let mut claims = object.iter();
            if let Some(first) = claims.next() {
                floor.raise(element(first).version);
            }
            for key in claims {
                let claim = element(key).version;
                if let Some(version) = claim
                    && let Err(held) = floor.admit(claim)
                {
                    let earlier =
                        first_regression.is_none_or(|(at, _, _)| (key.2, key.3) < (at.2, at.3));
                    if earlier {
                        first_regression = Some((*key, version, held));
                    }
                    break;
                }
                floor.raise(claim);
            }
        }
        let Some(last) = object.last() else {
            continue;
        };
        let slot = match element(last).action {
            Action::Create => 0,
            Action::Modify => 1,
            Action::Delete => 2,
        };
        groups[slot].push((last.2, last.3));
    }
    if let Some((key, version, held)) = first_regression {
        return Err(crate::error::new_version_regression(
            "merge-changes simplification",
            key.0,
            element(&key).id,
            version,
            held,
        ));
    }
    Ok(groups)
}

/// Sort `keys` with at most `lanes` jobs running at once on `executor`, in
/// place: split at the median (`select_nth_unstable`), then sort the halves
/// side by side with the lanes divided between them (the half sorted inline
/// spends its share too), down to one lane per piece. Keys are unique (they
/// carry their position), so the result is exactly the sorted sequence.
fn sort_in_lanes(executor: crate::host::ExecutorRef<'_>, keys: &mut [Key], lanes: usize) {
    if lanes <= 1 || keys.len() <= 1 {
        keys.sort_unstable();
        return;
    }
    let mid = keys.len() / 2;
    keys.select_nth_unstable(mid);
    let (left, right) = keys.split_at_mut(mid);
    // `right[0]` is the median, already in place.
    let right = right.get_mut(1..).unwrap_or_default();
    let left_lanes = lanes / 2;
    let right_lanes = lanes - left_lanes;
    executor.scope(|scope| {
        scope.spawn(move |_| sort_in_lanes(executor, left, left_lanes));
        sort_in_lanes(executor, right, right_lanes);
    });
}

fn position(i: usize) -> crate::Result<u32> {
    u32::try_from(i)
        .map_err(|_| crate::Error::internal("merge-changes: more than 4 Gi batches or elements"))
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    /// The lane-bounded sort yields exactly the plain sort, at any lane
    /// count, on lengths around the split points.
    #[test]
    fn sort_in_lanes_matches_sort_unstable() {
        let pool = rayon::ThreadPoolBuilder::new()
            .num_threads(3)
            .build()
            .unwrap();
        let kinds = [ElementKind::Node, ElementKind::Way, ElementKind::Relation];
        let mut state = 0x9e37_79b9_u64;
        for len in [0_u32, 1, 2, 3, 7, 64, 1000] {
            let keys: Vec<Key> = (0..len)
                .map(|i| {
                    state = state
                        .wrapping_mul(6_364_136_223_846_793_005)
                        .wrapping_add(1);
                    let kind = kinds[usize::try_from(state >> 62).unwrap() % 3];
                    let id = i64::try_from((state >> 20) % 50).unwrap() - 25;
                    (kind, crate::osm_id::osm_id_ordinal(id), i / 10, i % 10)
                })
                .collect();
            let mut expected = keys.clone();
            expected.sort_unstable();
            for lanes in 1..=7 {
                let mut got = keys.clone();
                pool.install(|| {
                    sort_in_lanes(crate::host::ExecutorRef::Pool(&pool), &mut got, lanes);
                });
                assert_eq!(got, expected, "len={len} lanes={lanes}");
            }
        }
    }
}
