//! Re-encode a PBF with a configurable per-blob element cap.
//!
//! The decoded count of the current kind determines each input blob's
//! treatment. A shrink blob (at least the cap) produces full blocks and its
//! own remainder. A grow blob contributes slices to a run whose blocks may
//! span several inputs. The run ends before the next shrink blob or at the
//! end of the kind. Workers encode and frame both kinds of blocks.
//!
//! Indexed input runs in three phases. Unindexed input is decoded in file
//! order just once, routing each blob's actual kinds to the same packing
//! rules and staging later kinds' finished frames for type-ordered output.

mod encode;
mod partition;
mod spool;

use super::Result;
use crate::ElementKind;
use crate::ElementReader;
use crate::commands::header_overrides::HeaderOverrides;
use crate::commands::pbf_output::writer_from_header;
use crate::read::input::InputSource;
use crate::read::probe::require_indexdata;
use crate::scan::classify::{KindClaims, KindSchedules};
use crate::write::OutputBackend;
use crate::writer::Compression;

const KINDS: [ElementKind; 3] = [ElementKind::Node, ElementKind::Way, ElementKind::Relation];
const PHASE_MARKERS: [(&str, &str); 3] = [
    ("REPACK_NODES_START", "REPACK_NODES_END"),
    ("REPACK_WAYS_START", "REPACK_WAYS_END"),
    ("REPACK_RELATIONS_START", "REPACK_RELATIONS_END"),
];

/// Options of [`repack`].
#[derive(Clone, Debug)]
pub struct RepackOptions {
    /// The most elements a blob may hold. The default is
    /// [`DEFAULT_ELEMENT_CAP`](crate::write::DEFAULT_ELEMENT_CAP), the
    /// one [`BlockBuilder`](crate::write::BlockBuilder) starts with.
    ///
    /// Fewer elements in a blob let a reader skip more of a file, and more of
    /// them make fewer blobs to look at and often a smaller file. A blob has a
    /// maximum size too: with a very high number the elements for one can exceed
    /// it, which fails the call.
    pub elements_per_blob: std::num::NonZeroUsize,
    /// Compression of the output.
    pub compression: Compression,
    /// How the output is written. `None`, the default, is the
    /// [`Buffered`](OutputBackend::Buffered) backend.
    pub backend: Option<OutputBackend>,
    /// Only the header and the probe for indexdata are read with `O_DIRECT`.
    #[doc(hidden)]
    pub direct_reads: bool,
    /// Accept input without indexdata, at the cost of temporary files: see
    /// [`repack`](repack#temporary-files). Input with indexdata on only some
    /// of its blobs is refused all the same.
    pub allow_unindexed: bool,
    /// Header fields to write instead of the ones [`repack`] carries over.
    pub header: HeaderOverrides,
}

impl Default for RepackOptions {
    fn default() -> Self {
        Self {
            elements_per_blob: crate::write::DEFAULT_ELEMENT_CAP,
            compression: Compression::default(),
            backend: None,
            direct_reads: false,
            allow_unindexed: false,
            header: HeaderOverrides::default(),
        }
    }
}

/// What [`repack`] wrote.
#[non_exhaustive]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct RepackStats {
    /// Nodes written.
    pub nodes_written: u64,
    /// Ways written.
    pub ways_written: u64,
    /// Relations written.
    pub relations_written: u64,
    /// Blobs of elements written. The header is not one.
    pub blobs_written: u64,
}

impl RepackStats {
    /// All elements written.
    #[must_use]
    pub fn elements_written(&self) -> u64 {
        self.nodes_written + self.ways_written + self.relations_written
    }

    /// The command line's summary.
    #[doc(hidden)]
    pub fn write_summary(
        &self,
        elements_per_blob: std::num::NonZeroUsize,
        w: &mut impl std::io::Write,
    ) -> std::io::Result<()> {
        writeln!(
            w,
            "Repacked {} elements into {} blobs (cap {elements_per_blob} elements/blob)",
            self.elements_written(),
            self.blobs_written,
        )
    }
}

/// Encode a PBF anew, with a given number of elements in each blob.
///
/// - No blob holds more than
///   [`elements_per_blob`](RepackOptions::elements_per_blob) elements. Many hold
///   fewer: an input blob with that many or more of one kind is divided by
///   itself, and what remains of it is a blob of its own. Smaller numbers can be
///   put together with those of the blobs around them.
/// - The output has all nodes first, then all ways, then all relations. Within
///   each kind the elements stay in the order of the input; to sort them, see
///   [`sort`](crate::transform::sort).
///
/// # Input
///
/// The input is read more than once, and pinned for the run: see
/// [`InputSource::pin`](crate::InputSource::pin). Every blob is
/// decoded. If a blob holds another kind of element than its indexdata claims,
/// the call fails.
///
/// Blobs that [indexdata cannot describe](crate::transform#indexdata) are only
/// accepted in input without any. Their elements are put with the others of
/// their kind, and a blob without elements leaves nothing.
///
/// # Output
///
/// Every element is written, with its tags, nodes or members, and metadata.
/// Where the input is more precise, coordinates are cut to 7 decimals of a
/// degree and times rounded down to the second. Fields that pbfhogg does not know are
/// dropped.
///
/// The output has a header of its own. It carries over whether the input is
/// sorted, which is not checked, whether it has history, the source, the
/// replication state and the bounding box. If the input declares
/// `LocationsOnWays`, so does the output, and its ways keep their locations;
/// locations that the input does not declare are dropped. What else pbfhogg can
/// store with ways for later runs is dropped too.
/// [`header`](RepackOptions::header) comes last.
///
/// # Temporary files
///
/// For input without indexdata, the encoded ways and relations are kept in
/// temporary files in the directory of the unfinished output, until all nodes
/// are written. They take a little more space than the ways and relations take in
/// the output.
///
/// # Errors
///
/// Besides the [errors every operation shares](crate::transform#errors), by
/// [`ErrorKind`](crate::ErrorKind):
///
/// - [`InvalidArgument`](crate::ErrorKind::InvalidArgument): the input is not a
///   regular file, or this build lacks the feature that the output backend
///   needs.
/// - [`MissingIndexdata`](crate::ErrorKind::MissingIndexdata): the input has no
///   indexdata and [`allow_unindexed`](RepackOptions::allow_unindexed) is off, or
///   only some of the blobs have it.
/// - [`IndexdataMismatch`](crate::ErrorKind::IndexdataMismatch): a blob holds
///   another kind of element than its indexdata claims.
/// - [`UnlocatedWay`](crate::ErrorKind::UnlocatedWay): the input declares
///   `LocationsOnWays`, but a way lacks locations for its
///   nodes.
///
/// # Example
///
/// Put more elements in each blob, for a reader that takes the whole file.
/// [`Host`](crate::host::Host#example) shows how to build `host`.
///
/// ```rust,no_run
/// use std::num::NonZeroUsize;
/// use std::path::Path;
///
/// use pbfhogg::transform::{RepackOptions, repack};
/// use pbfhogg::{Output, Overwrite};
///
/// # fn run(host: &pbfhogg::host::Host) -> pbfhogg::Result<()> {
/// # let Some(elements_per_blob) = NonZeroUsize::new(64_000) else { return Ok(()) };
/// let stats = repack(
///     Path::new("denmark.osm.pbf"),
///     Output::new(Path::new("dense.osm.pbf"), Overwrite::Refuse, &host.diagnostics)?,
///     &RepackOptions {
///         // A `NonZeroUsize`, here 64,000.
///         elements_per_blob,
///         ..RepackOptions::default()
///     },
///     host,
/// )?;
/// println!("{} elements in {} blobs", stats.elements_written(), stats.blobs_written);
/// # Ok(())
/// # }
/// ```
pub fn repack<'a>(
    input: impl Into<InputSource<'a>>,
    output: impl crate::output::BindOutput,
    options: &RepackOptions,
    host: &crate::host::Host,
) -> Result<RepackStats> {
    let host = &host.enter()?;
    let output = crate::output::bind_unissued(output, &host.invocation)?;
    host.invocation.check()?;
    let result = repack_to(input.into(), &output, options, host)?;
    output.publish_with(result)
}

/// [`repack`] writing to a borrowed output it does not publish.
#[cfg_attr(feature = "hotpath", hotpath::measure)]
fn repack_to(
    input: InputSource<'_>,
    output: &crate::output::BoundOutput,
    options: &RepackOptions,
    host: &crate::host::Entered<'_>,
) -> Result<RepackStats> {
    let RepackOptions {
        elements_per_blob: cap,
        compression,
        backend,
        direct_reads: direct_io,
        allow_unindexed,
        header: ref overrides,
    } = *options;
    let elements_per_blob = cap.get();

    // The input is opened three times, each through its own open file
    // description: the indexdata probe, the header reader, then the schedule
    // walk whose descriptor every per-kind pool preads. All three are derived
    // from this one pin, and the size bound below is read from it, so a
    // file renamed over the input mid-run cannot be probed, headed and
    // re-encoded partly from each file: where `/proc/self/fd` reopens the pin
    // every open reaches the pinned file, otherwise on Unix a replaced input
    // fails the run (`PinnedInput` says what it does off Unix). Taken before
    // any other open of the input.
    let pin = input.pin(host)?;
    let input = &pin;

    let indexed = require_indexdata(
        input,
        direct_io,
        allow_unindexed,
        "input PBF has no blob-level indexdata. repack uses the parallel \
         per-kind classify pipeline, which needs indexdata to build per-kind \
         blob schedules.",
        host,
    )?;

    // Repack round-trips way payloads with their inline coordinates, so an
    // input declaring LocationsOnWays keeps it: the workers thread the
    // coordinates through both packing paths. With no LocationsOnWays
    // declaration they build plain ways, dropping any undeclared arrays. The
    // prepass fields are not rewritten, so their declarations go, with
    // the shared warning.
    let (header, preserve_locations) = {
        let reader = ElementReader::open_in(input, direct_io, host)?;
        let preserve = reader.header().has_locations_on_ways();
        (reader.header().clone(), preserve)
    };
    let mut writer = writer_from_header(
        output,
        compression,
        &header,
        &super::output_header::OutputFacts::carry(
            super::output_header::Ways::ReencodedWithLocations,
        ),
        overrides,
        backend.unwrap_or(OutputBackend::Buffered),
        host,
    )?;

    // Both routes stream the header walk into the first pass: the raw one
    // into its single pass over every blob, the indexed one into its node
    // phase. The first-blob hint selects the route; the full walk still
    // checks index coverage and framing. If the early size lookup fails,
    // take the completed walk so a framing refusal still has priority.
    let (scheduled, input_size) = if let Ok(meta) = input.metadata() {
        (None, meta.len())
    } else {
        let scheduled =
            crate::scan::classify::build_classify_schedules_split(input, KindClaims::Refuse, host)?;
        (Some(scheduled), input.metadata()?.len())
    };
    // Bound every worker's initial allocation by the input's size. A
    // caller-supplied cap still controls packing and may be much larger.
    let config = encode::Config {
        cap,
        prealloc_bound: usize::try_from(input_size).unwrap_or(usize::MAX),
        compression,
        preserve_locations,
        host,
        input_path: &std::sync::Arc::from(input.path()),
    };
    let phases = if let Some((schedules, file, _)) = scheduled {
        run_schedules(schedules, &file, &config, &mut writer, output.path())?
    } else if indexed {
        run_streamed_phases(input.into(), &config, &mut writer, output.path())?
    } else {
        run_unindexed(&config, &mut writer, output.path(), |plan| {
            plan.scan_streamed(input.into())
        })?
    };

    host.invocation.marker("REPACK_FLUSH_START");
    writer.flush()?;
    host.invocation.marker("REPACK_FLUSH_END");

    Ok(summarize(&phases, elements_per_blob, host))
}

fn run_schedules(
    schedules: KindSchedules,
    file: &crate::read::input::InputFile,
    config: &encode::Config<'_, '_>,
    writer: &mut crate::writer::PbfWriter<crate::file_writer::FileWriter>,
    staging_path: &std::path::Path,
) -> Result<[PhaseStats; 3]> {
    let invocation = &config.host.invocation;
    let mut phases = [PhaseStats::default(); 3];
    match schedules {
        KindSchedules::Indexed {
            nodes,
            ways,
            relations,
        } => {
            let schedules = [nodes, ways, relations];
            emit_input_counters(schedules.each_ref().map(Vec::len), invocation);
            let mut output = spool::FrameOutput::new(writer, None, config.host);
            for ((kind, schedule), (start, end)) in
                KINDS.into_iter().zip(schedules).zip(PHASE_MARKERS)
            {
                invocation.marker(start);
                let mut plan = partition::Planner::new(config, &mut output);
                plan.scan(file, &schedule)?;
                let index = usize::from(kind.ordinal());
                phases[index] = plan.finish()?[index];
                invocation.marker(end);
                emit_phase_counters(kind, &phases[index], invocation);
            }
        }
        KindSchedules::Unindexed(schedule) => {
            return run_unindexed(config, writer, staging_path, |plan| {
                plan.scan(file, &schedule)?;
                Ok(schedule.len())
            });
        }
    }
    Ok(phases)
}

/// The indexed route: the node phase runs on the header walk's stream, and
/// the way and relation phases on the schedules the walk kept. Frames the
/// node phase writes are staged, so a refusal from the rest of the walk
/// publishes none of them. A file the hint called indexed whose walk found
/// no indexdata takes the unindexed route, before any frame is written.
fn run_streamed_phases(
    input: InputSource<'_>,
    config: &encode::Config<'_, '_>,
    writer: &mut crate::writer::PbfWriter<crate::file_writer::FileWriter>,
    staging_path: &std::path::Path,
) -> Result<[PhaseStats; 3]> {
    use crate::scan::classify::PhasedRest;
    let invocation = &config.host.invocation;
    let mut phases = [PhaseStats::default(); 3];
    let mut output = spool::FrameOutput::new(writer, None, config.host);
    let (node_start, node_end) = PHASE_MARKERS[0];
    invocation.marker(node_start);
    let mut plan = partition::Planner::new(config, &mut output);
    let (file, rest) = crate::scan::classify::stream_node_phase(
        input,
        KindClaims::Refuse,
        false,
        config.host,
        |file, _, entries, ready| {
            plan.scan_entries(file, entries, ready)?;
            Ok(file.clone())
        },
    )?;
    let (nodes, ways, relations) = match rest {
        PhasedRest::Indexed {
            nodes,
            ways,
            relations,
            ..
        } => (nodes, ways, relations),
        PhasedRest::Unindexed(schedule) => {
            drop(plan);
            invocation.marker(node_end);
            drop(output);
            return run_unindexed(config, writer, staging_path, |plan| {
                plan.scan(&file, &schedule)?;
                Ok(schedule.len())
            });
        }
    };
    emit_input_counters([nodes, ways.len(), relations.len()], invocation);
    phases[0] = plan.finish()?[0];
    invocation.marker(node_end);
    emit_phase_counters(ElementKind::Node, &phases[0], invocation);
    for ((kind, schedule), (start, end)) in KINDS
        .into_iter()
        .zip([Vec::new(), ways, relations])
        .zip(PHASE_MARKERS)
        .skip(1)
    {
        invocation.marker(start);
        let mut plan = partition::Planner::new(config, &mut output);
        plan.scan(&file, &schedule)?;
        let index = usize::from(kind.ordinal());
        phases[index] = plan.finish()?[index];
        invocation.marker(end);
        emit_phase_counters(kind, &phases[index], invocation);
    }
    Ok(phases)
}

fn run_unindexed(
    config: &encode::Config<'_, '_>,
    writer: &mut crate::writer::PbfWriter<crate::file_writer::FileWriter>,
    staging_path: &std::path::Path,
    scan: impl FnOnce(&mut partition::Planner<'_, '_, '_, '_>) -> Result<usize>,
) -> Result<[PhaseStats; 3]> {
    let invocation = &config.host.invocation;
    let parent = staging_path
        .parent()
        .unwrap_or_else(|| std::path::Path::new("."));
    let mut output = spool::FrameOutput::new(writer, Some(parent), config.host);
    invocation.marker("REPACK_UNINDEXED_START");
    invocation.marker(PHASE_MARKERS[0].0);
    let mut plan = partition::Planner::new(config, &mut output);
    let input_blobs = scan(&mut plan)?;
    emit_input_counters([input_blobs; 3], invocation);
    let phases = plan.finish()?;
    invocation.marker(PHASE_MARKERS[0].1);
    invocation.marker("REPACK_UNINDEXED_END");
    emit_phase_counters(ElementKind::Node, &phases[0], invocation);
    for kind in [ElementKind::Way, ElementKind::Relation] {
        let index = usize::from(kind.ordinal());
        let (start, end) = PHASE_MARKERS[index];
        invocation.marker(start);
        output.replay(kind)?;
        invocation.marker(end);
        emit_phase_counters(kind, &phases[index], invocation);
    }
    Ok(phases)
}

fn emit_input_counters(counts: [usize; 3], invocation: &crate::host::Recorder) {
    // For unindexed input these are the candidate counts for each kind.
    invocation.counter("repack_input_blobs_nodes", counts[0]);
    invocation.counter("repack_input_blobs_ways", counts[1]);
    invocation.counter("repack_input_blobs_relations", counts[2]);
    invocation.counter(
        "repack_input_blobs_total",
        counts.into_iter().sum::<usize>(),
    );
}

fn summarize(
    phases: &[PhaseStats; 3],
    elements_per_blob: usize,
    host: &crate::host::Entered<'_>,
) -> RepackStats {
    let blobs_written = phases.iter().map(PhaseStats::blobs).sum::<u64>();
    let elements_written = phases.iter().map(|s| s.elements).sum::<u64>();
    let any_cap_fired = phases.iter().any(|s| s.blobs() > 1);
    let invocation = &host.invocation;
    invocation.counter("repack_blobs_written", blobs_written);
    invocation.counter("repack_elements_written", elements_written);
    for (name, count) in [
        (
            "repack_input_blobs_coalesced",
            phases.iter().map(|s| s.coalesces).sum::<u64>(),
        ),
        (
            "repack_worker_full_blobs",
            phases.iter().map(|s| s.worker_full_blobs).sum::<u64>(),
        ),
        (
            "repack_worker_tail_blobs",
            phases.iter().map(|s| s.worker_tail_blobs).sum::<u64>(),
        ),
        (
            "repack_central_blobs",
            phases.iter().map(|s| s.grow_blobs).sum::<u64>(),
        ),
    ] {
        invocation.counter(name, count);
    }
    invocation.counter("repack_cap_fired", any_cap_fired);
    invocation.counter("repack_elements_per_blob", elements_per_blob);

    if !any_cap_fired && elements_written > 0 {
        crate::host::diag!(
            host.diagnostics,
            Warning,
            "repack.cap_never_fired",
            "the element cap of {elements_per_blob} per blob never fired; \
             every per-kind element count fits in a single output blob, \
             so the output is one blob per kind."
        );
    }

    let [nodes, ways, relations] = phases;
    RepackStats {
        nodes_written: nodes.elements,
        ways_written: ways.elements,
        relations_written: relations.elements,
        blobs_written,
    }
}

#[derive(Clone, Copy, Default)]
struct PhaseStats {
    elements: u64,
    coalesces: u64,
    worker_full_blobs: u64,
    worker_tail_blobs: u64,
    /// Grow partitions. The sidecar still exposes these as central_blobs.
    grow_blobs: u64,
}

impl PhaseStats {
    fn blobs(&self) -> u64 {
        self.worker_full_blobs + self.worker_tail_blobs + self.grow_blobs
    }
}

/// Sidecar counter names for one kind's phase, in emission order: blobs,
/// elements, coalesces, worker_full_blobs, central_blobs, cap_fired,
/// worker_tail_blobs. Spelled out literally so each name can be grepped
/// verbatim.
fn phase_counter_names(kind: ElementKind) -> [&'static str; 7] {
    match kind {
        ElementKind::Node => [
            "repack_nodes_blobs",
            "repack_nodes_elements",
            "repack_nodes_coalesces",
            "repack_nodes_worker_full_blobs",
            "repack_nodes_central_blobs",
            "repack_nodes_cap_fired",
            "repack_nodes_worker_tail_blobs",
        ],
        ElementKind::Way => [
            "repack_ways_blobs",
            "repack_ways_elements",
            "repack_ways_coalesces",
            "repack_ways_worker_full_blobs",
            "repack_ways_central_blobs",
            "repack_ways_cap_fired",
            "repack_ways_worker_tail_blobs",
        ],
        ElementKind::Relation => [
            "repack_relations_blobs",
            "repack_relations_elements",
            "repack_relations_coalesces",
            "repack_relations_worker_full_blobs",
            "repack_relations_central_blobs",
            "repack_relations_cap_fired",
            "repack_relations_worker_tail_blobs",
        ],
    }
}

/// Emit sidecar counters for one kind.
fn emit_phase_counters(kind: ElementKind, s: &PhaseStats, invocation: &crate::host::Recorder) {
    let [
        blobs,
        elements,
        coalesces,
        worker_full,
        central,
        cap_fired,
        worker_tail,
    ] = phase_counter_names(kind);
    invocation.counter(blobs, s.blobs());
    invocation.counter(elements, s.elements);
    invocation.counter(coalesces, s.coalesces);
    invocation.counter(worker_full, s.worker_full_blobs);
    invocation.counter(central, s.grow_blobs);
    invocation.counter(cap_fired, s.blobs() > 1);
    invocation.counter(worker_tail, s.worker_tail_blobs);
}

#[cfg(test)]
mod counter_name_tests {
    use super::*;

    #[test]
    fn phase_counter_names_match_the_old_format_spelling() {
        for (kind, word) in [
            (ElementKind::Node, "nodes"),
            (ElementKind::Way, "ways"),
            (ElementKind::Relation, "relations"),
        ] {
            let want = [
                "blobs",
                "elements",
                "coalesces",
                "worker_full_blobs",
                "central_blobs",
                "cap_fired",
                "worker_tail_blobs",
            ]
            .map(|c| format!("repack_{word}_{c}"));
            assert_eq!(phase_counter_names(kind).map(String::from), want);
        }
    }
}

#[cfg(test)]
mod byte_tests {
    use std::num::NonZeroUsize;
    use std::path::Path;

    use super::*;
    use crate::blob_meta::BlobIndex;
    use crate::block_builder::{BlockBuilder, OwnedBlock};
    use crate::commands::pbf_output::flush_local;
    use crate::host::Host;
    use crate::output::{Output, Overwrite};
    use crate::owned::{
        OwnedWay, read_dense_node, read_node, read_relation, read_way, write_single_node_local,
        write_single_relation_local, write_single_way_local,
    };
    use crate::read::wire_fixtures::{
        Group, block, deltas, dense, field_bytes, field_varint, packed, plain_node, relation, way,
    };
    use crate::write::HeaderBuilder;
    use crate::writer::PbfWriter;
    use crate::{Compression, ZlibLevel};
    use crate::{Element, PrimitiveBlock, Way};

    const SHAPES: [[usize; 3]; 8] = [
        [2, 0, 4],
        [1, 4, 0],
        [4, 2, 9],
        [2, 9, 0],
        [9, 2, 2],
        [2, 1, 4],
        [4, 0, 2],
        [1, 2, 0],
    ];

    /// Every way has inline coordinates if `located`, else every other one.
    fn fixture_block(first: [i64; 3], counts: [usize; 3], odd: bool, located: bool) -> Vec<u8> {
        let (key, value, user, role) = if odd { (4, 3, 2, 1) } else { (1, 2, 3, 4) };
        let strings = if odd {
            ["", "outer", "mapper", "value", "key", "key"]
        } else {
            ["", "key", "value", "mapper", "outer", "key"]
        };
        let dense_count = counts[0] / 2;
        let dense_nodes: Vec<_> = (0..dense_count)
            .map(|i| {
                let id = first[0] + i64::try_from(i).expect("fixture id");
                (id, id * 19, -id * 31)
            })
            .collect();
        let group = Group {
            dense: (!dense_nodes.is_empty()).then(|| {
                let mut data = dense(&dense_nodes, &[key, value, 0].repeat(dense_count));
                let mut info = Vec::new();
                // Partial dense columns, including a username and a timestamp
                // in the block's non-default date granularity.
                field_bytes(&mut info, 1, &packed((0..dense_count).map(|_| 2)));
                field_bytes(&mut info, 2, &deltas(&vec![37; dense_count]));
                field_bytes(&mut info, 5, &deltas(&vec![user; dense_count]));
                field_bytes(&mut data, 5, &info);
                data
            }),
            nodes: (dense_count..counts[0])
                .map(|i| {
                    let id = first[0] + i64::try_from(i).expect("fixture id");
                    let info = (i % 2 == 0).then_some([0, 9, 0, 0, user]);
                    plain_node(id, id * 7, -id * 17, &[(5, value)], info)
                })
                .collect(),
            ways: (0..counts[1])
                .map(|i| {
                    let id = first[1] + i64::try_from(i).expect("fixture id");
                    let mut data = way(id, &[1, 3, -5], (key, value));
                    if located || i % 2 == 0 {
                        field_bytes(&mut data, 9, &deltas(&[11, 33, -55]));
                        field_bytes(&mut data, 10, &deltas(&[31, -53, 72]));
                    }
                    let mut info = Vec::new();
                    field_varint(&mut info, 2, 37);
                    field_varint(&mut info, 5, u64::try_from(user).expect("fixture sid"));
                    field_bytes(&mut data, 4, &info);
                    data
                })
                .collect(),
            relations: (0..counts[2])
                .map(|i| {
                    let id = first[2] + i64::try_from(i).expect("fixture id");
                    let mut data = relation(id, &[(role, 3, 0), (key, 4, 1), (0, 9, 2)]);
                    field_bytes(&mut data, 2, &packed([key]));
                    field_bytes(&mut data, 3, &packed([value]));
                    data
                })
                .collect(),
        };
        let mut data = block(&strings, &[group]);
        field_varint(&mut data, 17, 10);
        field_varint(&mut data, 18, 150);
        data
    }

    fn fixture(indexed: bool, located: bool) -> Vec<(Option<ElementKind>, Vec<u8>)> {
        let mut out = Vec::new();
        let mut first = [1, 101, 201];
        for (i, counts) in SHAPES.into_iter().enumerate() {
            if indexed {
                for kind in KINDS {
                    let index = usize::from(kind.ordinal());
                    if counts[index] != 0 {
                        let mut only = [0; 3];
                        only[index] = counts[index];
                        out.push((Some(kind), fixture_block(first, only, i % 2 != 0, located)));
                    }
                }
            } else {
                out.push((None, fixture_block(first, counts, i % 2 != 0, located)));
            }
            for (id, count) in first.iter_mut().zip(counts) {
                *id += i64::try_from(count).expect("fixture count");
            }
        }
        out
    }

    fn write_fixture(
        path: &Path,
        blocks: &[(Option<ElementKind>, Vec<u8>)],
        locations: bool,
        host: &Host,
    ) -> Result<()> {
        let mut header = HeaderBuilder::new();
        if locations {
            header = header.optional_feature(crate::HeaderBlock::LOCATIONS_ON_WAYS);
        }
        let compression = Compression::Zlib(ZlibLevel::FAST);
        let mut writer = PbfWriter::new(std::fs::File::create(path)?, compression);
        writer.write_header(&header.build()?)?;
        let host = host.entered();
        for (kind, data) in blocks {
            if let Some(kind) = kind {
                // The claim names the right kind but supplies a deliberately
                // inaccurate count. The planner must use the decoded count.
                let index = BlobIndex {
                    kind: *kind,
                    min_id: 1,
                    max_id: 500,
                    count: 499,
                    bbox: None,
                };
                let frame = crate::writer::frame_blob_pipelined(
                    data,
                    &compression,
                    Some(&index.serialize()),
                    None,
                    None,
                    &host.invocation.metrics().writer,
                )?;
                writer.write_raw_owned(frame)?;
            } else {
                writer.write_primitive_block_no_indexdata(data)?;
            }
        }
        writer.flush()
    }

    /// The old repack grow path captured inline locations when the header declared them.
    fn read_way_with_locations(way: &Way<'_>) -> Result<OwnedWay> {
        let mut owned = read_way(way)?;
        owned.locations = way
            .node_locations()
            .map(|loc| Ok((loc.decimicro_lat()?, loc.decimicro_lon()?)))
            .collect::<Result<_>>()?;
        Ok(owned)
    }

    fn old_write(
        writer: &mut PbfWriter<crate::file_writer::FileWriter>,
        blocks: &[PrimitiveBlock],
        kind: ElementKind,
        cap: NonZeroUsize,
        locations: bool,
    ) -> Result<()> {
        let mut bb = BlockBuilder::with_element_cap_prealloc(cap, cap.get());
        let mut framed = Vec::<OwnedBlock>::new();
        for block in blocks {
            let elements: Vec<_> = block
                .elements()
                .filter(|element| match element {
                    Element::DenseNode(_) | Element::Node(_) => kind == ElementKind::Node,
                    Element::Way(_) => kind == ElementKind::Way,
                    Element::Relation(_) => kind == ElementKind::Relation,
                })
                .collect();
            let shrink = elements.len() >= cap.get();
            if shrink {
                flush_local(&mut bb, &mut framed)?;
            }
            for element in elements {
                match element {
                    Element::DenseNode(n) => {
                        write_single_node_local(&read_dense_node(&n)?, &mut bb, &mut framed)?;
                    }
                    Element::Node(n) => {
                        write_single_node_local(&read_node(&n)?, &mut bb, &mut framed)?;
                    }
                    Element::Way(w) => {
                        let way = if locations {
                            read_way_with_locations(&w)?
                        } else {
                            read_way(&w)?
                        };
                        write_single_way_local(&way, &mut bb, &mut framed)?;
                    }
                    Element::Relation(r) => {
                        write_single_relation_local(&read_relation(&r)?, &mut bb, &mut framed)?;
                    }
                }
            }
            if shrink {
                flush_local(&mut bb, &mut framed)?;
            }
            for output in framed.drain(..) {
                writer.write_primitive_block_owned(output)?;
            }
        }
        flush_local(&mut bb, &mut framed)?;
        for output in framed {
            writer.write_primitive_block_owned(output)?;
        }
        Ok(())
    }

    fn byte_comparison(indexed: bool, locations: bool, compression: Compression) -> Result<()> {
        let directory = pbfhogg_test_scratch::scratch();
        let input = directory.path().join("input.osm.pbf");
        let actual = directory.path().join("actual.osm.pbf");
        let expected = directory.path().join("expected.osm.pbf");
        let host = Host::for_tests();
        let blocks = fixture(indexed, locations);
        write_fixture(&input, &blocks, locations, &host)?;
        let cap = NonZeroUsize::MIN.saturating_add(4);
        let options = RepackOptions {
            elements_per_blob: cap,
            compression,
            allow_unindexed: !indexed,
            ..RepackOptions::default()
        };
        let stats = repack(
            input.as_path(),
            Output::new(&actual, Overwrite::Refuse, &host.diagnostics)?,
            &options,
            &host,
        )?;
        assert_eq!(
            stats.elements_written(),
            SHAPES.into_iter().flatten().sum::<usize>() as u64
        );

        let entered = host.entered();
        let header = ElementReader::open_in(input.as_path(), false, &entered)?
            .header()
            .clone();
        let target =
            Output::new(&expected, Overwrite::Refuse, &host.diagnostics)?.bind(&host.invocation)?;
        let mut writer = writer_from_header(
            &target,
            compression,
            &header,
            &crate::commands::output_header::OutputFacts::carry(
                crate::commands::output_header::Ways::ReencodedWithLocations,
            ),
            &options.header,
            OutputBackend::Buffered,
            &entered,
        )?;
        let blocks: Vec<_> = blocks
            .into_iter()
            .map(|(_, bytes)| PrimitiveBlock::from_vec(bytes))
            .collect::<Result<_>>()?;
        for kind in KINDS {
            old_write(&mut writer, &blocks, kind, cap, locations)?;
        }
        writer.flush()?;
        drop(writer);
        target.publish()?;
        assert_eq!(std::fs::read(actual)?, std::fs::read(expected)?);
        Ok(())
    }

    #[test]
    fn indexed_grow_preserves_legacy_bytes_across_mixed_sizes_and_shrink_runs() -> Result<()> {
        byte_comparison(true, true, Compression::Zlib(ZlibLevel::FAST))?;
        // Uncompressed frames travel as envelope plus owned block.
        byte_comparison(true, true, Compression::None)
    }

    #[test]
    fn forced_mixed_kind_blobs_preserve_legacy_bytes_with_and_without_locations() -> Result<()> {
        let Ok(compression) = Compression::zstd(1) else {
            panic!("zstd level 1 is valid");
        };
        byte_comparison(false, true, compression)?;
        byte_comparison(false, false, Compression::None)
    }
}
