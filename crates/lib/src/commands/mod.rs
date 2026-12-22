// The command layer writes outputs only through `crate::output` (the writer
// factory below takes an `Output`) and scratch only through
// `crate::scratch`; the crate root denies the methods clippy.toml lists.

#[cfg(feature = "commands")]
pub mod altw;
#[cfg(feature = "commands")]
pub mod apply_changes;
pub(crate) mod blob_merge;
pub mod cat;
#[cfg(feature = "commands")]
pub mod check;
#[cfg(feature = "commands")]
pub mod degrade;
pub(crate) mod descriptors;
#[cfg(feature = "commands")]
pub mod diff;
#[cfg(feature = "commands")]
pub mod digest;
#[cfg(feature = "commands")]
pub mod export;
#[cfg(feature = "commands")]
pub mod extract;
#[cfg(feature = "commands")]
pub mod getid;
#[cfg(feature = "commands")]
pub mod getparents;
pub(crate) mod input_front;
#[cfg(feature = "commands")]
pub mod inspect;
#[cfg(feature = "commands")]
pub mod merge_changes;
pub(crate) mod output_header;
#[cfg(feature = "commands")]
pub(crate) mod prepared;
#[cfg(feature = "commands")]
pub(crate) mod relation_closure;
#[cfg(feature = "commands")]
pub mod renumber;
#[cfg(feature = "commands")]
pub mod repack;
#[cfg(feature = "commands")]
pub mod sort;
#[cfg(feature = "commands")]
pub(crate) mod spatial;
pub(crate) mod split;
#[cfg(feature = "commands")]
pub mod tags_count;
#[cfg(feature = "commands")]
pub mod tags_filter;
#[cfg(feature = "commands")]
pub mod time_filter;

use std::path::Path;

use crate::read::probe::{
    HeaderAdmission, front_frames, leading_header_frame, probe_first_data_blob,
    probe_to_first_data_blob,
};
pub use crate::read::probe::{has_indexdata, has_indexdata_in, has_tagdata};
pub use crate::timestamp::{TimestampError, parse_rfc3339_utc};
#[cfg(feature = "commands")]
pub(crate) use crate::timestamp::{
    format_epoch_millis, format_epoch_secs, format_rfc3339_utc, format_rfc3339_utc_millis,
};

use crate::block_builder::{
    BlockBuilder, DenseMetadata, HeaderBuilder, OwnedBlock, PartialMetadata,
};
use crate::error::Error;
use crate::file_writer::FileWriter;
use crate::write::OutputBackend;
use crate::writer::{Compression, PbfWriter};

// Alias for crate::Result kept for short `super::Result` imports inside command
// implementations.
pub(crate) type Result<T> = crate::Result<T>;

// ---------------------------------------------------------------------------
// Shared output helpers
// ---------------------------------------------------------------------------

/// Flush coalesced passthrough chunks as a single `write_raw_chunks` (move, no copy).
pub(crate) fn flush_passthrough_buf(
    chunks: &mut Vec<Vec<u8>>,
    writer: &mut PbfWriter<FileWriter>,
) -> Result<()> {
    if !chunks.is_empty() {
        writer.write_raw_chunks(std::mem::take(chunks))?;
    }
    Ok(())
}

/// Where a worker's finished blocks go when its [`BlockBuilder`] flushes: the
/// receiving end of [`flush_local`] and the `ensure_*_capacity_local`
/// helpers, so one element walk can either keep owned blocks for the writer
/// to frame (`Vec<OwnedBlock>`) or frame each block on the spot from the
/// builder's own buffer ([`FramedBlocks`]).
pub(crate) trait BlockSink {
    /// Take the builder's current block, if it holds one.
    fn flush(&mut self, bb: &mut BlockBuilder) -> Result<()>;
}

/// Owned blocks, for a writer or a later stage to frame: each one moves the
/// builder's encode buffer out (`BlockBuilder::take_owned`).
impl BlockSink for Vec<OwnedBlock> {
    fn flush(&mut self, bb: &mut BlockBuilder) -> Result<()> {
        if let Some(owned) = bb.take_owned()? {
            self.push(owned);
        }
        Ok(())
    }
}

/// Blocks framed as they complete, on the worker that built them: each
/// block is framed straight from the builder's buffer
/// (`BlockBuilder::lend_encoded`), so no encode buffer changes hands and a
/// task holds only compressed frames. The frames are written raw
/// (`PbfWriter::write_raw_owned`), as the worker-framing commands always
/// have.
pub(crate) struct FramedBlocks<'a> {
    compression: Compression,
    metrics: &'a crate::write::metrics::WriterMetrics,
    keep_indexdata: bool,
    keep_tagdata: bool,
    /// The frames so far, each with its block's kind, in flush order.
    pub(crate) frames: Vec<(crate::ElementKind, Vec<u8>)>,
    /// Wall time spent framing the blocks (index serialisation, compression
    /// and blob framing; not their encoding), for callers that report it.
    pub(crate) frame_ns: u64,
    /// Whether a refused block is cut ([`FramedBlocks::cutting`]).
    cut: bool,
}

impl<'a> FramedBlocks<'a> {
    /// Frames carrying the block's indexdata and tagdata.
    pub(crate) fn new(
        compression: Compression,
        metrics: &'a crate::write::metrics::WriterMetrics,
    ) -> Self {
        Self::with_fields(compression, metrics, true, true)
    }

    /// Frames whose `BlobHeader` keeps or omits indexdata and tagdata.
    pub(crate) fn with_fields(
        compression: Compression,
        metrics: &'a crate::write::metrics::WriterMetrics,
        keep_indexdata: bool,
        keep_tagdata: bool,
    ) -> Self {
        Self {
            compression,
            metrics,
            keep_indexdata,
            keep_tagdata,
            frames: Vec::new(),
            frame_ns: 0,
            cut: false,
        }
    }
}

impl FramedBlocks<'_> {
    /// Flush like [`BlockSink::flush`], except that a block too large for a
    /// PBF data blob ([`is_block_overflow`]) is returned as `Ok(Some(error))`
    /// rather than failing: no frame is pushed, and the builder is reset and
    /// ready for the next block all the same (`lend_encoded` encodes and
    /// resets before lending, and the overflow is the callback's outcome, not
    /// its error, so the encode buffer's retention rule still runs). For a
    /// caller that can re-encode the block's elements in smaller pieces.
    pub(crate) fn flush_or_overflow(
        &mut self,
        bb: &mut BlockBuilder,
    ) -> Result<Option<crate::error::Error>> {
        self.lend(bb, false)
    }

    /// Opt this sink into the shared cut (`commands/split.rs`): a block the
    /// writer refuses as too large is cut between elements on its lent
    /// bytes, inside the lend, and each piece framed with the index and
    /// tagdata scanned from its own bytes; a block no plan fits keeps its
    /// typed refusal. Only [`BlockSink::flush`] cuts, never
    /// [`Self::flush_or_overflow`], whose caller replays the overflow
    /// itself. Repack and degrade do not opt in: their layouts are count
    /// rules. A block that frames costs nothing more; the cut runs only on
    /// the writer's refusal.
    pub(crate) fn cutting(mut self) -> Self {
        self.cut = true;
        self
    }

    fn frame(
        &mut self,
        bytes: &[u8],
        index: &crate::blob_meta::BlobIndex,
        tagdata: Option<&[u8]>,
    ) -> Result<Vec<u8>> {
        let indexdata = index.serialize();
        crate::writer::frame_blob_pipelined(
            bytes,
            &self.compression,
            self.keep_indexdata.then_some(indexdata.as_slice()),
            if self.keep_tagdata { tagdata } else { None },
            None,
            self.metrics,
        )
    }

    fn lend(
        &mut self,
        bb: &mut BlockBuilder,
        recover: bool,
    ) -> Result<Option<crate::error::Error>> {
        let outcome = bb.lend_encoded(|block| {
            let t_frame = crate::counters::Stopwatch::start();
            match self.frame(block.bytes, &block.index, block.tagdata) {
                Ok(frame) => {
                    self.frames.push((block.index.kind, frame));
                    self.frame_ns += t_frame.elapsed_ns();
                    Ok(None)
                }
                Err(error) if is_block_overflow(&error) => {
                    if !(recover && self.cut) {
                        return Ok(Some(error));
                    }
                    let limits = split::Limits::new(self.compression);
                    let cut = split::cut_lent(
                        block.bytes,
                        block.index.kind,
                        block.index.count,
                        &limits,
                        &mut |piece| {
                            // Only each piece's framing is timed, as for a
                            // block that frames whole; the plan is not.
                            let t_piece = crate::counters::Stopwatch::start();
                            let frame =
                                self.frame(&piece.bytes, &piece.index, piece.tagdata.as_deref())?;
                            self.frames.push((piece.index.kind, frame));
                            self.frame_ns += t_piece.elapsed_ns();
                            Ok(())
                        },
                    )?;
                    Ok(if cut { None } else { Some(error) })
                }
                Err(error) => Err(error),
            }
        })?;
        Ok(outcome.flatten())
    }
}

/// Whether `error` is a data block's payload or encoded body over the PBF
/// blob limits: the one framing failure that cutting the block's elements
/// into smaller blocks can cure. Header-blob parts, and every other error,
/// are not.
pub(crate) fn is_block_overflow(error: &crate::error::Error) -> bool {
    use crate::error::{ErrorKind, OversizePart};
    matches!(
        error.kind(),
        ErrorKind::BlobTooLarge {
            part: OversizePart::Payload | OversizePart::Body,
            ..
        }
    )
}

impl BlockSink for FramedBlocks<'_> {
    fn flush(&mut self, bb: &mut BlockBuilder) -> Result<()> {
        match self.lend(bb, true)? {
            Some(error) => Err(error),
            None => Ok(()),
        }
    }
}

/// A worker's long-lived block builder, kept across the tasks of a worker
/// pool (an ordered pool's worker state, or apply-changes' rewrite workers)
/// as the worker's local state, built on the worker's own thread, so the
/// builder need not be `Send`: its buffers stay warm from one input blob to
/// the next instead of being preallocated and regrown per blob. Every
/// builder scratch buffer above the retention limit is released at each
/// block, and the encode buffer once a lent block has been framed (see
/// `BlockBuilder::release_outliers` and `BlockBuilder::lend_encoded`), so
/// the worker keeps a fixed bound, not the union of every outlier it met.
/// The last block's tag-key index is the one thing kept until the next
/// block replaces it.
///
/// What a kept builder holds is its working set, one block's worth per
/// buffer: at planet, hundreds of MB summed over apply-changes' rewrite
/// workers, with every buffer under the limit (`reference/performance/apply-changes.md`,
/// "apply-changes' retained encode storage, attributed"). That is the price
/// of keeping it, measured against per-blob builders when this was adopted;
/// lowering it means removing buffers that duplicate another's bytes, not
/// releasing ones the next block needs again.
pub(crate) struct WorkerBuilder {
    bb: BlockBuilder,
}

impl WorkerBuilder {
    pub(crate) fn new(bb: BlockBuilder) -> Self {
        Self { bb }
    }

    /// The builder for one task. A task that succeeded left it reset (every
    /// task ends with an unconditional flush, and a flush resets the builder
    /// whether or not it had a block to encode, pre-seeded string table
    /// included), and a task that failed ends its worker (neither pool hands
    /// a worker more work after a failure), so a builder still holding
    /// elements here is a broken invariant: refused, rather than letting
    /// another blob's elements into this one's output.
    pub(crate) fn task(&mut self) -> Result<&mut BlockBuilder> {
        if !self.bb.is_empty() {
            return Err(crate::error::Error::internal(
                "a worker block builder began a task holding another task's elements",
            ));
        }
        Ok(&mut self.bb)
    }
}

/// Flush the current block from a [`BlockBuilder`] into a worker's
/// [`BlockSink`].
///
/// Never touches a `PbfWriter`, so it can be called from worker threads.
pub(crate) fn flush_local<O: BlockSink + ?Sized>(
    bb: &mut BlockBuilder,
    output: &mut O,
) -> Result<()> {
    output.flush(bb)
}

/// Ensure the [`BlockBuilder`] has capacity for a node, flushing to local
/// output if full. Used by rayon worker threads in parallel batch processing.
///
/// These helpers cut by element kind and count only, never by bytes. A
/// block whose content passes the blob payload limit is refused when it is
/// framed, with the typed `BlobTooLarge` error, and nothing is published.
/// That is deliberate: repack's and degrade's output layouts are documented
/// count rules (the verifier predicts them from claims, and degrade's
/// unsort modes place their inversions by count), so a byte cut here would
/// silently break them, and a pre-add threshold cannot be exact without the
/// incoming element's size (a block under any threshold can still be
/// pushed over by its next element). A command that needs to write such
/// blocks recovers on the typed overflow with its records retained, as
/// apply-changes does (`apply_changes/overflow.rs`), or cuts the finished
/// wire bytes with the shared cut (`commands/split.rs`), as renumber, the
/// history time-filter, the sort / `cat --dedupe` sweep and
/// add-locations-to-ways do through their own integration points. The
/// blob-local re-encoders (cat re-encode, snapshot time-filter, extract,
/// multi-extract, tags-filter, getid, getparents) opt in through
/// [`FramedBlocks::cutting`], which cuts on the writer's refusal, or
/// `split::fit_blocks` over owned blocks before they are written. Repack
/// and degrade do not opt in.
pub(crate) fn ensure_node_capacity_local<O: BlockSink + ?Sized>(
    bb: &mut BlockBuilder,
    output: &mut O,
) -> Result<()> {
    if !bb.can_add_node() {
        flush_local(bb, output)?;
    }
    Ok(())
}

/// Ensure the [`BlockBuilder`] has capacity for a way, flushing to local
/// output if full.
pub(crate) fn ensure_way_capacity_local<O: BlockSink + ?Sized>(
    bb: &mut BlockBuilder,
    output: &mut O,
) -> Result<()> {
    if !bb.can_add_way() {
        flush_local(bb, output)?;
    }
    Ok(())
}

/// Ensure the [`BlockBuilder`] has capacity for a relation, flushing to local
/// output if full.
pub(crate) fn ensure_relation_capacity_local<O: BlockSink + ?Sized>(
    bb: &mut BlockBuilder,
    output: &mut O,
) -> Result<()> {
    if !bb.can_add_relation() {
        flush_local(bb, output)?;
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// Header overrides (--generator, --output-header)
// ---------------------------------------------------------------------------

/// What an override does to one output header field.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum FieldOverride<T> {
    /// No override: the command's output-header policy decides the field.
    #[default]
    Unchanged,
    /// Write this value, whatever the policy would have written.
    Set(T),
    /// Do not write the field, whatever the policy would have written
    /// (`--output-header KEY=` with an empty value).
    Clear,
}

/// Header field overrides from `--generator` and `--output-header` CLI flags.
#[derive(Default)]
pub struct HeaderOverrides {
    /// The writing program. An empty string is written as a present, empty
    /// field (osmium writes the writing program unconditionally too).
    pub generator: Option<String>,
    pub replication_timestamp: FieldOverride<i64>,
    pub replication_sequence_number: FieldOverride<i64>,
    pub replication_base_url: FieldOverride<String>,
}

#[derive(Clone, Copy)]
enum HeaderOverrideKind {
    Timestamp,
    SequenceNumber,
    BaseUrl,
}

#[derive(Clone, Copy)]
struct HeaderOverrideKey {
    kind: HeaderOverrideKind,
    name: &'static str,
}

impl HeaderOverrideKey {
    const ALL: [Self; 3] = [
        Self {
            kind: HeaderOverrideKind::Timestamp,
            name: "osmosis_replication_timestamp",
        },
        Self {
            kind: HeaderOverrideKind::SequenceNumber,
            name: "osmosis_replication_sequence_number",
        },
        Self {
            kind: HeaderOverrideKind::BaseUrl,
            name: "osmosis_replication_base_url",
        },
    ];

    fn parse(value: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|key| key.name == value)
    }

    fn help_list() -> String {
        Self::ALL
            .into_iter()
            .map(|key| key.name)
            .collect::<Vec<_>>()
            .join(", ")
    }
}

/// One parsed `--output-header KEY=VALUE` entry.
///
/// Parsing one entry on its own is what lets a front end refuse a malformed
/// value at its argument boundary, before any input is opened; the overrides
/// are then assembled from already-typed entries by
/// [`HeaderOverrides::from_entries`], which cannot fail.
///
/// `None` is an entry with an empty value (`KEY=`): the field is not written.
/// osmium means the same by an empty value (libosmium's PBF writer skips an
/// empty replication field).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum OutputHeaderEntry {
    ReplicationTimestamp(Option<i64>),
    ReplicationSequenceNumber(Option<i64>),
    ReplicationBaseUrl(Option<String>),
}

impl std::str::FromStr for OutputHeaderEntry {
    type Err = Error;

    fn from_str(entry: &str) -> Result<Self> {
        let (key, value) = entry.split_once('=').ok_or_else(|| {
            Error::invalid_argument(format!(
                "invalid output header entry: '{entry}' (expected key=value)"
            ))
        })?;
        let key = HeaderOverrideKey::parse(key).ok_or_else(|| {
            Error::invalid_argument(format!(
                "unknown output header key: '{key}' (supported: {})",
                HeaderOverrideKey::help_list()
            ))
        })?;
        if value.is_empty() {
            return Ok(match key.kind {
                HeaderOverrideKind::Timestamp => Self::ReplicationTimestamp(None),
                HeaderOverrideKind::SequenceNumber => Self::ReplicationSequenceNumber(None),
                HeaderOverrideKind::BaseUrl => Self::ReplicationBaseUrl(None),
            });
        }
        Ok(match key.kind {
            // Integer seconds or RFC 3339, the same two spellings
            // time-filter's cutoff takes.
            HeaderOverrideKind::Timestamp => {
                Self::ReplicationTimestamp(Some(match value.parse::<i64>() {
                    Ok(seconds) => seconds,
                    Err(_) => parse_rfc3339_utc(value).map_err(|_| {
                        Error::invalid_argument(format!(
                            "invalid {}: '{value}' (expected UNIX seconds or \
                             YYYY-MM-DDTHH:MM:SSZ, or nothing to omit the field)",
                            key.name
                        ))
                    })?,
                }))
            }
            HeaderOverrideKind::SequenceNumber => {
                Self::ReplicationSequenceNumber(Some(value.parse::<i64>().map_err(|_| {
                    Error::invalid_argument(format!(
                        "invalid {}: '{value}' (expected an integer, or nothing to \
                         omit the field)",
                        key.name
                    ))
                })?))
            }
            HeaderOverrideKind::BaseUrl => Self::ReplicationBaseUrl(Some(value.to_string())),
        })
    }
}

impl HeaderOverrides {
    /// Parse CLI arguments into header overrides.
    ///
    /// `output_headers` entries have the format `key=value`.
    pub fn parse(generator: Option<String>, output_headers: &[String]) -> Result<Self> {
        let entries = output_headers
            .iter()
            .map(|entry| entry.parse::<OutputHeaderEntry>())
            .collect::<Result<Vec<_>>>()?;
        Ok(Self::from_entries(generator, entries))
    }

    /// Assemble overrides from already-parsed entries. A later entry for the
    /// same field replaces an earlier one, a clear included.
    #[must_use]
    pub fn from_entries(
        generator: Option<String>,
        entries: impl IntoIterator<Item = OutputHeaderEntry>,
    ) -> Self {
        fn field<T>(value: Option<T>) -> FieldOverride<T> {
            value.map_or(FieldOverride::Clear, FieldOverride::Set)
        }
        let mut ov = HeaderOverrides {
            generator,
            ..Default::default()
        };
        for entry in entries {
            match entry {
                OutputHeaderEntry::ReplicationTimestamp(ts) => ov.replication_timestamp = field(ts),
                OutputHeaderEntry::ReplicationSequenceNumber(seq) => {
                    ov.replication_sequence_number = field(seq);
                }
                OutputHeaderEntry::ReplicationBaseUrl(url) => {
                    ov.replication_base_url = field(url);
                }
            }
        }
        ov
    }

    /// Return the generated long help for the supported output-header keys.
    #[doc(hidden)]
    #[must_use]
    pub fn output_header_help() -> String {
        format!(
            "Set output header fields (repeatable, format: key=value). Supported keys: {}. \
             The timestamp takes UNIX seconds or YYYY-MM-DDTHH:MM:SSZ. Each key replaces \
             only its own field; an empty value (key=) omits the field.",
            HeaderOverrideKey::help_list()
        )
    }

    /// Apply overrides to a header builder. Called last by
    /// [`output_header::build`] so CLI flags always win.
    pub(crate) fn apply<'a>(&'a self, mut hb: HeaderBuilder<'a>) -> HeaderBuilder<'a> {
        if let Some(program) = &self.generator {
            hb = hb.writing_program(program);
        }
        hb = match self.replication_timestamp {
            FieldOverride::Unchanged => hb,
            FieldOverride::Set(ts) => hb.replication_timestamp(ts),
            FieldOverride::Clear => hb.without_replication_timestamp(),
        };
        hb = match self.replication_sequence_number {
            FieldOverride::Unchanged => hb,
            FieldOverride::Set(seq) => hb.replication_sequence_number(seq),
            FieldOverride::Clear => hb.without_replication_sequence_number(),
        };
        match &self.replication_base_url {
            FieldOverride::Unchanged => hb,
            FieldOverride::Set(url) => hb.replication_base_url(url),
            FieldOverride::Clear => hb.without_replication_base_url(),
        }
    }
}

/// Open a pipelined writer whose header [`output_header::build_one`] derives
/// from one input header and the facts the command states about its output.
///
/// Supports O_DIRECT and io_uring when the corresponding features are compiled
/// in and `backend` asks for them.
#[allow(clippy::too_many_arguments)]
pub(crate) fn writer_from_header(
    output: &crate::output::BoundOutput,
    compression: Compression,
    header: &crate::HeaderBlock,
    facts: &output_header::OutputFacts,
    overrides: &HeaderOverrides,
    backend: OutputBackend,
    host: &crate::host::Entered<'_>,
) -> Result<PbfWriter<FileWriter>> {
    let built = output_header::build_one(header, facts, overrides, host)?;
    writer_from_header_bytes(output, compression, &built.bytes, backend, host)
}

/// Open an output writer from prebuilt header bytes on the given backend.
///
/// The one place the backend is turned into a `PbfWriter`, and so the one
/// place that refuses a backend whose feature is not compiled. A command whose
/// output pass is writer-bound at default `zlib:6` compression (apply-changes,
/// ALTW pass 2) passes `backend.parallel_by_default()` to get
/// `PbfWriter::to_path_parallel`, which lifts the ~1.5 GB/s NVMe single-thread
/// write ceiling.
///
/// Takes the run's [`BoundOutput`](crate::output::BoundOutput) rather than a
/// path: every backend writes the staging file, and only the command's single
/// publication owner renames it into place. The writer is
/// [`BoundOutput::pbf_writer`](crate::output::BoundOutput::pbf_writer): it holds the
/// output's writing session and leaves the `fsync` to publication.
pub(crate) fn writer_from_header_bytes(
    output: &crate::output::BoundOutput,
    compression: Compression,
    header_bytes: &[u8],
    backend: OutputBackend,
    host: &crate::host::Entered<'_>,
) -> Result<PbfWriter<FileWriter>> {
    output.pbf_writer_unissued(compression, header_bytes, backend, host)
}

/// Apply per-attribute cleaning to a dense node's metadata. A cleaned field
/// becomes its zero value; the node's `DenseInfo` column set is kept, so
/// cleaning neither adds nor drops a column.
pub(crate) fn clean_metadata<'a>(
    meta: Option<DenseMetadata<'a>>,
    clean: &cat::CleanAttrs,
) -> Option<DenseMetadata<'a>> {
    if !clean.any() {
        return meta;
    }
    meta.map(
        |DenseMetadata {
             meta: mut m,
             columns,
             mut explicit,
         }| {
            // A versioned slot claims every present column as decoded, zeros
            // included; dropping its version leaves a slot that would read a
            // kept 0, uid 0 or empty user as padding, so the kept columns are
            // marked explicit and the builder writes the node plain where one
            // holds such a value. A cleaned field is the 0 osmium's `--clean`
            // writes, which a versionless slot holds as padding, as it always
            // has: it is never explicit, so cleaning cannot fabricate a claim.
            // `visible` true is not kept as a claim when the version goes (a
            // versionless slot never claims it); false survives either way.
            if clean.version && m.version >= 1 {
                explicit = columns.kept_value_columns([
                    clean.timestamp,
                    clean.changeset,
                    clean.uid,
                    clean.user,
                ]);
            } else if clean.timestamp {
                explicit = explicit.without_timestamp();
            }
            if clean.version {
                m.version = 0;
            }
            if clean.changeset {
                m.changeset = 0;
            }
            if clean.timestamp {
                m.timestamp = 0;
            }
            if clean.uid {
                m.uid = 0;
            }
            if clean.user {
                m.user = "";
            }
            DenseMetadata {
                meta: m,
                columns,
                explicit,
            }
        },
    )
}

/// [`clean_metadata`] for a plain element's partial metadata: a cleaned
/// field the element carries becomes its zero value, as for complete
/// metadata (osmium's `--clean` values); a field it does not carry stays
/// absent, so cleaning never fabricates a field.
pub(crate) fn clean_partial_metadata<'a>(
    meta: Option<PartialMetadata<'a>>,
    clean: &cat::CleanAttrs,
) -> Option<PartialMetadata<'a>> {
    if !clean.any() {
        return meta;
    }
    meta.map(|mut m| {
        if clean.version {
            m.version = m.version.map(|_| 0);
        }
        if clean.changeset {
            m.changeset = m.changeset.map(|_| 0);
        }
        if clean.timestamp {
            m.timestamp = m.timestamp.map(|_| 0);
        }
        if clean.uid {
            m.uid = m.uid.map(|_| 0);
        }
        if clean.user {
            m.user = m.user.map(|_| "");
        }
        m
    })
}

/// Check for indexdata and return an error if missing (unless `force` is set).
///
/// Returns `true` if indexdata is present, `false` if absent but `force` is set;
/// the forced case emits the one keyed Note every forced run shares.
/// The `reason` is a complete sentence naming what indexdata buys this run
/// and so what a forced run loses, e.g. "input PBF has no blob-level
/// indexdata. Without it, blobs cannot be skipped by element type, so blobs
/// of unselected types are decompressed too." A filter the command applies
/// still applies to every decoded element on a forced run, so a reason never
/// calls it ineffective; and a run that would skip nothing on indexdata does
/// not call this at all, since it has no slower path to refuse.
// Call sites own acceptance policy and the reason: getparents can choose a
// scan arm without refusing input, extract gates only complete/smart, and
// renumber requires metadata in every scheduled blob with no force fallback.
// Do not infer those decisions from this shared first-blob probe. Geocode
// separately grants unindexed input via allow_unindexed without overwrite.
//
// A pinned `input` is probed through its pin, so a command that pins reads
// the same file here as in its passes.
pub(crate) fn require_indexdata<'a>(
    input: impl Into<crate::read::input::InputSource<'a>>,
    direct_io: bool,
    force: bool,
    reason: &str,
    host: &crate::host::Entered<'_>,
) -> Result<bool> {
    let source = input.into();
    // Hint only: the command decodes its own header afterwards, so the
    // refusal order matches `InputFront::require_indexdata` (indexdata
    // question first, header admission when the command reads the header).
    let (present, _) = probe_first_data_blob(
        source,
        direct_io,
        HeaderAdmission::Skip,
        &host.diagnostics,
        &host.invocation,
    )?;
    indexdata_policy(present, source.path(), force, reason, host)
}

/// The acceptance half of [`require_indexdata`], for a caller that already
/// holds the first-data-blob hint (an [`input_front::InputFront`]).
pub(crate) fn indexdata_policy(
    present: bool,
    path: &Path,
    force: bool,
    reason: &str,
    host: &crate::host::Entered<'_>,
) -> Result<bool> {
    if !force && !present {
        return Err(crate::error::new_missing_indexdata(reason)
            .locate(crate::error::Location::in_file(path)));
    }
    if !present {
        // The one statement every forced run on unindexed input makes. It
        // shares the reader's key, so the filter notes that would follow
        // from the same run are folded into it. It names no speed: what a
        // forced run loses is the reason's subject, and whether that costs
        // this file anything (a tag index may skip the same blobs, a file
        // may hold only the selected kind) is not known here.
        crate::host::diag_once!(
            host.diagnostics,
            &host.invocation,
            Note,
            "reader.filter_without_indexdata",
            "Input contains blobs without indexdata; proceeding without its optimizations"
        );
    }
    Ok(present)
}

/// Check that a PBF file declares `Sort.Type_then_ID`.
///
/// `context` identifies the file role, and `reason` explains why this command
/// requires sorted input. The error is [`ErrorKind::Unsorted`] located at
/// `path`; how to sort the file is the front end's advice.
///
/// [`ErrorKind::Unsorted`]: crate::ErrorKind::Unsorted
pub(crate) fn require_sorted(
    is_sorted: bool,
    path: &Path,
    context: &str,
    reason: &str,
) -> Result<()> {
    if !is_sorted {
        return Err(crate::error::new_unsorted(format!(
            "{context} does not declare Sort.Type_then_ID in its header. {reason}"
        ))
        .locate(crate::error::Location::in_file(path)));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A block past the 32 MiB payload limit, built by count: three
    /// relations with 13 MiB values, uncompressed so the run stays cheap.
    fn oversized_block() -> BlockBuilder {
        let mut bb = BlockBuilder::new();
        for id in 1..=3i64 {
            let value = "v".repeat(13 << 20) + &id.to_string();
            let members = [crate::block_builder::MemberData {
                id: crate::MemberId::Node(id),
                role: "outer",
            }];
            bb.add_relation(id, [("name", value.as_str())], &members, None);
        }
        bb
    }

    /// An opted-in sink cuts a block the writer refuses into frames that
    /// each hold some of its relations, in order; the strict sink, and
    /// `flush_or_overflow` on an opted-in one, keep the typed refusal.
    #[test]
    #[allow(clippy::unwrap_used)]
    fn a_cutting_sink_frames_an_oversized_block_in_pieces() {
        let compression = crate::write::compression::Compression::None;
        let metrics = crate::write::metrics::WriterMetrics::new();

        let mut strict = FramedBlocks::new(compression, &metrics);
        let error = BlockSink::flush(&mut strict, &mut oversized_block()).unwrap_err();
        assert!(is_block_overflow(&error), "{error}");
        assert!(strict.frames.is_empty());

        let mut cutting = FramedBlocks::new(compression, &metrics).cutting();
        let overflow = cutting.flush_or_overflow(&mut oversized_block()).unwrap();
        assert!(overflow.as_ref().is_some_and(is_block_overflow));
        assert!(cutting.frames.is_empty());

        let mut bb = oversized_block();
        BlockSink::flush(&mut cutting, &mut bb).unwrap();
        assert!(bb.is_empty());
        assert!(cutting.frames.len() >= 2, "{} frames", cutting.frames.len());
        let mut ids = Vec::new();
        for (kind, frame) in &cutting.frames {
            assert_eq!(*kind, crate::ElementKind::Relation);
            let mut reader = crate::blob::BlobReader::new(std::io::Cursor::new(frame.clone()));
            let block = reader.next().unwrap().unwrap().to_primitiveblock().unwrap();
            ids.extend(block.elements().map(|e| match e {
                crate::Element::Relation(r) => r.id(),
                _ => 0,
            }));
        }
        assert_eq!(ids, [1, 2, 3]);
    }
}
