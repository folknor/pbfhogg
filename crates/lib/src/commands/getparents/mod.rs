//! Reverse lookup: find ways/relations referencing given IDs. Equivalent to `osmium getparents`.
//!
//! HeaderWalker-driven schedule: pread only the blob kinds whose bodies can
//! contribute matches. Workers decode and scan; a reorder buffer delivers
//! owned blocks to the writer in file order.
//!
//! Node blobs are read only for `--add-self`, and then only those whose
//! claimed ID range holds a queried node, so the ~75 % of planet bytes that
//! nodes occupy stay unread. Way blobs are all read when a node is queried
//! (any way may ref it), otherwise only for `--add-self` of a way whose ID
//! the blob's claimed range holds; relation blobs when the query is
//! non-empty. `Selection` is that rule, applied by both arms.

use super::getid::{ElementIds, SelectedEncoder, element_key};
use super::{HeaderOverrides, flush_local, writer_from_header_bytes};
use crate::ElementKind;
use crate::blob::{BlobKind, decode_blob_to_headerblock};
use crate::block_builder::{BlockBuilder, OwnedBlock};
use crate::read::block::{Selection as RecordSelection, SelectionRefs};
use crate::read::header_walker::{HeaderWalker, ScanArm};
use crate::read::input::{InputSource, PinnedInput};
use crate::tunables::FULL_SCAN_ARM_MIN_BLOBS;
use crate::write::WriteOptions;
use crate::{ElementReader, MemberId};

use super::Result;

/// Options for the getparents command.
pub struct GetparentsOptions {
    /// Also include the queried objects themselves in the output.
    pub add_self: bool,
}

/// Statistics from a getparents operation.
pub struct GetparentsStats {
    pub nodes_written: u64,
    pub ways_written: u64,
    pub relations_written: u64,
}

impl GetparentsStats {
    pub fn write_summary(&self, w: &mut impl std::io::Write) -> std::io::Result<()> {
        let total = self.nodes_written + self.ways_written + self.relations_written;
        writeln!(
            w,
            "Wrote {total} elements: {} nodes, {} ways, {} relations",
            self.nodes_written, self.ways_written, self.relations_written,
        )?;

        Ok(())
    }
}

/// Find parent ways/relations referencing the given IDs.
///
/// Every route opens the input more than once (the indexdata probe, the
/// arm estimate on indexed input, then the header walker or the streaming
/// reader), so the input must be a regular file
/// (`InvalidArgument` otherwise) and is pinned for the run before any of
/// them (see [`PinnedInput`] and [`InputSource::pin`]); a caller may pin it
/// first and pass the pin. Where a later open cannot reach the pinned file,
/// an input replaced mid-run fails with `InputReplaced`.
pub fn getparents<'a>(
    input: impl Into<InputSource<'a>>,
    output: impl crate::output::BindOutput,
    ids: &ElementIds,
    opts: &GetparentsOptions,
    write: &WriteOptions,
    overrides: &HeaderOverrides,
    host: &crate::host::Host,
) -> Result<GetparentsStats> {
    let host = &host.enter()?;
    let output = crate::output::bind_unissued(output, &host.invocation)?;
    host.invocation.check()?;
    let result = getparents_to(input, &output, ids, opts, write, overrides, host)?;
    output.publish()?;
    Ok(result)
}

/// [`getparents`] writing to a borrowed output it does not publish.
#[hotpath::measure]
pub(crate) fn getparents_to<'a>(
    input: impl Into<InputSource<'a>>,
    output: &crate::output::BoundOutput,
    ids: &ElementIds,
    opts: &GetparentsOptions,
    write: &WriteOptions,
    overrides: &HeaderOverrides,
    host: &crate::host::Entered<'_>,
) -> Result<GetparentsStats> {
    let (_, stats) = getparents_dispatched(
        input,
        output,
        ids,
        opts,
        write,
        overrides,
        FULL_SCAN_ARM_MIN_BLOBS,
        host,
    )?;
    Ok(stats)
}

/// Test instrument for exercising the FullScan arm on small fixtures: runs
/// [`getparents`] with the blob-count dispatch threshold replaced by
/// `min_blobs`. The input is pinned as in [`getparents`].
///
/// Not part of the supported library surface: it exists for this crate's
/// own tests and for the CLI's hidden `--full-scan-min-blobs` flag, and may
/// change or disappear without a deprecation cycle. It is public only
/// because those callers live in other crates, and compiled only under the
/// `pbfhogg_test_hooks` compiler cfg, which no Cargo feature enables. The
/// threshold is otherwise a constant, not a tuning knob (see
/// `crates/lib/src/tunables.rs`).
#[cfg(pbfhogg_test_hooks)]
#[doc(hidden)]
#[allow(clippy::too_many_arguments)]
pub fn getparents_with_min_blobs<'a>(
    input: impl Into<InputSource<'a>>,
    output: impl crate::output::BindOutput,
    ids: &ElementIds,
    opts: &GetparentsOptions,
    write: &WriteOptions,
    overrides: &HeaderOverrides,
    min_blobs: u64,
    host: &crate::host::Host,
) -> Result<GetparentsStats> {
    let host = &host.enter()?;
    let output = crate::output::bind_unissued(output, &host.invocation)?;
    host.invocation.check()?;
    let result =
        getparents_with_min_blobs_to(input, &output, ids, opts, write, overrides, min_blobs, host)?;
    output.publish()?;
    Ok(result)
}

/// [`getparents_with_min_blobs`] writing to a borrowed output it does not publish.
#[cfg(pbfhogg_test_hooks)]
#[allow(clippy::too_many_arguments)]
pub(crate) fn getparents_with_min_blobs_to<'a>(
    input: impl Into<InputSource<'a>>,
    output: &crate::output::BoundOutput,
    ids: &ElementIds,
    opts: &GetparentsOptions,
    write: &WriteOptions,
    overrides: &HeaderOverrides,
    min_blobs: u64,
    host: &crate::host::Entered<'_>,
) -> Result<GetparentsStats> {
    getparents_dispatched(input, output, ids, opts, write, overrides, min_blobs, host)
        .map(|(_, stats)| stats)
}

/// Pin the input, dispatch on the blob-count estimate, then run the
/// selected arm. Returns the arm alongside the stats so tests can inject
/// `min_blobs` and assert which arm auto-dispatch actually executed.
#[allow(clippy::too_many_arguments)]
fn getparents_dispatched<'a>(
    input: impl Into<InputSource<'a>>,
    output: &crate::output::BoundOutput,
    ids: &ElementIds,
    opts: &GetparentsOptions,
    write: &WriteOptions,
    overrides: &HeaderOverrides,
    min_blobs: u64,
    host: &crate::host::Entered<'_>,
) -> Result<(ScanArm, GetparentsStats)> {
    // Every route opens the input more than once, each open its own open
    // file description: the indexdata probe, the arm estimate (indexed
    // input only), then the header walker (whose descriptor serves the
    // classify pool) or the streaming reader. Each is derived from this one
    // pin, so a file renamed over the input mid-run cannot be read partly
    // from each: where `/proc/self/fd` reopens the pin every open reaches
    // the pinned file, otherwise on Unix a replaced input fails the run
    // (`PinnedInput` says what it does off Unix). Taken before any other
    // open of the input; a caller's pin is used as it is.
    let pin = input.into().pin(host)?;
    let input = &pin;
    let arm = super::dispatch_scan_arm(
        input,
        super::has_indexdata_in(input, write.direct_reads, host)?,
        min_blobs,
        host,
    )?;
    let stats = getparents_with_arm(input, output, ids, opts, write, overrides, arm, host)?;
    Ok((arm, stats))
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn getparents_with_arm(
    input: &PinnedInput,
    output: &crate::output::BoundOutput,
    ids: &ElementIds,
    opts: &GetparentsOptions,
    write: &WriteOptions,
    overrides: &HeaderOverrides,
    arm: ScanArm,
    host: &crate::host::Entered<'_>,
) -> Result<GetparentsStats> {
    match arm {
        ScanArm::Walker => getparents_walker(input, output, ids, opts, write, overrides, host),
        ScanArm::FullScan => getparents_pipelined(input, output, ids, opts, write, overrides, host),
    }
}

/// Which data blobs can contribute a match, judged from each blob's
/// indexdata claim. The one rule both arms select by, from the header,
/// before a rejected blob's payload is fetched: the walker schedules
/// through it, the full scan's pipeline passes over through it.
///
/// - node blob: only a queried node itself (`--add-self`), so only when the
///   claimed ID range holds a queried node ID;
/// - way blob: any way may reference a queried node, whatever its own ID,
///   so every way blob when a node is queried; otherwise only a queried way
///   itself (`--add-self`), so only when the claimed range holds a queried
///   way ID;
/// - relation blob: any relation may reference a queried ID, so every
///   relation blob when anything is queried (a relation's own ID range says
///   nothing about its members, which is why `--add-self` of a relation
///   adds no range test here).
///
/// An unindexed blob is kept: its kind and range are unknown. The kind and
/// range claims are believed (`reference/indexdata-trust.md`): a node or way
/// blob whose range understates its IDs is skipped with the queried element
/// in it, as `getid` skips one. A blob that is read still has its kind claim
/// refused at decode.
///
/// Reading every way blob for a node query, and every relation blob for any
/// query, is structural: a parent is found through its refs and members,
/// which no indexdata claim describes. Only a reverse index from referenced
/// IDs to blobs, bound to the exact file, would narrow it, and that pays
/// only for repeated queries against one file. On the full-scan arm of a
/// regular file the blobs this rule rejects are not read at all
/// (`read::positional_source`), so the wall is the read of the selected
/// kinds' bytes: for a node query, the way and relation sections.
struct Selection<'q> {
    ids: &'q ElementIds,
    add_self: bool,
    any_nodes: bool,
    any_query: bool,
}

impl<'q> Selection<'q> {
    fn new(ids: &'q ElementIds, opts: &GetparentsOptions) -> Self {
        let any_nodes = ids.node_ids.has_any();
        Self {
            ids,
            add_self: opts.add_self,
            any_nodes,
            any_query: any_nodes || ids.way_ids.has_any() || ids.relation_ids.has_any(),
        }
    }

    fn wants(&self, index: Option<&crate::blob_meta::BlobIndex>) -> bool {
        let Some(index) = index else {
            return true;
        };
        let (min, max) = (index.min_id, index.max_id);
        match index.kind {
            ElementKind::Node => self.add_self && self.ids.node_ids.any_in_numeric_range(min, max),
            ElementKind::Way => {
                self.any_nodes || (self.add_self && self.ids.way_ids.any_in_numeric_range(min, max))
            }
            ElementKind::Relation => self.any_query,
        }
    }
}

/// The full scan arm's transform: a data blob [`Selection`] refuses is
/// passed over by its header, before anything of it is fetched, as the
/// walker arm passes it over (`DecodeTransform::wants`); every other data
/// blob goes through [`parents_in`], and its output is framed on the worker.
struct SelectedParents<'q, 'l> {
    selection: Selection<'q>,
    coords: crate::owned::WayCoords,
    limits: &'l crate::commands::split::Limits,
    metrics: &'l crate::write::metrics::WriterMetrics,
    /// Data blobs this read passed over by the selection.
    skipped: &'l std::sync::atomic::AtomicU64,
}

impl crate::read::pipeline::DecodeTransform for SelectedParents<'_, '_> {
    type Out = (Vec<crate::writer::EncodedFrame>, (u64, u64, u64));
    const PARSE_INDEXDATA: bool = true;

    fn selects(&self) -> bool {
        true
    }

    fn wants(&self, header: &crate::blob::WireBlobHeader) -> bool {
        self.selection.wants(header.index().as_ref())
    }

    fn passed_over(&self) {
        self.skipped
            .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    }

    fn apply(
        &self,
        blob: &crate::blob::Blob,
        decode: crate::read::pipeline::Decoder<'_>,
    ) -> Option<crate::Result<Self::Out>> {
        if blob.get_type() != crate::blob::BlobType::OsmData {
            return None;
        }
        let (ids, add_self) = (self.selection.ids, self.selection.add_self);
        let selected =
            decode.buffer(|buffer| parents_in(buffer, ids, add_self, self.coords, self.limits));
        // Framed once the blob's buffer is back in the pool.
        Some(selected.and_then(|(blocks, counts)| {
            let frames = crate::commands::split::frame_fitted(blocks, self.limits, self.metrics)?;
            Ok((frames, counts))
        }))
    }
}

#[allow(clippy::too_many_lines)]
fn getparents_walker(
    input: &PinnedInput,
    output: &crate::output::BoundOutput,
    ids: &ElementIds,
    opts: &GetparentsOptions,
    write: &WriteOptions,
    overrides: &HeaderOverrides,
    host: &crate::host::Entered<'_>,
) -> Result<GetparentsStats> {
    let selection = Selection::new(ids, opts);

    host.invocation.marker("GETPARENTS_SCHEDULE_START");
    // Windows allowed: on a cold file of dense frames the walker reads
    // headers a window at a time and advises the stretch after it, which
    // reads rejected payloads too; probes alone walked a Germany-sized file
    // at one device round trip per frame (6.0 s cold against 0.64 s warm,
    // bygg). A rejected payload still owes no readability: a failed window
    // is retried for the needed bytes alone. Whether helpers that read
    // headers only should replace the windows here is pbfhogg#103's.
    let mut walker = HeaderWalker::open(input, host)?;
    let mut header_block: Option<crate::HeaderBlock> = None;
    let mut schedule: Vec<crate::scan::classify::ScheduledBlob> = Vec::new();
    let mut blobs_skipped: u64 = 0;

    walker.with_header_helpers(&host.invocation, |walker| -> Result<()> {
        while let Some(meta) = walker.next_header()? {
            match meta.blob_type {
                BlobKind::OsmHeader if header_block.is_none() => {
                    // Read once, into a buffer that does not outlive the header.
                    let mut header_buf = crate::read::read_buf::ReadBuf::default();
                    let data = walker
                        .pread_data(meta.data_offset, meta.data_size, &mut header_buf)
                        .map_err(|e| walker.locate_meta(&meta, e))?;
                    header_block = Some(
                        decode_blob_to_headerblock(data)
                            .map_err(|e| walker.locate_meta(&meta, e))?,
                    );
                }
                BlobKind::OsmData => {
                    // The selection prunes indexed blobs for every query (by
                    // kind, or by claimed ID range for `--add-self`), so a
                    // retained unindexed blob is always worth the note.
                    walker.observe_filter_index(meta.index.as_ref());
                    if selection.wants(meta.index.as_ref()) {
                        // The walk has already refused a payload running past
                        // EOF, so the schedule's preads stay in the file.
                        schedule.push(crate::scan::classify::ScheduledBlob::from_meta(
                            &meta,
                            crate::scan::classify::KindClaims::Refuse,
                        )?);
                    } else {
                        blobs_skipped += 1;
                    }
                }
                _ => {}
            }
        }
        Ok(())
    })?;

    host.invocation.counter(
        "walk_actual_osmdata_blobs",
        u64::try_from(schedule.len())
            .unwrap_or(u64::MAX)
            .saturating_add(blobs_skipped),
    );

    let shared_file = walker.input();
    drop(walker);

    let header = header_block.ok_or_else(|| crate::error::new_missing_header(input.path()))?;
    let coords = crate::owned::WayCoords::of_input(&header);

    host.invocation
        .counter("getparents_schedule_blobs", schedule.len());
    host.invocation
        .counter("getparents_blobs_skipped", blobs_skipped);
    host.invocation.marker("GETPARENTS_SCHEDULE_END");

    let header_bytes = super::output_header::build_one(
        &header,
        &super::output_header::OutputFacts::carry(coords.rewritten()),
        overrides,
        host,
    )?
    .bytes;
    let mut writer = writer_from_header_bytes(
        output,
        write.compression,
        &header_bytes,
        write.backend,
        host,
    )?;

    let mut stats = GetparentsStats {
        nodes_written: 0,
        ways_written: 0,
        relations_written: 0,
    };

    host.invocation.marker("GETPARENTS_DECODE_START");
    let limits = crate::commands::split::Limits::new(writer.compression());
    type ClassifyResult = crate::Result<(Vec<OwnedBlock>, (u64, u64, u64))>;

    // Results arrive in schedule order through the ordered pool, whose window
    // bounds the decoded output in flight. A write error ends the scan at
    // once (at planet scale, finishing the decode first would cost the whole
    // run before the error surfaced).
    crate::scan::classify::parallel_project_phase_ordered(
        &shared_file,
        &schedule,
        None,
        None,
        || (),
        |buffer, _state| -> ClassifyResult {
            parents_in(buffer, ids, opts.add_self, coords, &limits)
        },
        |_position, (blocks, (n, w, r))| {
            for block in blocks {
                writer.write_primitive_block_owned(block)?;
            }
            stats.nodes_written += n;
            stats.ways_written += w;
            stats.relations_written += r;
            Ok(())
        },
        host,
    )?;

    writer.flush()?;
    host.invocation.marker("GETPARENTS_DECODE_END");
    Ok(stats)
}

fn getparents_pipelined(
    input: &PinnedInput,
    output: &crate::output::BoundOutput,
    ids: &ElementIds,
    opts: &GetparentsOptions,
    write: &WriteOptions,
    overrides: &HeaderOverrides,
    host: &crate::host::Entered<'_>,
) -> Result<GetparentsStats> {
    // No `BlobFilter`: the selection needs the query's ID sets, which a
    // filter cannot borrow, so the transform carries it
    // (`DecodeTransform::wants`) and the pipeline applies it to each header,
    // as it applies a filter: a rejected payload is never fetched.
    let reader = ElementReader::open_in(input, write.direct_reads, host)?.refusing_kind_claims();
    let coords = crate::owned::WayCoords::of_input(reader.header());
    let header_bytes = super::output_header::build_one(
        reader.header(),
        &super::output_header::OutputFacts::carry(coords.rewritten()),
        overrides,
        host,
    )?
    .bytes;
    let mut writer = writer_from_header_bytes(
        output,
        write.compression,
        &header_bytes,
        write.backend,
        host,
    )?;
    let mut stats = GetparentsStats {
        nodes_written: 0,
        ways_written: 0,
        relations_written: 0,
    };

    host.invocation.marker("GETPARENTS_DECODE_START");
    let limits = crate::commands::split::Limits::new(writer.compression());
    let skipped = std::sync::atomic::AtomicU64::new(0);
    let transform = SelectedParents {
        selection: Selection::new(ids, opts),
        coords,
        limits: &limits,
        metrics: &host.invocation.metrics().writer,
        skipped: &skipped,
    };
    reader.for_each_fused_blob(transform, |(frames, (nodes, ways, relations))| {
        for frame in frames {
            writer.write_encoded_frame(frame)?;
        }
        stats.nodes_written += nodes;
        stats.ways_written += ways;
        stats.relations_written += relations;
        Ok(())
    })?;
    writer.flush()?;
    host.invocation.counter(
        "getparents_blobs_skipped",
        skipped.load(std::sync::atomic::Ordering::Relaxed),
    );
    host.invocation.marker("GETPARENTS_DECODE_END");
    Ok(stats)
}

/// Re-encode matching records in element order on either scan arm. A
/// relation or way is matched by its own refs, since another version of the
/// same ID can have different refs. Builders are allocated only on a hit.
fn parents_in(
    buffer: crate::read::block::BlockBuffer<'_>,
    ids: &ElementIds,
    add_self: bool,
    coords: crate::owned::WayCoords,
    limits: &crate::commands::split::Limits,
) -> Result<(Vec<OwnedBlock>, (u64, u64, u64))> {
    let block = buffer.for_selection()?;
    let mut output = Vec::new();
    let mut bb = None;
    let mut encoder = SelectedEncoder::new(coords);
    let mut counts = [0; 3];
    let any_nodes = ids.node_ids.has_any();
    block.visit_matching(
        add_self && any_nodes,
        |kind, id| {
            if add_self && ids.of(kind).get(id) {
                RecordSelection::KeepTags
            } else {
                RecordSelection::Discard
            }
        },
        Some(&|refs| match refs {
            SelectionRefs::Way(mut refs) => any_nodes && refs.any(|id| ids.node_ids.get(id)),
            SelectionRefs::Relation(mut members) => members.any(|member| match member {
                MemberId::Node(id) => ids.node_ids.get(id),
                MemberId::Way(id) => ids.way_ids.get(id),
                MemberId::Relation(id) => ids.relation_ids.get(id),
                MemberId::Unknown(..) => false,
            }),
        }),
        |element, keep_tags| {
            let (kind, _) = element_key(&element);
            encoder.write(
                bb.get_or_insert_with(BlockBuilder::new),
                &mut output,
                &element,
                keep_tags,
            )?;
            counts[usize::from(kind.ordinal())] += 1;
            Ok(())
        },
    )?;
    if let Some(mut bb) = bb {
        flush_local(&mut bb, &mut output)?;
        // Cut a rebuilt block the writer would refuse as too large.
        crate::commands::split::fit_blocks(&mut output, limits)?;
    }
    let [nodes, ways, relations] = counts;
    Ok((output, (nodes, ways, relations)))
}

#[cfg(test)]
mod tests {
    // Each scope owns its host. A run and the publication of its output
    // share that host's invocation (publication refuses another), so a run
    // and its bind take the same local host.
    use super::{
        FULL_SCAN_ARM_MIN_BLOBS, GetparentsOptions, ScanArm, getparents_dispatched,
        getparents_with_arm,
    };
    use crate::block_builder::{BlockBuilder, HeaderBuilder, MemberData};
    use crate::commands::getid::parse_ids;
    use crate::write::WriteOptions;
    use crate::writer::{Compression, PbfWriter};
    use crate::{Element, ElementKind, ElementReader, HeaderOverrides, MemberId};

    /// Compare the scoped selection with the full walk wherever block
    /// construction accepts the fixture or mutation.
    #[test]
    fn scoped_getparents_matches_the_full_element_walk() {
        use crate::read::wire_fixtures::{mutations, projection_fixtures};

        let queries: Vec<(Vec<&str>, bool)> = vec![
            (vec!["n8"], false),
            (vec!["n1"], false),
            (vec!["n99"], false),
            (vec!["n9", "w21"], false),
            (vec!["w21"], false),
            (vec!["r30"], false),
            (vec!["n3"], true),
            (vec!["n2"], true),
            (vec!["w20"], true),
            (vec!["r31"], true),
            (vec!["n12345"], true),
        ];
        let queries: Vec<_> = queries
            .into_iter()
            .map(|(specs, add_self)| {
                let specs: Vec<String> = specs.into_iter().map(str::to_owned).collect();
                (parse_ids(&specs).expect("ids"), add_self)
            })
            .collect();

        // The answer as comparable text: the encoded blocks and counts, or
        // the error message.
        let encoded =
            |r: crate::Result<(Vec<crate::block_builder::OwnedBlock>, (u64, u64, u64))>| match r {
                Ok((blocks, counts)) => {
                    let bytes: Vec<Vec<u8>> = blocks.iter().map(|b| b.bytes.clone()).collect();
                    format!("ok {bytes:?} {counts:?}")
                }
                Err(e) => format!("error {e}"),
            };

        for (what, bytes) in projection_fixtures() {
            let cases =
                std::iter::once(("as built".to_owned(), bytes.clone())).chain(mutations(&bytes));
            for (how, input) in cases {
                let Ok(block) = crate::PrimitiveBlock::from_vec(input.clone()) else {
                    continue;
                };
                for (ids, add_self) in &queries {
                    let (mut st, mut gr) = (Vec::new(), Vec::new());
                    let buffer = crate::read::block::BlockBuffer::new(
                        input.clone(),
                        None,
                        &mut st,
                        &mut gr,
                        None,
                    );
                    let actual = encoded(super::parents_in(
                        buffer,
                        ids,
                        *add_self,
                        crate::owned::WayCoords::Drop,
                        &crate::commands::split::Limits::new(
                            crate::write::compression::Compression::None,
                        ),
                    ));
                    let expected = encoded((|| {
                        let mut bb = BlockBuilder::new();
                        let mut output = Vec::new();
                        let mut counts = [0; 3];
                        let mut encoder =
                            super::SelectedEncoder::new(crate::owned::WayCoords::Drop);
                        for element in block.elements() {
                            let (kind, id) = super::element_key(&element);
                            let parent = match &element {
                                Element::Way(way) => way.refs().any(|id| ids.node_ids.get(id)),
                                Element::Relation(rel) => {
                                    rel.members().any(|member| match member.id {
                                        MemberId::Node(id) => ids.node_ids.get(id),
                                        MemberId::Way(id) => ids.way_ids.get(id),
                                        MemberId::Relation(id) => ids.relation_ids.get(id),
                                        MemberId::Unknown(..) => false,
                                    })
                                }
                                _ => false,
                            };
                            if parent || (*add_self && ids.of(kind).get(id)) {
                                encoder.write(&mut bb, &mut output, &element, true)?;
                                counts[usize::from(kind.ordinal())] += 1;
                            }
                        }
                        super::flush_local(&mut bb, &mut output)?;
                        let [nodes, ways, relations] = counts;
                        Ok((output, (nodes, ways, relations)))
                    })());
                    assert_eq!(actual, expected, "{what}, {how}, add_self {add_self}");
                }
            }
        }
    }

    type EncodedBlob = (Vec<Vec<u8>>, (u64, u64, u64));

    fn run_blob(bytes: Vec<u8>) -> crate::Result<EncodedBlob> {
        let (mut strings, mut groups) = (Vec::new(), Vec::new());
        let buffer =
            crate::read::block::BlockBuffer::new(bytes, None, &mut strings, &mut groups, None);
        let ids = parse_ids(&["n1".to_owned()])?;
        let (blocks, counts) = super::parents_in(
            buffer,
            &ids,
            true,
            crate::owned::WayCoords::Drop,
            &crate::commands::split::Limits::new(Compression::None),
        )?;
        Ok((blocks.into_iter().map(|b| b.bytes).collect(), counts))
    }

    #[test]
    fn getparents_uses_the_references_of_each_version() {
        use crate::read::wire_fixtures::{Group, block, dense, field_bytes, relation, way};

        let input = |discarded_tag, discarded_info: &[u8], discarded_dense: &[u8]| {
            let mut earlier = way(10, &[2], (1, discarded_tag));
            field_bytes(&mut earlier, 4, discarded_info);
            let mut unselected_relation = relation(20, &[(0, 2, 0)]);
            field_bytes(&mut unselected_relation, 4, discarded_info);
            let mut dense = dense(&[(3, 0, 0)], &[1, discarded_tag, 0]);
            field_bytes(&mut dense, 5, discarded_dense);
            block(
                &["", "k", "v"],
                &[Group {
                    dense: Some(dense),
                    ways: vec![earlier, way(10, &[1], (1, 2))],
                    relations: vec![unselected_relation, relation(20, &[(0, 1, 0)])],
                    ..Group::default()
                }],
            )
        };
        let good = input(2, &[], &[]);
        let bad = input(127, &[0x08], &[0x0a, 2]);
        let full = crate::PrimitiveBlock::from_vec(bad.clone())
            .expect_err("full validation rejects the truncated way Info");
        assert!(
            matches!(
                full.kind(),
                crate::ErrorKind::WireFormat {
                    msg: "truncated varint"
                }
            ),
            "{full}"
        );
        let expected = run_blob(good).expect("well-formed versions");
        assert_eq!(expected.1, (0, 1, 1));
        assert_eq!(run_blob(bad).expect("unselected versions"), expected);
    }

    #[test]
    fn getparents_checks_selection_and_output_fields() {
        use crate::read::wire_fixtures::{Group, block, field_bytes, relation, way};

        let mut broken_refs = way(10, &[], (1, 2));
        field_bytes(&mut broken_refs, 8, &[0x80]);
        let mut broken_members = relation(20, &[]);
        field_bytes(&mut broken_members, 9, &[0]);
        field_bytes(&mut broken_members, 10, &[0]);
        field_bytes(&mut broken_members, 8, &[0x80]);
        let mut broken_types = relation(20, &[]);
        field_bytes(&mut broken_types, 8, &[0]);
        field_bytes(&mut broken_types, 9, &[2]);
        field_bytes(&mut broken_types, 10, &[0x80]);
        let mut bad_info = way(10, &[1], (1, 2));
        field_bytes(&mut bad_info, 4, &[0x08]);
        for group in [
            Group {
                ways: vec![broken_refs],
                ..Group::default()
            },
            Group {
                ways: vec![bad_info],
                ..Group::default()
            },
            Group {
                ways: vec![way(10, &[1], (1, 127))],
                ..Group::default()
            },
            Group {
                relations: vec![broken_members],
                ..Group::default()
            },
            Group {
                relations: vec![broken_types],
                ..Group::default()
            },
            Group {
                relations: vec![relation(20, &[(127, 1, 0)])],
                ..Group::default()
            },
        ] {
            let input = block(&["", "k", "v"], &[group]);
            let full = crate::PrimitiveBlock::from_vec(input.clone())
                .and_then(|block| {
                    if let Some(Element::Relation(rel)) = block.elements().next() {
                        rel.members_into(&mut Vec::new())?;
                    }
                    Ok(())
                })
                .expect_err("full walk must refuse");
            let scoped = run_blob(input).expect_err("scoped walk must refuse");
            assert_eq!(scoped.to_string(), full.to_string());
        }
    }

    /// `path` pinned, for driving an arm directly.
    fn pinned(path: &std::path::Path) -> crate::read::input::PinnedInput {
        let host_owner = crate::host::Host::for_tests();
        let host = host_owner.entered();
        crate::read::input::PinnedInput::pin(path, &host).expect("pin input")
    }

    /// Write a node block, then optionally a way block, which can be written
    /// without indexdata to model a partially indexed input.
    fn write_blocks(
        path: &std::path::Path,
        node_ids: &[i64],
        way: Option<(i64, &[i64])>,
        index_way_blob: bool,
    ) {
        let file = std::fs::File::create(path).expect("create fixture");
        let mut writer = PbfWriter::new(
            std::io::BufWriter::with_capacity(crate::write::IO_BUF_BYTES, file),
            Compression::default(),
        );
        writer
            .write_header(&HeaderBuilder::new().sorted().build().expect("header"))
            .expect("write header");
        let mut block = BlockBuilder::new();
        for &id in node_ids {
            block.add_node(id, 0, 0, std::iter::empty::<(&str, &str)>(), None);
        }
        writer
            .write_primitive_block(block.take().expect("node block").expect("nodes"))
            .expect("write nodes");
        if let Some((way_id, refs)) = way {
            block.add_way(way_id, std::iter::empty::<(&str, &str)>(), refs, None);
            let bytes = block.take().expect("way block").expect("ways");
            if index_way_blob {
                writer.write_primitive_block(bytes).expect("write ways");
            } else {
                writer
                    .write_primitive_block_no_indexdata(bytes)
                    .expect("write ways");
            }
        }
        writer.flush().expect("flush fixture");
    }

    fn fixture(path: &std::path::Path) {
        write_blocks(path, &[1, 2], Some((10, &[1, 2])), true);
    }

    fn ids(path: &std::path::Path) -> Vec<i64> {
        let mut ids = Vec::new();
        let host_owner = crate::host::Host::for_tests();
        let host = host_owner.entered();
        ElementReader::open_in(path, false, &host)
            .expect("read output")
            .for_each(|element| match element {
                Element::DenseNode(node) => ids.push(node.id()),
                Element::Node(node) => ids.push(node.id()),
                Element::Way(way) => ids.push(way.id()),
                Element::Relation(relation) => ids.push(relation.id()),
            })
            .expect("iterate output");
        ids.sort_unstable();
        ids
    }

    #[test]
    fn full_scan_writes_parents() {
        let dir = crate::path_guard::tests::scratch();
        let input = dir.path().join("input.pbf");
        fixture(&input);
        let query = parse_ids(&["n1".to_owned()]).expect("ids");
        let opts = GetparentsOptions { add_self: true };
        let output = dir.path().join("output.pbf");
        let staged = crate::output::Output::new(
            &output,
            crate::output::Overwrite::Refuse,
            &crate::host::Diagnostics::discard(),
        )
        .expect("stage output");
        let host_owner = crate::host::Host::for_tests();
        let host = host_owner.entered();
        let staged = staged.bind(&host.invocation).expect("open");
        getparents_with_arm(
            &pinned(&input),
            &staged,
            &query,
            &opts,
            &WriteOptions::default(),
            &HeaderOverrides::default(),
            ScanArm::FullScan,
            &host,
        )
        .expect("getparents");
        staged.publish().expect("publish");
        assert_eq!(ids(&output), vec![1, 10]);
    }

    /// Run the same query under both arms, assert they emit identical element
    /// sets, and return that common (sorted) ID list.
    fn ids_from_both_arms(input: &std::path::Path, query: &[&str], add_self: bool) -> Vec<i64> {
        let dir = crate::path_guard::tests::scratch();
        let query: Vec<String> = query.iter().map(|s| (*s).to_owned()).collect();
        let query = parse_ids(&query).expect("ids");
        let opts = GetparentsOptions { add_self };
        let walker = dir.path().join("walker.pbf");
        let pipelined = dir.path().join("pipelined.pbf");
        for (output, arm) in [(&walker, ScanArm::Walker), (&pipelined, ScanArm::FullScan)] {
            let staged = crate::output::Output::new(
                output,
                crate::output::Overwrite::Refuse,
                &crate::host::Diagnostics::discard(),
            )
            .expect("stage output");
            let host_owner = crate::host::Host::for_tests();
            let host = host_owner.entered();
            let staged = staged.bind(&host.invocation).expect("open");
            getparents_with_arm(
                &pinned(input),
                &staged,
                &query,
                &opts,
                &WriteOptions::default(),
                &HeaderOverrides::default(),
                arm,
                &host,
            )
            .expect("getparents");
            staged.publish().expect("publish");
        }
        let walker_ids = ids(&walker);
        assert_eq!(walker_ids, ids(&pipelined));
        walker_ids
    }

    #[test]
    fn walker_and_pipelined_arms_emit_the_same_elements() {
        let dir = crate::path_guard::tests::scratch();
        let input = dir.path().join("input.pbf");
        fixture(&input);
        // Plain parent query: the referencing way, not the queried node.
        assert_eq!(ids_from_both_arms(&input, &["n1"], false), vec![10]);
        // --add-self additionally emits the queried node.
        assert_eq!(ids_from_both_arms(&input, &["n1"], true), vec![1, 10]);
    }

    #[test]
    fn arms_agree_on_empty_query_result() {
        let dir = crate::path_guard::tests::scratch();
        let input = dir.path().join("input.pbf");
        fixture(&input);
        assert!(ids_from_both_arms(&input, &["n999"], true).is_empty());
    }

    #[test]
    fn arms_agree_on_single_data_blob_file() {
        let dir = crate::path_guard::tests::scratch();
        let input = dir.path().join("input.pbf");
        write_blocks(&input, &[1, 2], None, true);
        assert_eq!(ids_from_both_arms(&input, &["n1"], true), vec![1]);
    }

    /// Fixture exercising cross-kind blob skipping. Each kind lands in its
    /// own indexed blob so the arms' `Selection` skip applies per
    /// kind, and the relation-of-relation pins single-level parent semantics:
    ///   node blob:     nodes 1, 2
    ///   way blob:      way 10 -> refs [1, 2]
    ///   relation blob: rel 100 -> [node 1, way 10]; rel 101 -> [rel 100]
    fn write_rich_fixture(path: &std::path::Path) {
        write_rich_fixture_indexed(path, [true; 3]);
    }

    /// [`write_rich_fixture`] with indexdata on the node, way and relation
    /// blob only where `indexed` says so, to model a partially indexed input.
    fn write_rich_fixture_indexed(path: &std::path::Path, indexed: [bool; 3]) {
        fn write(
            writer: &mut PbfWriter<std::io::BufWriter<std::fs::File>>,
            bytes: &[u8],
            indexed: bool,
        ) {
            if indexed {
                writer.write_primitive_block(bytes).expect("write block");
            } else {
                writer
                    .write_primitive_block_no_indexdata(bytes)
                    .expect("write block");
            }
        }
        let file = std::fs::File::create(path).expect("create fixture");
        let mut writer = PbfWriter::new(
            std::io::BufWriter::with_capacity(crate::write::IO_BUF_BYTES, file),
            Compression::default(),
        );
        writer
            .write_header(&HeaderBuilder::new().sorted().build().expect("header"))
            .expect("write header");
        // Populated metadata, so a byte comparison of outputs covers it too.
        let meta = crate::block_builder::Metadata {
            version: 3,
            timestamp: 1_600_000_000,
            changeset: 42,
            uid: 7,
            user: "u",
            visible: true,
        };
        let meta = Some(&meta);
        let mut block = BlockBuilder::new();
        for id in [1i64, 2] {
            block.add_node(id, 0, 0, [("amenity", "cafe")], meta);
        }
        write(
            &mut writer,
            block.take().expect("node block").expect("nodes"),
            indexed[0],
        );
        block.add_way(10, [("highway", "path")], &[1, 2], meta);
        write(
            &mut writer,
            block.take().expect("way block").expect("way"),
            indexed[1],
        );
        let rel100 = [
            MemberData {
                id: MemberId::Node(1),
                role: "",
            },
            MemberData {
                id: MemberId::Way(10),
                role: "",
            },
        ];
        block.add_relation(100, [("type", "route")], &rel100, meta);
        let rel101 = [MemberData {
            id: MemberId::Relation(100),
            role: "",
        }];
        block.add_relation(101, std::iter::empty::<(&str, &str)>(), &rel101, meta);
        write(
            &mut writer,
            block.take().expect("relation block").expect("relations"),
            indexed[2],
        );
        writer.flush().expect("flush fixture");
    }

    /// The output's elements as (kind, id), in file order.
    fn ordered(path: &std::path::Path) -> Vec<(char, i64)> {
        let mut out = Vec::new();
        let host_owner = crate::host::Host::for_tests();
        let host = host_owner.entered();
        ElementReader::open_in(path, false, &host)
            .expect("read output")
            .for_each(|element| match element {
                Element::DenseNode(node) => out.push(('n', node.id())),
                Element::Node(node) => out.push(('n', node.id())),
                Element::Way(way) => out.push(('w', way.id())),
                Element::Relation(relation) => out.push(('r', relation.id())),
            })
            .expect("iterate output");
        out
    }

    /// One arm's run: output bytes, ordered elements and stats.
    struct ArmRun {
        bytes: Vec<u8>,
        elements: Vec<(char, i64)>,
        stats: (u64, u64, u64),
    }

    /// A query, whether `--add-self` is set, and the expected output.
    struct Case {
        query: &'static [&'static str],
        add_self: bool,
        expected: &'static [(char, i64)],
    }

    #[expect(
        clippy::unwrap_in_result,
        reason = "test helper: the command's result is what is under test, the fixture I/O \
                  around it is not"
    )]
    fn run_arm(
        input: &std::path::Path,
        query: &[&str],
        add_self: bool,
        arm: ScanArm,
    ) -> crate::Result<ArmRun> {
        let dir = crate::path_guard::tests::scratch();
        let query: Vec<String> = query.iter().map(|s| (*s).to_owned()).collect();
        let query = parse_ids(&query).expect("ids");
        let output = dir.path().join("out.pbf");
        let staged = crate::output::Output::new(
            &output,
            crate::output::Overwrite::Refuse,
            &crate::host::Diagnostics::discard(),
        )
        .expect("stage output");
        let host_owner = crate::host::Host::for_tests();
        let host = host_owner.entered();
        let staged = staged.bind(&host.invocation).expect("open");
        let stats = getparents_with_arm(
            &pinned(input),
            &staged,
            &query,
            &GetparentsOptions { add_self },
            &WriteOptions::default(),
            &HeaderOverrides::default(),
            arm,
            &host,
        )?;
        staged.publish().expect("publish");
        Ok(ArmRun {
            bytes: std::fs::read(&output).expect("read output bytes"),
            elements: ordered(&output),
            stats: (
                stats.nodes_written,
                stats.ways_written,
                stats.relations_written,
            ),
        })
    }

    /// Two node blobs, two way blobs and a relation blob, each indexed:
    ///   node blobs:    nodes 1, 2 | nodes 50, 51
    ///   way blobs:     way 10 -> [1, 2] | way 60 -> [50, 51]
    ///   relation blob: rel 100 -> [node 1, way 10]
    fn write_ranged_fixture(path: &std::path::Path) {
        let file = std::fs::File::create(path).expect("create fixture");
        let mut writer = PbfWriter::new(
            std::io::BufWriter::with_capacity(crate::write::IO_BUF_BYTES, file),
            Compression::default(),
        );
        writer
            .write_header(&HeaderBuilder::new().sorted().build().expect("header"))
            .expect("write header");
        let mut block = BlockBuilder::new();
        for ids in [[1i64, 2], [50, 51]] {
            for id in ids {
                block.add_node(id, 0, 0, std::iter::empty::<(&str, &str)>(), None);
            }
            writer
                .write_primitive_block(block.take().expect("node block").expect("nodes"))
                .expect("write nodes");
        }
        for (id, refs) in [(10i64, [1i64, 2]), (60, [50, 51])] {
            block.add_way(id, std::iter::empty::<(&str, &str)>(), &refs, None);
            writer
                .write_primitive_block(block.take().expect("way block").expect("ways"))
                .expect("write ways");
        }
        let members = [
            MemberData {
                id: MemberId::Node(1),
                role: "",
            },
            MemberData {
                id: MemberId::Way(10),
                role: "",
            },
        ];
        block.add_relation(100, std::iter::empty::<(&str, &str)>(), &members, None);
        writer
            .write_primitive_block(block.take().expect("relation block").expect("relations"))
            .expect("write relations");
        writer.flush().expect("flush fixture");
    }

    /// The selection rule on claims: node and way blobs by claimed range
    /// under `--add-self` (ways only when no node is queried), relation
    /// blobs whenever anything is queried, an unindexed blob always.
    #[test]
    fn selection_reads_node_and_way_blobs_by_claimed_range() {
        let claim = |kind, min_id, max_id| crate::blob_meta::BlobIndex {
            kind,
            min_id,
            max_id,
            count: 1,
            bbox: None,
        };
        let (node, way, rel) = (ElementKind::Node, ElementKind::Way, ElementKind::Relation);
        let wants = |query: &[&str], add_self: bool, index: Option<crate::blob_meta::BlobIndex>| {
            let query: Vec<String> = query.iter().map(|s| (*s).to_owned()).collect();
            let ids = parse_ids(&query).expect("ids");
            super::Selection::new(&ids, &GetparentsOptions { add_self }).wants(index.as_ref())
        };
        assert!(wants(&["n5"], true, Some(claim(node, 1, 9))));
        assert!(!wants(&["n5"], true, Some(claim(node, 10, 19))));
        assert!(!wants(&["n5"], false, Some(claim(node, 1, 9))));
        assert!(wants(&["n5"], false, Some(claim(way, 100, 199))));
        assert!(wants(&["w5"], true, Some(claim(way, 1, 9))));
        assert!(!wants(&["w5"], true, Some(claim(way, 10, 19))));
        assert!(wants(&["n1", "w5"], true, Some(claim(way, 10, 19))));
        assert!(!wants(&["w5"], false, Some(claim(way, 1, 9))));
        assert!(wants(&["r5"], true, Some(claim(rel, 10, 19))));
        assert!(!wants(&["r5"], true, Some(claim(node, 1, 9))));
        // A negative queried ID against a range spanning zero.
        assert!(wants(&["n-3"], true, Some(claim(node, -5, 5))));
        assert!(wants(&["n5"], true, None));
    }

    /// Both arms agree with the hand-computed answer across two node and
    /// two way blobs: a way blob is still read whole whenever a node is
    /// queried, so a parent way outside the queried ways' ranges survives.
    /// (That a range-missed blob is not read at all is pinned in the
    /// library's `getparents` integration tests with a forged range.)
    #[test]
    fn add_self_over_several_ranged_blobs() {
        let dir = crate::path_guard::tests::scratch();
        let input = dir.path().join("ranged.pbf");
        write_ranged_fixture(&input);
        let case = |query: &'static [&'static str], expected: &'static [(char, i64)]| Case {
            query,
            add_self: true,
            expected,
        };
        let cases = [
            case(&["n1"], &[('n', 1), ('w', 10), ('r', 100)]),
            case(&["w60"], &[('w', 60)]),
            case(
                &["n50", "w10"],
                &[('n', 50), ('w', 10), ('w', 60), ('r', 100)],
            ),
            case(&["w999"], &[]),
        ];
        for case in &cases {
            for arm in [ScanArm::Walker, ScanArm::FullScan] {
                let run = run_arm(&input, case.query, case.add_self, arm).expect("getparents");
                assert_eq!(run.elements, case.expected, "{:?} {arm:?}", case.query);
            }
        }
    }

    /// Both arms give every case's output byte for byte alike, with the
    /// same stats: the queried node itself (`--add-self`), a way parent, a
    /// relation parent, a relation-of-relation parent. (A partially indexed
    /// input is refused on both arms mid-write, which this crate's test
    /// builds assert on as a writer dropped unflushed; the CLI input-contract
    /// table pins that refusal, in both orders.)
    #[test]
    fn arms_agree_byte_for_byte_on_every_parent_kind() {
        let dir = crate::path_guard::tests::scratch();
        let whole = dir.path().join("whole.pbf");
        write_rich_fixture_indexed(&whole, [true; 3]);
        let cases = [
            Case {
                query: &["n1"],
                add_self: false,
                expected: &[('w', 10), ('r', 100)],
            },
            Case {
                query: &["n1"],
                add_self: true,
                expected: &[('n', 1), ('w', 10), ('r', 100)],
            },
            Case {
                query: &["w10"],
                add_self: false,
                expected: &[('r', 100)],
            },
            Case {
                query: &["r100"],
                add_self: false,
                expected: &[('r', 101)],
            },
        ];
        for case in &cases {
            let walker =
                run_arm(&whole, case.query, case.add_self, ScanArm::Walker).expect("walker");
            let full =
                run_arm(&whole, case.query, case.add_self, ScanArm::FullScan).expect("full scan");
            let what = format!("{:?}, add_self {}", case.query, case.add_self);
            assert_eq!(walker.elements, case.expected, "{what}");
            let count = |kind| {
                let n = case.expected.iter().filter(|(k, _)| *k == kind).count();
                u64::try_from(n).expect("count fits")
            };
            assert_eq!(
                walker.stats,
                (count('n'), count('w'), count('r')),
                "stats: {what}"
            );
            assert_eq!(full.stats, walker.stats, "full-scan stats: {what}");
            assert!(full.bytes == walker.bytes, "arm outputs differ: {what}");
        }
    }

    // The four tests below assert against hand-computed parent sets, NOT just
    // walker-vs-pipelined agreement: both arms share `Selection`, so a
    // wrong kind-mapping would drop the same parent in both and cross-arm
    // equality alone would still pass. The expected literals are the oracle.

    /// A node query must scan relation blobs: relations can hold a node member
    /// directly. Confirms node blobs are skipped without dropping the relation
    /// parent, and that single-level semantics exclude rel 101 (which only
    /// references rel 100, not the queried node).
    #[test]
    fn node_query_scans_relation_blobs_for_relation_parents() {
        let dir = crate::path_guard::tests::scratch();
        let input = dir.path().join("input.pbf");
        write_rich_fixture(&input);
        assert_eq!(ids_from_both_arms(&input, &["n1"], false), vec![10, 100]);
    }

    /// A way query skips way blobs (nothing references a way from a way) but
    /// must still scan relation blobs for the relation that holds way 10 as a
    /// member. Without --add-self the queried way itself is not emitted.
    #[test]
    fn way_query_skips_way_blobs_but_finds_relation_parents() {
        let dir = crate::path_guard::tests::scratch();
        let input = dir.path().join("input.pbf");
        write_rich_fixture(&input);
        assert_eq!(ids_from_both_arms(&input, &["w10"], false), vec![100]);
    }

    /// A relation query skips node and way blobs (neither can reference a
    /// relation) and finds only the relation-of-relation parent.
    #[test]
    fn relation_query_scans_relation_blobs_only() {
        let dir = crate::path_guard::tests::scratch();
        let input = dir.path().join("input.pbf");
        write_rich_fixture(&input);
        assert_eq!(ids_from_both_arms(&input, &["r100"], false), vec![101]);
    }

    /// --add-self on a node query flips node blobs back on: the queried node
    /// appears alongside its way and relation parents from the other blobs.
    #[test]
    fn add_self_node_query_emits_node_and_all_parent_kinds() {
        let dir = crate::path_guard::tests::scratch();
        let input = dir.path().join("input.pbf");
        write_rich_fixture(&input);
        assert_eq!(ids_from_both_arms(&input, &["n1"], true), vec![1, 10, 100]);
    }

    #[test]
    fn auto_dispatch_crosses_arms_at_the_injected_threshold() {
        let dir = crate::path_guard::tests::scratch();
        let input = dir.path().join("input.pbf");
        fixture(&input);
        let query = parse_ids(&["n1".to_owned()]).expect("ids");
        let opts = GetparentsOptions { add_self: true };
        for (min_blobs, expected_arm) in [
            (1, ScanArm::FullScan),
            (FULL_SCAN_ARM_MIN_BLOBS, ScanArm::Walker),
        ] {
            let output = dir.path().join(format!("out-{min_blobs}.pbf"));
            let staged = crate::output::Output::new(
                &output,
                crate::output::Overwrite::Refuse,
                &crate::host::Diagnostics::discard(),
            )
            .expect("stage output");
            let host_owner = crate::host::Host::for_tests();
            let host = host_owner.entered();
            let staged = staged.bind(&host.invocation).expect("open");
            let (arm, _) = getparents_dispatched(
                &input,
                &staged,
                &query,
                &opts,
                &WriteOptions::default(),
                &HeaderOverrides::default(),
                min_blobs,
                &host,
            )
            .expect("getparents");
            staged.publish().expect("publish");
            assert_eq!(arm, expected_arm);
            assert_eq!(ids(&output), vec![1, 10]);
        }
    }
}
