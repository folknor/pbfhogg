//! Concatenate PBF files with optional type filtering. Equivalent to `osmium cat`.

pub(crate) mod dedupe;
mod raw;
pub(crate) mod reindex;
mod repair;

use crate::blob::{
    BlobKind, decode_blob_to_headerblock, decompress_blob_raw, decompress_blob_raw_into,
};
use crate::blob_meta::scan_block_ids_and_tags;
use crate::block_builder::{BlockBuilder, MemberData, OwnedBlock};
use crate::commands::header_overrides::HeaderOverrides;
use crate::commands::pbf_output::{
    ensure_node_capacity_local, ensure_relation_capacity_local, ensure_way_capacity_local,
};
use crate::file_reader::FileReader;
use crate::owned::{
    TypeFilter, declared_way_locations, dense_node_metadata, element_metadata, way_locations,
};
use crate::write::OutputBackend;
use crate::writer::{Compression, PbfWriter};
use crate::{BlobFilter, Element, ElementKind, PrimitiveBlock};

use super::Result;
use super::clean::{CleanAttrs, clean_metadata, clean_partial_metadata};
use super::output_header::{Declared, OutputFacts, OutputHeader, Ways};
use crate::commands::pbf_output::{finish_passthrough, flush_local};
use crate::error::Error;
use crate::file_writer::FileWriter;
use crate::read::frame::Frames;
use crate::read::input::{InputSource, PinnedInput};
use crate::read::probe::require_indexdata;
use crate::scan::classify::{self, StreamIndex};
use raw::RawInput;

/// Options of [`concatenate`].
#[derive(Clone, Debug)]
pub struct ConcatenateOptions {
    /// Write only these kinds of element. The default is
    /// [`all`](TypeFilter::all). With [`none`](TypeFilter::none), the output
    /// has a header and no elements.
    pub type_filter: TypeFilter,
    /// The metadata to clean. If there is any, every blob to be written is
    /// decoded and encoded anew, and ways lose their locations.
    pub clean: CleanAttrs,
    /// Decode every blob to be written, and repair those that no reader
    /// accepts because metadata of an element, or of a group of nodes, is
    /// stored in several parts (a repeated `Info` or `DenseInfo` message).
    ///
    /// The parts are merged as the protobuf specification has it: of a value
    /// that is there twice the last counts, and lists are joined. A blob that
    /// is still invalid then, or is for another reason, fails the run, also
    /// where it would be copied without this option. Where nothing has to be
    /// repaired and nothing is invalid, the output is the same as without it.
    ///
    /// With a [`type_filter`](Self::type_filter) for one or two kinds, this
    /// needs [`clean`](Self::clean) as well: see [`validate`](Self::validate).
    pub repair_repeated_info: bool,
    /// Compression of the blobs that are encoded. Blobs that are copied keep
    /// the compression they have.
    pub compression: Compression,
    /// How the output is written. `None`, the default, is the
    /// [`Buffered`](OutputBackend::Buffered) backend.
    pub backend: Option<OutputBackend>,
    /// Read the inputs with `O_DIRECT`. Needs the `linux-direct-io` feature.
    ///
    /// This covers every read, unless metadata is [cleaned](Self::clean). Then
    /// it covers only small reads of the headers and of the first blobs,
    /// which can still be what the system refuses; the elements are read
    /// through the page cache.
    pub direct_reads: bool,
    /// Accept inputs without indexdata where the
    /// [`type_filter`](Self::type_filter) is for one or two kinds, at the cost
    /// of decoding their blobs and encoding the elements anew, without the
    /// locations of ways. Nothing else needs this.
    ///
    /// The first blob for elements decides whether an input has indexdata, even
    /// if it is empty.
    /// Later blobs without it need no permission. They can still be refused,
    /// for what the header declares of their ways: see the
    /// [errors](concatenate#errors).
    pub allow_unindexed: bool,
    /// Header fields to write instead of the ones [`concatenate`] works out.
    pub header: HeaderOverrides,
}

impl Default for ConcatenateOptions {
    fn default() -> Self {
        Self {
            type_filter: TypeFilter::all(),
            clean: CleanAttrs::default(),
            repair_repeated_info: false,
            compression: Compression::default(),
            backend: None,
            direct_reads: false,
            allow_unindexed: false,
            header: HeaderOverrides::default(),
        }
    }
}

impl ConcatenateOptions {
    /// Check that the options do not contradict each other. [`concatenate`]
    /// does this before it opens an input; call it yourself to refuse a
    /// request before preparing an output for it. It says nothing about the inputs, or about what this
    /// build and system support.
    ///
    /// # Errors
    ///
    /// [`InvalidArgument`](crate::ErrorKind::InvalidArgument) for
    /// [`repair_repeated_info`](Self::repair_repeated_info) with a
    /// [`type_filter`](Self::type_filter) for one or two kinds and nothing to
    /// [`clean`](Self::clean): blobs of the kinds wanted are then copied
    /// without decoding them.
    pub fn validate(&self) -> Result<()> {
        if self.repair_repeated_info && self.selects_some_kinds() && !self.clean.any() {
            return Err(Error::invalid_argument(
                "repair with a type filter needs clean: without it, blobs of the selected \
                 kinds are copied unread",
            ));
        }
        Ok(())
    }

    /// Whether the type filter tells kinds apart: every kind is no filter,
    /// and no kind leaves nothing to look for.
    fn selects_some_kinds(&self) -> bool {
        matches!(self.type_filter.count(), 1 | 2)
    }
}

/// What [`concatenate`] did with the blobs of its inputs.
///
/// Each blob with elements was copied, rewritten or encoded anew, and counts
/// as one of these. One that the
/// [`type_filter`](ConcatenateOptions::type_filter) skipped by its indexdata
/// counts nowhere.
#[non_exhaustive]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ConcatenateStats {
    /// Blobs written with their data as it was, if with new indexdata.
    // Sidecar `cat_blobs_passthrough`.
    pub blobs_copied: u64,
    /// Blobs that were repaired and otherwise left as they were. A repaired
    /// blob can be encoded anew instead, and always is when metadata is
    /// cleaned.
    // Sidecar `cat_blobs_rewritten`.
    pub blobs_rewritten: u64,
    /// Blobs whose elements were encoded anew, those included of which no
    /// element was left to write. This is not the number of blobs that came
    /// of them.
    // Sidecar `cat_blobs_reencoded`.
    pub blobs_reencoded: u64,
    /// Elements written from [`blobs_reencoded`](Self::blobs_reencoded).
    /// Nobody counted those in the other blobs.
    pub elements_reencoded: u64,
    /// Those of the blobs counted above whose data was looked into: all but the
    /// ones copied on the strength of their indexdata.
    // Sidecar `cat_blobs_payloads_opened`.
    pub blobs_opened: u64,
    /// Blobs in which metadata was repaired, whether they were then rewritten
    /// or encoded anew.
    pub blobs_repaired: u64,
}

impl ConcatenateStats {
    /// The command line's summary.
    #[doc(hidden)]
    pub fn write_summary(&self, w: &mut impl std::io::Write) -> std::io::Result<()> {
        let mut fates: Vec<String> = Vec::new();
        if self.blobs_reencoded > 0 {
            fates.push(format!(
                "Rebuilt elements from {} input blobs ({} elements written)",
                self.blobs_reencoded, self.elements_reencoded,
            ));
        }
        if self.blobs_rewritten > 0 {
            fates.push(format!("{} blobs rewritten", self.blobs_rewritten));
        }
        if self.blobs_copied > 0 || fates.is_empty() {
            fates.push(format!("{} blobs passed through", self.blobs_copied));
        }
        writeln!(w, "{}", fates.join("; "))?;
        if self.blobs_opened > self.blobs_reencoded + self.blobs_rewritten {
            writeln!(
                w,
                "Opened the payloads of {} input blobs",
                self.blobs_opened,
            )?;
        }
        if self.blobs_repaired > 0 {
            writeln!(w, "Repaired {} input blobs", self.blobs_repaired)?;
        }

        Ok(())
    }
}

/// Write the elements of one or more PBFs to a new one, file after file.
///
/// The elements keep their order. Nothing is merged: an element that two
/// inputs have is written twice. To combine sorted files into a sorted one, see
/// [`merge`](crate::transform::merge).
///
/// The options can leave out kinds of element, clean metadata and repair one
/// kind of damage.
///
/// # What is copied and what is encoded anew
///
/// With default options, blobs are copied:
///
/// - One with indexdata is copied as it is, without looking into it. Indexdata
///   that is wrong is copied too; [`reindex`](crate::transform::reindex)
///   replaces it.
/// - One without gets some, and a list of tag keys if there is room; its data is
///   copied, and so are the other fields of its blob header. So this function turns a file
///   from elsewhere into one that the operations that ask for indexdata take.
/// - If it is one that [indexdata cannot describe](crate::transform#indexdata),
///   its elements are encoded anew, in blobs of one kind each. If it has no
///   elements, it is left out.
///
/// With a [`type_filter`](ConcatenateOptions::type_filter) for one or two
/// kinds, blobs with indexdata are copied or skipped by the kind it claims, and
/// the elements wanted from the others are encoded anew. With something to
/// [`clean`](ConcatenateOptions::clean), all are encoded anew.
///
/// Encoding anew cuts coordinates off after 10^-7 degree and times after the
/// second, and drops fields that pbfhogg does not know. Blobs that hold something other than a
/// header or elements are never written.
///
/// # Input
///
/// The inputs can be in any order. Each is opened more than once, and pinned
/// for the run: see [`InputSource::pin`](crate::InputSource::pin).
/// That takes a file descriptor for each input, or one for a path that is given
/// several times, and some more. The run asks
/// [`Host::process`](crate::host::Host::process) for them before it reads
/// anything, and never raises the limit of the process itself.
///
/// # Output
///
/// The output has a header of its own:
///
/// - It is declared sorted if there is one input and that is. Of several
///   inputs it never is, even where their elements happen to be in order.
/// - It has history if any input does.
/// - The bounding box takes in those of all inputs, and is left out if one has
///   none.
/// - The source and the replication state are kept where all inputs agree on
///   them.
/// - If all inputs declare `LocationsOnWays`, so does the output, and its ways
///   keep their locations, unless metadata is cleaned. With a type filter for
///   one or two kinds it does so only if the first blob for elements of each
///   input has indexdata.
/// - What else pbfhogg can store with ways for later runs is declared, at most,
///   where there is one input and no metadata is cleaned.
///
/// [`header`](ConcatenateOptions::header) comes last.
///
/// # Errors
///
/// Besides the [errors every operation shares](crate::transform#errors), by
/// [`ErrorKind`](crate::ErrorKind):
///
/// - [`InvalidArgument`](crate::ErrorKind::InvalidArgument): `inputs` is empty,
///   the options [contradict each other](ConcatenateOptions::validate), an
///   input is not a regular file, the host allows too few file descriptors,
///   or this build lacks the feature that the output backend needs.
/// - [`MissingIndexdata`](crate::ErrorKind::MissingIndexdata): an input has no
///   indexdata, the type filter is for one or two kinds and
///   [`allow_unindexed`](ConcatenateOptions::allow_unindexed) is off.
///   So is one, whatever that says, whose first blob for elements has
///   indexdata and a later one with ways has none, if the header declares
///   locations or something else of the ways: encoded anew, these would lose it.
///   Without the filter, this function completes the indexdata of such a file,
///   if it is not refused as `NotIndexable` or `UnlocatedWay`.
/// - [`NotIndexable`](crate::ErrorKind::NotIndexable): a blob without indexdata is one that
///   [indexdata cannot describe](crate::transform#indexdata), and a way in it would
///   lose what the header declares besides locations.
///   [`sort`](crate::transform::sort) with `distrust_blob_indexes` takes it,
///   unless it refuses it for another fault, such as `UnlocatedWay`.
/// - [`UnlocatedWay`](crate::ErrorKind::UnlocatedWay): the output declares
///   `LocationsOnWays`, but a way that has to be encoded lacks locations for its
///   nodes.
///
/// # Example
///
/// Give a file indexdata, and leave out who made each version.
/// [`Host`](crate::host::Host#example) shows how to build `host`.
///
/// ```rust,no_run
/// use std::path::Path;
///
/// use pbfhogg::transform::{ConcatenateOptions, concatenate};
/// use pbfhogg::{CleanAttrs, Output, Overwrite};
///
/// # fn run(host: &pbfhogg::host::Host) -> pbfhogg::Result<()> {
/// concatenate(
///     &[Path::new("denmark.osm.pbf")],
///     Output::new(Path::new("clean.osm.pbf"), Overwrite::Refuse, &host.diagnostics)?,
///     &ConcatenateOptions {
///         clean: CleanAttrs {
///             uid: true,
///             user: true,
///             ..CleanAttrs::default()
///         },
///         ..ConcatenateOptions::default()
///     },
///     host,
/// )?;
/// # Ok(())
/// # }
/// ```
// Holding the pins is the price of reading each input from one file:
// re-opening a path between its header read and its blob read could read a
// file replaced in between.
pub fn concatenate<'a, S: Into<InputSource<'a>> + Copy>(
    inputs: &[S],
    output: impl crate::output::BindOutput,
    options: &ConcatenateOptions,
    host: &crate::host::Host,
) -> Result<ConcatenateStats> {
    let host = &host.enter()?;
    let output = crate::output::bind_unissued(output, &host.invocation)?;
    host.invocation.check()?;
    let result = cat_to(inputs, &output, options, host)?;
    output.publish_with(result)
}

/// [`concatenate`] writing to a borrowed output it does not publish.
#[cfg_attr(feature = "hotpath", hotpath::measure)]
fn cat_to<'a, S: Into<InputSource<'a>> + Copy>(
    files: &[S],
    output: &crate::output::BoundOutput,
    options: &ConcatenateOptions,
    host: &crate::host::Entered<'_>,
) -> Result<ConcatenateStats> {
    options.validate()?;
    if files.is_empty() {
        return Err(Error::invalid_argument("no input files specified"));
    }
    let clean = options.clean.any();
    let repair = options.repair_repeated_info;

    // Every input is read at least twice (its header, then its blobs, and
    // between them an indexdata probe on some routes), with every header
    // read before any blob, so every input is pinned up front and holds its
    // pin for the run: one new descriptor per distinct path spelling.
    let sources: Vec<InputSource<'a>> = files.iter().map(|&file| file.into()).collect();
    let new_pins = crate::read::input::new_pins(&sources);
    // Held to the end of the run, which is when the pins close.
    let _reservation = admit_descriptors(
        new_pins,
        &format!(
            "concatenating holds a file descriptor per distinct input for the whole run: {} \
             input files ({new_pins} distinct paths to pin)",
            files.len()
        ),
        host,
    )?;
    let pins = crate::read::input::pin_sources(&sources, host)?;
    let files = pins.as_slice();

    // The indexdata requirement belongs to the paths that use indexdata: a
    // type filter skips a blob of an unselected kind on its indexdata alone,
    // and the passthrough arm copies a selected one raw. The clean pass with
    // every kind selected decodes every blob exactly once whatever its
    // indexdata, so it has no slower fallback for `--force` to make explicit.
    // Selecting every kind is no filter, and selecting none writes the same
    // whatever the indexdata says.
    if options.selects_some_kinds() {
        // Every element is still selected by its decoded kind on a forced
        // run; what is lost is skipping, and without `--clean` the raw copy.
        let reason = if clean {
            "input PBF has no blob-level indexdata. Without it, blobs cannot be skipped by \
             element type, so blobs of unselected types are decompressed too."
        } else {
            "input PBF has no blob-level indexdata. Without it, blobs cannot be skipped or \
             copied whole by element type, so every blob is decompressed and its selected \
             elements re-encoded."
        };
        for file in files {
            require_indexdata(
                file,
                options.direct_reads,
                options.allow_unindexed,
                reason,
                host,
            )?;
        }
    }

    host.invocation.marker("CAT_SCAN_START");
    let every_kind = options.type_filter == TypeFilter::all();
    let result = if clean {
        cat_filtered(files, output, options, host)
    } else if !every_kind {
        cat_type_passthrough(files, output, options, host)
    } else if repair {
        repair_passthrough(files, output, options, host)
    } else {
        cat_passthrough(files, output, options, host)
    }?;
    host.invocation.marker("CAT_SCAN_END");
    if repair {
        host.invocation
            .counter("cat_blobs_repaired", result.blobs_repaired);
    }
    host.invocation
        .counter("cat_blobs_passthrough", result.blobs_copied);
    host.invocation
        .counter("cat_blobs_rewritten", result.blobs_rewritten);
    host.invocation
        .counter("cat_blobs_reencoded", result.blobs_reencoded);
    host.invocation
        .counter("cat_blobs_payloads_opened", result.blobs_opened);
    host.invocation
        .counter("cat_elements_written", result.elements_reencoded);
    Ok(result)
}

/// Ask the host for the descriptors a cat run opens and holds: `held` (its
/// new pins, or dedupe's pass-2 sources) plus [`CAT_EXTRA_FDS`], and refuse
/// the run up front when the host allows fewer. `demand` names what is
/// held in the refusal. A conservative requirement (the fixed allowance has
/// slack). The caller holds the returned reservation until those
/// descriptors are closed; a refusal drops a short grant at once.
///
/// [`CAT_EXTRA_FDS`]: crate::tunables::CAT_EXTRA_FDS
pub(super) fn admit_descriptors(
    held: usize,
    demand: &str,
    host: &crate::host::Entered<'_>,
) -> Result<crate::process::FdReservation> {
    super::descriptors::admit(
        &super::descriptors::Demand {
            held,
            extra: crate::tunables::CAT_EXTRA_FDS,
            what: demand,
            fewer: "pass fewer files per call",
        },
        host,
    )
}

// ---------------------------------------------------------------------------
// Output header
// ---------------------------------------------------------------------------

/// Read one file's `OSMHeader` block. The header is the first frame; a file
/// that starts with anything else has none (a later one is refused by the
/// frame decoder).
fn read_header(
    input: &PinnedInput,
    direct_io: bool,
    host: &crate::host::Entered<'_>,
) -> Result<crate::HeaderBlock> {
    let file = input.path();
    let mut frames = Frames::of_file_input(
        FileReader::open_in(input, direct_io, &host.invocation)?,
        file,
        host,
    );
    match frames.next_raw()? {
        Some(frame) if frame.blob_type == BlobKind::OsmHeader => {
            decode_blob_to_headerblock(frame.blob_bytes()).map_err(|e| frames.locate(frame.id, e))
        }
        _ => Err(crate::error::new_missing_header(file)),
    }
}

/// Read every input's `OSMHeader`, one per input, in input order.
fn read_headers(
    files: &[PinnedInput],
    direct_io: bool,
    host: &crate::host::Entered<'_>,
) -> Result<Vec<crate::HeaderBlock>> {
    files
        .iter()
        .map(|f| read_header(f, direct_io, host))
        .collect()
}

/// What `cat --type` does to ways, decided before the header is written: every
/// way blob is copied whole when every input's first data blob carries
/// indexdata, otherwise blobs are encoded anew without the enrichments. The probe
/// reads the first data blob only; the path refuses a later unindexed way blob
/// that would break what the header then declared (see
/// [`Declared::broken_by_unindexed_way_blob`]).
///
/// [`Declared::broken_by_unindexed_way_blob`]: super::output_header::Declared::broken_by_unindexed_way_blob
fn type_filter_ways(
    files: &[PinnedInput],
    headers: &[crate::HeaderBlock],
    direct_io: bool,
    host: &crate::host::Entered<'_>,
) -> Result<Ways> {
    let enriched = headers.iter().any(|h| {
        h.has_locations_on_ways() || h.has_way_members_v1() || h.has_shared_node_pins_v1()
    });
    // Without a declared enrichment the variants all declare the same thing,
    // so the probe is skipped.
    if !enriched {
        return Ok(Ways::BlobsCopied);
    }
    for file in files {
        let first = crate::read::probe::probe_first_data_blob(
            file,
            direct_io,
            crate::read::probe::HeaderAdmission::Decode,
            &host.diagnostics,
            &host.invocation,
        )?;
        if !crate::read::probe::counts_as_indexed(first.as_ref()) {
            return Ok(Ways::Reencoded);
        }
    }
    Ok(Ways::BlobsCopied)
}

/// The output header of a non-dedupe cat run. Order is the inputs': one sorted
/// input stays sorted, a concatenation of several does not, however each is
/// ordered. Header fields are reconciled across every input by
/// [`output_header::build`](super::output_header::build).
fn cat_output_header(
    headers: &[crate::HeaderBlock],
    ways: Ways,
    overrides: &HeaderOverrides,
    host: &crate::host::Entered<'_>,
) -> Result<OutputHeader> {
    super::output_header::build(headers, &OutputFacts::carry(ways), overrides, host)
}

// ---------------------------------------------------------------------------
// Passthrough path: no type filter, zero decode
// ---------------------------------------------------------------------------

fn cat_passthrough(
    files: &[PinnedInput],
    output: &crate::output::BoundOutput,
    options: &ConcatenateOptions,
    host: &crate::host::Entered<'_>,
) -> Result<ConcatenateStats> {
    let direct_io = options.direct_reads;
    // Every payload is copied byte for byte, and an unindexed blob's header gets
    // indexdata and keeps the rest, its field 5 included, so it does not matter
    // which blobs have indexdata. The exception is a blob whose block the index
    // scan cannot classify: it is re-encoded, and `reencode_unclassifiable`
    // refuses to lose a declared pin or way membership, and a way without the
    // declared locations.
    let headers = read_headers(files, direct_io, host)?;
    let header = cat_output_header(&headers, Ways::BlobsCopied, &options.header, host)?;
    let declared = header.declared;

    let mut writer = crate::commands::pbf_output::writer_from_header_bytes(
        output,
        options.compression,
        &header.bytes,
        options.backend.unwrap_or(OutputBackend::Buffered),
        host,
    )?;
    let scanned = write_passthrough(files, options, declared, host, &mut writer);
    let PassthroughTally {
        blobs,
        reencoded,
        omitted,
        elements,
        opened,
    } = finish_passthrough(writer, scanned)?;
    note_reencoded(host, reencoded - omitted, omitted);
    Ok(ConcatenateStats {
        blobs_copied: blobs,
        blobs_rewritten: 0,
        blobs_reencoded: reencoded,
        elements_reencoded: elements,
        blobs_opened: opened,
        blobs_repaired: 0,
    })
}

fn write_passthrough(
    files: &[PinnedInput],
    options: &ConcatenateOptions,
    declared: Declared,
    host: &crate::host::Entered<'_>,
    writer: &mut PbfWriter<FileWriter>,
) -> Result<PassthroughTally> {
    let mut tally = PassthroughTally::default();
    #[cfg(feature = "linux-direct-io")]
    let pool = options
        .direct_reads
        .then(crate::read::direct_extents::ExtentPool::for_walk);
    for input in files {
        #[cfg(feature = "linux-direct-io")]
        if let Some(pool) = &pool {
            let source = FileReader::open_direct_extents_in_pool(
                input.into(),
                &host.invocation,
                std::sync::Arc::clone(pool),
            )?;
            let mut frames = Frames::of_input(source, input.path(), host);
            let result = walk_passthrough(
                &mut frames,
                |frames| Ok(frames.next_leased_with_envelope()?.map(CatFrame::Leased)),
                options.compression,
                declared,
                host,
                writer,
                &mut tally,
            );
            frames.src.record(&host.invocation);
            result?;
            continue;
        }
        let mut frames = Frames::of_file_input(
            FileReader::open_in(input, options.direct_reads, &host.invocation)?,
            input.path(),
            host,
        );
        walk_passthrough(
            &mut frames,
            |frames| Ok(frames.next_raw()?.map(CatFrame::Raw)),
            options.compression,
            declared,
            host,
            writer,
            &mut tally,
        )?;
    }

    Ok(tally)
}

/// Copy the indexed prefix on the walk. Once reindexing starts, the ordered
/// frame pool scans missing indexes in parallel and forwards indexed frames.
#[allow(clippy::too_many_arguments)]
fn walk_passthrough<S>(
    frames: &mut Frames<S>,
    next: impl FnMut(&mut Frames<S>) -> Result<Option<CatFrame>>,
    compression: Compression,
    declared: Declared,
    host: &crate::host::Entered<'_>,
    writer: &mut PbfWriter<FileWriter>,
    tally: &mut PassthroughTally,
) -> Result<()> {
    use crate::read::frame_pool::{Routed, walk_ordered};

    let metrics = &host.invocation.metrics().writer;
    frames.accept_partial_index();
    walk_ordered(
        frames,
        next,
        |frame| frame.claims().2,
        host,
        |frame| {
            let (is_data, indexed, _) = frame.claims();
            is_data.then(|| {
                if indexed {
                    Routed::Ready(Reindexed::Copied(frame))
                } else {
                    Routed::Work(frame)
                }
            })
        },
        CatScratch::default,
        |scratch, frame| reindex_frame(&frame, scratch, declared, compression, metrics),
        |done| tally.fold(done, writer),
    )
}

/// One frame-pool worker's scratch.
#[derive(Default)]
struct CatScratch {
    payload: Vec<u8>,
    header_buf: Vec<u8>,
}

enum CatFrame {
    Raw(crate::read::frame::RawBlobFrame),
    #[cfg(feature = "linux-direct-io")]
    Leased(crate::read::frame::LeasedFrame),
}

impl CatFrame {
    fn claims(&self) -> (bool, bool, crate::read::frame::FrameId) {
        match self {
            Self::Raw(frame) => (
                frame.blob_type == BlobKind::OsmData,
                frame.index().is_some(),
                frame.id,
            ),
            #[cfg(feature = "linux-direct-io")]
            Self::Leased(frame) => (
                frame.blob_type == BlobKind::OsmData,
                frame.index().is_some(),
                frame.id,
            ),
        }
    }

    fn write<W: std::io::Write>(self, writer: &mut PbfWriter<W>) -> Result<()> {
        match self {
            Self::Raw(frame) => writer.write_raw_owned(frame.frame_bytes),
            #[cfg(feature = "linux-direct-io")]
            Self::Leased(frame) => writer.write_raw_segments(crate::write::RawSegments {
                bytes: [frame.envelope, frame.body],
                backing_capacity: frame.backing_capacity,
            }),
        }
    }

    /// The `BlobHeader` message, without the prefix that gives its length.
    fn header(&self) -> &[u8] {
        match self {
            Self::Raw(frame) => frame.header_bytes(),
            #[cfg(feature = "linux-direct-io")]
            Self::Leased(frame) => &frame.envelope[4..],
        }
    }

    fn body(&self) -> &[u8] {
        match self {
            Self::Raw(frame) => frame.blob_bytes(),
            #[cfg(feature = "linux-direct-io")]
            Self::Leased(frame) => &frame.body,
        }
    }
}

/// What plain cat did with one data blob.
enum Reindexed {
    /// Already indexed: the frame, whole.
    Copied(CatFrame),
    /// Unindexed: its payload under a rebuilt blob header carrying indexdata.
    Reframed(Vec<u8>),
    /// Unindexed, and no single index describes its block: re-encoded into
    /// blocks framed here (none when it yielded no elements), so that the
    /// writer starts no framing pool beside the frame pool and its read-ahead.
    Rebuilt {
        frames: Vec<crate::writer::EncodedFrame>,
        elements: u64,
    },
}

/// Plain cat's counts, folded in frame order.
#[derive(Default)]
struct PassthroughTally {
    /// Copied or reframed: payload bytes passed through.
    blobs: u64,
    /// Re-encoded by the unclassifiable-block arm.
    reencoded: u64,
    /// The subset of `reencoded` that yielded no elements.
    omitted: u64,
    elements: u64,
    /// Every unindexed blob: reframed or re-encoded.
    opened: u64,
}

impl PassthroughTally {
    fn fold<W: std::io::Write>(
        &mut self,
        done: Reindexed,
        writer: &mut PbfWriter<W>,
    ) -> Result<()> {
        match done {
            Reindexed::Copied(frame) => {
                frame.write(writer)?;
                self.blobs += 1;
            }
            Reindexed::Reframed(frame) => {
                writer.write_raw_owned(frame)?;
                self.blobs += 1;
                self.opened += 1;
            }
            Reindexed::Rebuilt { frames, elements } => {
                self.omitted += u64::from(frames.is_empty());
                for frame in frames {
                    writer.write_encoded_frame(frame)?;
                }
                self.reencoded += 1;
                self.opened += 1;
                self.elements += elements;
            }
        }
        Ok(())
    }
}

/// Plain cat's work on one unindexed data blob: it is decompressed into
/// the scratch, scanned, and reframed with the indexdata and tagdata the scan
/// built and every other field of its header, or re-encoded when no single index describes its block. Errors are
/// unlocated; the caller places them at the frame.
fn reindex_frame(
    frame: &CatFrame,
    scratch: &mut CatScratch,
    declared: Declared,
    compression: Compression,
    metrics: &crate::write::metrics::WriterMetrics,
) -> Result<Reindexed> {
    let blob_bytes = frame.body();
    // Scanned where it lies when raw; owned only for a re-encode.
    let decoded = decompress_blob_raw(blob_bytes, &mut scratch.payload)?;
    let (index, tagdata) = scan_block_ids_and_tags(decoded.as_bytes())?;
    let Some(index) = index else {
        // No single index describes the block (no elements, a multi-field
        // group, kinds mixed across groups). Copying it would leave the
        // output unindexed, and the indexing recipe this command is would
        // loop: re-encode it into single-kind indexed blocks instead.
        let (blocks, elements) =
            reencode_unclassifiable(decoded.into_vec(), declared, compression)?;
        let limits = crate::commands::split::Limits::new(compression);
        let frames = crate::commands::split::frame_fitted(blocks, &limits, metrics)?;
        return Ok(Reindexed::Rebuilt { frames, elements });
    };
    let tagdata_bytes = tagdata
        .as_ref()
        .and_then(crate::blob_meta::TagIndex::serialize);
    // The body is needed for inflation. On Germany raw, building the new
    // frame, including the extra body copy, was about 1.2% of the time spent
    // inflating, scanning and reframing on the frame pool.
    // See reference/performance/cat.md.
    let (reframed, _) = reindex::reframe_preserving(
        frame.header(),
        blob_bytes,
        &index.serialize(),
        tagdata_bytes.as_deref(),
        &mut scratch.header_buf,
        metrics,
    )?;
    scratch.payload.clear();
    Ok(Reindexed::Reframed(reframed))
}

/// The passthrough path of `repair_repeated_info`: [`cat_passthrough`]'s output for
/// every blob it accepts, with every data blob decoded and validated on a
/// frame pool first, and a refused blob repaired where `repair.rs` can (its
/// module doc gives the rules). A route of its own, chosen at dispatch, so
/// plain `cat` keeps its zero-decode copy of indexed blobs on the walk.
fn repair_passthrough(
    files: &[PinnedInput],
    output: &crate::output::BoundOutput,
    options: &ConcatenateOptions,
    host: &crate::host::Entered<'_>,
) -> Result<ConcatenateStats> {
    let direct_io = options.direct_reads;
    let headers = read_headers(files, direct_io, host)?;
    let header = cat_output_header(&headers, Ways::BlobsCopied, &options.header, host)?;
    let declared = header.declared;
    let mut writer = crate::commands::pbf_output::writer_from_header_bytes(
        output,
        options.compression,
        &header.bytes,
        options.backend.unwrap_or(OutputBackend::Buffered),
        host,
    )?;
    let compression = options.compression;
    // Every data blob is opened to validate it, so the opened count is the
    // sum of the three fates.
    let mut copied: u64 = 0;
    let mut rewritten: u64 = 0;
    let mut rebuilt: u64 = 0;
    let mut omitted: u64 = 0;
    let mut elements_rebuilt: u64 = 0;
    let mut tally = repair::RepairTally::default();
    for input in files {
        let mut frames = Frames::of_file_input(
            FileReader::open_in(input, direct_io, &host.invocation)?,
            input.path(),
            host,
        );
        // As plain cat: the remedy for a partially indexed file.
        frames.accept_partial_index();
        crate::read::frame_pool::map_frames_ordered(
            &mut frames,
            host,
            |frame| matches!(frame.blob_type, BlobKind::OsmData).then_some(frame),
            repair::RepairScratch::default,
            |scratch, frame| {
                repair::repair_frame(frame, scratch, declared, compression, &host.invocation)
            },
            |repaired: repair::Repaired| {
                for frame in repaired.frames {
                    writer.write_raw_owned(frame)?;
                }
                match repaired.outcome {
                    repair::Outcome::Copied => copied += 1,
                    repair::Outcome::Rewritten => rewritten += 1,
                    repair::Outcome::Rebuilt { blocks, elements } => {
                        rebuilt += 1;
                        omitted += u64::from(blocks == 0);
                        elements_rebuilt += elements;
                    }
                }
                if let Some(merged) = repaired.merged {
                    tally.add(merged);
                }
                Ok(())
            },
        )?;
    }
    writer.flush()?;
    note_reencoded(host, rebuilt - omitted, omitted);
    tally.note(host);
    Ok(ConcatenateStats {
        blobs_copied: copied,
        blobs_rewritten: rewritten,
        blobs_reencoded: rebuilt,
        elements_reencoded: elements_rebuilt,
        blobs_opened: copied + rewritten + rebuilt,
        blobs_repaired: tally.blobs,
    })
}

/// Announce the blobs plain cat did not copy byte for byte: the summary
/// counts them as re-encoded, which alone does not say their content was
/// normalised (rebuilt) or dropped (omitted). The note states the rules
/// that applied, not that each one changed a value in the run's input.
fn note_reencoded(host: &crate::host::Entered<'_>, rebuilt: u64, omitted: u64) {
    if rebuilt > 0 {
        let omitted_clause = if omitted == 0 {
            String::new()
        } else {
            format!(
                "; {omitted} more such blobs yielded no elements and were omitted, with \
                 any unknown fields they carried"
            )
        };
        crate::host::diag!(
            host.diagnostics,
            Note,
            "cat.reencoded_unclassifiable",
            "{rebuilt} blobs held blocks no single index describes and were rebuilt into \
             single-kind blocks by the full re-encode rules: coordinates truncated toward \
             zero to decimicrodegrees, timestamps rounded down to whole seconds, metadata \
             re-encoded by the usual rebuild rules, unknown fields \
             discarded{omitted_clause}"
        );
    } else if omitted > 0 {
        crate::host::diag!(
            host.diagnostics,
            Note,
            "cat.reencoded_unclassifiable",
            "{omitted} blobs held blocks no single index describes, yielded no elements \
             and were omitted, with any unknown fields they carried"
        );
    }
}

/// Re-encode a block the index scan cannot classify into single-kind blocks,
/// each carrying its own index and tagdata. Returns the blocks in output
/// order and the number of elements they hold.
///
/// Elements are re-emitted in decoder order (groups in order; within a group
/// dense nodes, nodes, ways, relations - protobuf gives the interleaving of
/// distinct fields in one message no meaning). A new block starts at every
/// change of kind and at the builder's element cap; a block with no elements
/// yields nothing. Adjacent groups of one kind share a block, whatever the
/// metadata of their nodes: the builder gives each `DenseInfo` column set
/// its own group and keeps plain nodes in plain groups, so a node without
/// metadata never takes a zeroed slot beside nodes that carry it. A block
/// the writer would refuse as too large is cut afterwards (`fit_blocks`).
///
/// Content follows the metadata conversions every re-encoding command
/// shares (`element_metadata` and `dense_node_metadata` in `owned.rs`, the
/// builder's node routes), as `cat --clean` and the decoded path of
/// `cat --type` apply them, except that this rebuild keeps inline way
/// locations, which those re-encodes drop. Kept: ids, the decoded
/// decimicrodegree coordinates of nodes and of inline way locations, tags,
/// refs, members and roles, element order as above, and each metadata field
/// as a claim exactly when the input claimed it (DEVIATIONS.md
/// "Re-encoding: absent metadata fields stay absent"). Normalised or lost
/// (`cat_passthrough` announces them in one note):
///
/// - Nodes are written on the default granularity with zero offsets. The
///   decoder truncates each coordinate toward zero to decimicrodegrees
///   before the builder sees it, so a finer granularity or a non-zero
///   offset can move a value, even at the default granularity.
/// - A dense input node stays dense with its group's columns. A plain one
///   goes dense with complete versioned metadata (absent `visible` becoming
///   the explicit default), or with a partial field set where the slot
///   claims what its plain `Info` would and the run is smaller dense;
///   otherwise it stays plain. A dense slot's `-1` version or changeset is
///   written as 0, which claims the same.
/// - Timestamps are rounded down to whole seconds, whatever the input's
///   date granularity; a versionless dense node whose timestamp rounds to
///   0 is written plain so the claim survives.
/// - Unknown fields of the block, its groups and its elements are dropped,
///   and so are pins the header does not declare (below). A block that
///   yields no elements writes nothing at all, so whatever unknown fields it
///   carried are gone with it.
///
/// Nothing else is invented or dropped:
///
/// - Relation roles and the user of re-encoded metadata are resolved through
///   the fallible accessors, so a bad string index is refused rather than
///   read as an empty string. Tags need no check here: their string indices
///   were validated when the block was constructed.
/// - Inline way locations (`LocationsOnWays`) are carried whenever a way has
///   them; the decoder has already checked they match its refs one for one. A
///   way with refs and none is refused if the output declares
///   `LocationsOnWays`, as by `sort` and the filters. Written as it is, it would come out in an indexed blob, which
///   the next command copies unseen.
/// - The builder cannot write field 20, so a way carrying pins under a
///   declared `SharedNodePins-v1` is refused, as is any way under a declared
///   `WayMembers-v1`, whose bits belong to the ways of the one blob they came
///   with. Pins the header does not declare are dropped.
///
/// The cold arm owns everything it uses: the caller hands over its
/// decompression buffer, which becomes the block (no copy of the payload),
/// and the builder and the scratch vectors live here. The caller's next blob
/// decompresses into a fresh buffer, which costs no more allocations than
/// the copy did and saves the copy itself.
///
/// These blocks are not refused: an empty block loses nothing of OSM
/// content, kinds changing across groups is legal per the PBF spec and older
/// producers wrote it, libosmium reads even multi-field groups, and this
/// command is the indexing recipe every indexdata refusal points at, so a
/// refusal here loops the advice. Refusing only when the re-encode would
/// change a value was also rejected: plain `cat` would then disagree with
/// `--clean`, which re-encodes every block, and with `--type` on the blobs it
/// decodes, both of which apply the normalisation above.
///
/// A split that keeps more is possible without the builder, and is worth
/// building only if a producer writing these shapes turns up and the
/// normalisation matters to someone. Copy the block's string table,
/// granularity, offsets and date granularity verbatim into each output
/// block, and regroup the raw element messages by kind, splitting at each
/// change of kind and at the element cap; each piece is then scanned and
/// indexed as the ordinary reindex arm does. String-table bytes and plain
/// node, way and relation messages would pass through byte for byte. Dense
/// nodes keep their recognised content but not their bytes: a dense group
/// split by a cap or a kind change must have its packed delta arrays
/// re-delta-encoded. It still would not be lossless: unknown fields of the
/// block and of its groups have no home once groups are regrouped, so it
/// needs a policy for them. Its costs: a protobuf-level regrouper the crate
/// does not have (the builder works from decoded elements), the dense
/// re-delta encoder, and the whole string table carried into every piece
/// (wasted bytes unless pruned, which is a re-encode of its own).
#[cold]
#[inline(never)]
#[allow(clippy::too_many_lines)]
fn reencode_unclassifiable(
    payload: Vec<u8>,
    declared: Declared,
    compression: crate::write::compression::Compression,
) -> crate::Result<(Vec<OwnedBlock>, u64)> {
    let block = PrimitiveBlock::from_vec(payload)?;
    let mut bb = BlockBuilder::new();
    let mut output: Vec<OwnedBlock> = Vec::new();
    let mut refs_buf: Vec<i64> = Vec::new();
    let mut locations_buf: Vec<(i32, i32)> = Vec::new();
    let mut members_buf: Vec<MemberData<'_>> = Vec::new();
    let mut count: u64 = 0;

    for element in block.elements() {
        match &element {
            Element::DenseNode(dn) => {
                let meta = dense_node_metadata(dn)?;
                ensure_node_capacity_local(&mut bb, &mut output)?;
                bb.add_node_dense(
                    dn.id(),
                    dn.decimicro_lat()?,
                    dn.decimicro_lon()?,
                    dn.tags(),
                    meta.as_ref(),
                );
            }
            Element::Node(n) => {
                let meta = element_metadata(ElementKind::Node, n.id(), &n.info())?;
                ensure_node_capacity_local(&mut bb, &mut output)?;
                bb.add_node_partial(
                    n.id(),
                    n.decimicro_lat()?,
                    n.decimicro_lon()?,
                    n.tags(),
                    meta.as_ref(),
                );
            }
            Element::Way(w) => {
                let lost = if declared.way_members {
                    Some(crate::HeaderBlock::WAY_MEMBERS_V1)
                } else if declared.shared_node_pins && w.shared_node_pins().is_some() {
                    Some(crate::HeaderBlock::SHARED_NODE_PINS_V1)
                } else {
                    None
                };
                if let Some(feature) = lost {
                    return Err(crate::error::new_not_indexable(format_args!(
                        "and re-encoding way {} from it into a single-kind block would drop \
                         its {feature} after the output header already declared them",
                        w.id(),
                    )));
                }
                let meta = element_metadata(ElementKind::Way, w.id(), &w.info())?;
                ensure_way_capacity_local(&mut bb, &mut output)?;
                refs_buf.clear();
                refs_buf.extend(w.refs());
                if declared.locations_on_ways {
                    declared_way_locations(w, refs_buf.len(), &mut locations_buf)?;
                } else {
                    way_locations(w, &mut locations_buf)?;
                }
                if locations_buf.is_empty() {
                    bb.add_way_partial(w.id(), w.tags(), &refs_buf, meta.as_ref());
                } else {
                    bb.add_way_with_locations_partial(
                        w.id(),
                        w.tags(),
                        &refs_buf,
                        &locations_buf,
                        meta.as_ref(),
                    );
                }
            }
            Element::Relation(r) => {
                let meta = element_metadata(ElementKind::Relation, r.id(), &r.info())?;
                ensure_relation_capacity_local(&mut bb, &mut output)?;
                r.members_into(&mut members_buf)?;
                bb.add_relation_partial(r.id(), r.tags(), &members_buf, meta.as_ref());
            }
        }
        count += 1;
    }
    flush_local(&mut bb, &mut output)?;
    // A rebuilt block the writer would refuse as too large is cut between
    // elements (`commands/split.rs`); one no plan fits is refused there, and
    // the caller locates it at the input blob.
    super::split::fit_blocks(&mut output, &super::split::Limits::new(compression))?;
    Ok((output, count))
}

// ---------------------------------------------------------------------------
// Type-filtered passthrough: raw frame copy for matching blob types
// ---------------------------------------------------------------------------

/// Type-filtered cat via raw frame passthrough. Matching blobs (by indexdata
/// ElementKind) are written as-is - zero decompression, zero re-encoding.
/// Non-matching blobs are skipped. Blobs without indexdata fall back to full
/// decode + re-encode.
#[cfg_attr(feature = "hotpath", hotpath::measure)]
fn cat_type_passthrough(
    files: &[PinnedInput],
    output: &crate::output::BoundOutput,
    options: &ConcatenateOptions,
    host: &crate::host::Entered<'_>,
) -> Result<ConcatenateStats> {
    let direct_io = options.direct_reads;

    // Matching indexed blobs are copied whole; an unindexed blob is decoded
    // and re-encoded without way enrichment.
    let headers = read_headers(files, direct_io, host)?;
    let ways = type_filter_ways(files, &headers, direct_io, host)?;
    let header = cat_output_header(&headers, ways, &options.header, host)?;
    let declared = header.declared;

    let mut writer = crate::commands::pbf_output::writer_from_header_bytes(
        output,
        options.compression,
        &header.bytes,
        options.backend.unwrap_or(OutputBackend::Buffered),
        host,
    )?;
    let scanned = write_type_passthrough(files, options, declared, host, &mut writer);
    finish_passthrough(writer, scanned)
}

fn write_type_passthrough(
    files: &[PinnedInput],
    options: &ConcatenateOptions,
    declared: Declared,
    host: &crate::host::Entered<'_>,
    writer: &mut PbfWriter<FileWriter>,
) -> Result<ConcatenateStats> {
    let tf = options.type_filter;
    let blob_filter = BlobFilter::new(tf.nodes, tf.ways, tf.relations);
    let mut blobs_passthrough: u64 = 0;
    let mut blobs_decoded: u64 = 0;
    let mut elements_written: u64 = 0;

    let clean = CleanAttrs::default(); // no-op clean
    let limits = super::split::Limits::new(writer.compression());

    // Hoisted outside per-blob loop: reused across iterations.
    let mut decompress_buf: Vec<u8> = Vec::new();
    let mut bb = BlockBuilder::new();
    let mut output_blocks: Vec<OwnedBlock> = Vec::new();
    let mut parse = crate::read::parse_scratch::ParseScratch::default();
    let mut refs_buf: Vec<i64> = Vec::new();

    // What the walk will read of a data frame, from its header: an indexed
    // frame the type filter keeps, and every unindexed one. Speculative
    // helpers prefetch exactly those bodies (`read::positional`).
    let reads = |header: &crate::blob::WireBlobHeader| {
        header
            .index()
            .is_none_or(|idx| blob_filter.wants_index(&idx))
    };
    for input in files {
        let mut raw = RawInput::open(input, options.direct_reads, host)?;
        let seed = raw.frames.src.speculation_seed();
        crate::read::positional::with_speculation(
            seed,
            Some(&reads),
            &host.invocation,
            || -> Result<()> {
                while let Some(frame) = raw.next_header()? {
                    if !matches!(frame.header.blob_type, BlobKind::OsmData) {
                        raw.frames.skip_payload()?;
                        continue;
                    }
                    if let Some(idx) = frame.header.index() {
                        if blob_filter.wants_index(&idx) {
                            writer.write_raw_owned(raw.read_frame(&frame)?)?;
                            blobs_passthrough += 1;
                        } else {
                            // Indexed passthrough has always treated the Blob
                            // body as opaque, even when the type filter drops
                            // the frame; in the positional mode it is not read.
                            raw.frames.skip_payload()?;
                        }
                        continue;
                    }

                    let mut blob_bytes = Vec::new();
                    raw.frames.read_payload(&mut blob_bytes)?;
                    decompress_buf.clear();
                    let locate = |e: Error| raw.frames.locate(frame.id, e);
                    decompress_blob_raw_into(&blob_bytes, &mut decompress_buf).map_err(locate)?;
                    // Give the block the decompressed Vec directly, without
                    // copying it.
                    let block = parse
                        .block(std::mem::take(&mut decompress_buf), None, None)
                        .map_err(locate)?;
                    output_blocks.clear();
                    let count = process_block(
                        &block,
                        &mut bb,
                        &mut output_blocks,
                        &tf,
                        &clean,
                        &mut refs_buf,
                    )
                    .map_err(locate)?;
                    flush_local(&mut bb, &mut output_blocks).map_err(locate)?;
                    if declared.way_enrichment()
                        && output_blocks
                            .iter()
                            .any(|b| b.index.kind == ElementKind::Way)
                    {
                        return Err(locate(declared.broken_by_unindexed_way_blob()));
                    }
                    super::split::fit_blocks(&mut output_blocks, &limits).map_err(locate)?;
                    for block in output_blocks.drain(..) {
                        writer.write_primitive_block_owned(block)?;
                    }
                    blobs_decoded += 1;
                    elements_written += count;
                }
                Ok(())
            },
        )?;
    }

    // Only an unindexed blob is opened, and every one is re-encoded.
    Ok(ConcatenateStats {
        blobs_copied: blobs_passthrough,
        blobs_rewritten: 0,
        blobs_reencoded: blobs_decoded,
        elements_reencoded: elements_written,
        blobs_opened: blobs_decoded,
        blobs_repaired: 0,
    })
}

// ---------------------------------------------------------------------------
// Filtered path: parallel decode + rebuild
// ---------------------------------------------------------------------------

/// Process a single `PrimitiveBlock` through the type filter, writing matching
/// elements into the thread-local `BlockBuilder` and flushing complete blocks
/// into `output`. Returns the number of elements written.
///
/// Called from rayon worker threads via `map_init`.
fn process_block(
    block: &crate::PrimitiveBlock,
    bb: &mut BlockBuilder,
    output: &mut impl crate::commands::pbf_output::BlockSink,
    tf: &TypeFilter,
    clean: &CleanAttrs,
    refs_buf: &mut Vec<i64>,
) -> crate::Result<u64> {
    // Elements are kept by their actual kind against the selection, never by
    // the blob's indexdata kind. What indexdata decides is upstream: whether
    // the blob was scheduled at all (a blob labelled with an unselected kind
    // is skipped whole, see reference/indexdata-trust.md).
    let (filter_node, filter_way, filter_relation) = (tf.nodes, tf.ways, tf.relations);
    let mut count: u64 = 0;
    let mut members_buf: Vec<MemberData<'_>> = Vec::new();

    for element in block.elements() {
        match &element {
            Element::DenseNode(dn) if filter_node => {
                ensure_node_capacity_local(bb, output)?;
                let meta = clean_metadata(dense_meta(dn, clean)?, clean);
                bb.add_node_dense(
                    dn.id(),
                    dn.decimicro_lat()?,
                    dn.decimicro_lon()?,
                    dn.tags(),
                    meta.as_ref(),
                );
                count += 1;
            }
            Element::Node(n) if filter_node => {
                ensure_node_capacity_local(bb, output)?;
                let meta = clean_partial_metadata(
                    element_meta(clean, ElementKind::Node, n.id(), &n.info())?,
                    clean,
                );
                bb.add_node_partial(
                    n.id(),
                    n.decimicro_lat()?,
                    n.decimicro_lon()?,
                    n.tags(),
                    meta.as_ref(),
                );
                count += 1;
            }
            Element::Way(w) if filter_way => {
                ensure_way_capacity_local(bb, output)?;
                // On bygg, decoding and repacking refs together accounted
                // for about 2% of Germany cat clean wall at the observed
                // worker rate. Keep the semantic path for this slice.
                // See reference/performance/write-pipeline.md.
                refs_buf.clear();
                refs_buf.extend(w.refs());
                let meta = clean_partial_metadata(
                    element_meta(clean, ElementKind::Way, w.id(), &w.info())?,
                    clean,
                );
                // cat is the recovery command for PBFs other commands refuse.
                // The clean path drops the LocationsOnWays declaration for the
                // output so it can write ways with refs but no coordinates.
                bb.add_way_partial(w.id(), w.tags(), refs_buf, meta.as_ref());
                count += 1;
            }
            Element::Relation(r) if filter_relation => {
                ensure_relation_capacity_local(bb, output)?;
                r.members_into(&mut members_buf)?;
                let meta = clean_partial_metadata(
                    element_meta(clean, ElementKind::Relation, r.id(), &r.info())?,
                    clean,
                );
                bb.add_relation_partial(r.id(), r.tags(), &members_buf, meta.as_ref());
                count += 1;
            }
            _ => {}
        }
    }

    Ok(count)
}

/// Resolve metadata for re-encoding. Under `--clean user` the user is dropped
/// afterwards, so it is not resolved at all, and under `--clean timestamp`
/// the timestamp is not converted: `cat` is the recovery command and a file
/// with an out-of-range user string index, or a timestamp whose scaling
/// overflows, must be rescuable with it. Every other re-encoding path
/// refuses both; roles have no `--clean` and stay refused.
fn element_meta<'a>(
    clean: &CleanAttrs,
    kind: ElementKind,
    id: i64,
    info: &crate::Info<'a>,
) -> crate::Result<Option<crate::block_builder::PartialMetadata<'a>>> {
    crate::owned::element_metadata_for_cat(kind, id, info, clean.user, clean.timestamp)
}

/// Dense-node counterpart of [`element_meta`].
fn dense_meta<'a>(
    dn: &'a crate::DenseNode<'a>,
    clean: &CleanAttrs,
) -> crate::Result<Option<crate::block_builder::DenseMetadata<'a>>> {
    crate::owned::dense_node_metadata_for_cat(dn, clean.user, clean.timestamp)
}

/// Cat with full decode + re-encode, the `--clean` path (with or without a
/// type filter).
///
/// One pass per input: a header walk schedules every data blob, minus those
/// whose indexdata claims an unselected kind. When every kind is selected,
/// workers start during the walk. Each scheduled blob is decoded once.
/// The worker keeps the selected elements by their actual kind,
/// rebuilds them through a worker-local `BlockBuilder` (a new block at each
/// change of kind and at the element cap) and frames the output blobs; the
/// ordered merge writes them in schedule order.
///
/// A blob without indexdata needs nothing else: it is scheduled and decoded
/// like any other, so a partially indexed input gives the output its wholly
/// indexed form would (`reference/indexdata-trust.md`, "Missing and partial
/// indexdata"), and with every kind selected a wholly unindexed input costs
/// what an indexed one does.
///
/// **Output order** is input order: the emitted elements are a subsequence of
/// the decoded input sequence, so an honestly sorted input stays sorted, and an
/// unsorted one is not regrouped by kind. (An earlier shape ran one phase per
/// kind, which regrouped unsorted input by kind and had to decode every
/// unindexed blob once per phase, since nothing said which kinds it held.)
///
/// Replaces an earlier `into_blocks_pipelined` + `for_each_primitive_block_batch_budgeted`
/// shape that hit the cross-thread `PrimitiveBlock` retention pattern of the
/// pipelined reader at the time (~25 GB at planet scale; OOM at 28.9 GB peak
/// measured 2026-04-26 overnight): blocks were allocated on its decode pool
/// and dropped on the consumer thread, so glibc kept the freed pages on the
/// decode threads' arenas, and batching only narrowed that window without
/// closing it. The classify pool confines each blob's allocation and
/// drop to a single worker thread. The pipelined reader has since moved its
/// string-table entries inline into the pooled decompression buffer (see its
/// "Memory: decoded-block working set" doc in `crates/lib/src/read/pipeline.rs`), so
/// this history no longer describes a live hazard there.
fn cat_filtered(
    files: &[PinnedInput],
    output: &crate::output::BoundOutput,
    options: &ConcatenateOptions,
    host: &crate::host::Entered<'_>,
) -> Result<ConcatenateStats> {
    let (tf, clean) = (options.type_filter, &options.clean);
    let (compression, direct_io) = (options.compression, options.direct_reads);

    // -----------------------------------------------------------------------
    // Output header: reconciled across every input; every way re-encoded.
    // -----------------------------------------------------------------------
    let headers = read_headers(files, direct_io, host)?;
    let header = cat_output_header(&headers, Ways::Reencoded, &options.header, host)?;
    let mut writer = crate::commands::pbf_output::writer_from_header_bytes(
        output,
        compression,
        &header.bytes,
        options.backend.unwrap_or(OutputBackend::Buffered),
        host,
    )?;

    let mut blobs_decoded: u64 = 0;
    let mut elements: u64 = 0;
    let mut tally = repair::RepairTally::default();

    // Indexdata prunes only when a kind is unselected; with every kind
    // selected there is nothing to filter and no note to give.
    let kind_filter = (tf.count() < 3).then(|| BlobFilter::new(tf.nodes, tf.ways, tf.relations));

    for file in files {
        let (b, e) = run_filtered_pass(
            file,
            kind_filter.as_ref(),
            tf,
            clean,
            compression,
            &mut writer,
            options.repair_repeated_info.then_some(&mut tally),
            host,
        )?;
        blobs_decoded += b;
        elements += e;
    }

    writer.flush()?;
    tally.note(host);

    // Every scheduled blob is opened once and re-encoded, repaired or not.
    Ok(ConcatenateStats {
        blobs_copied: 0,
        blobs_rewritten: 0,
        blobs_reencoded: blobs_decoded,
        elements_reencoded: elements,
        blobs_opened: blobs_decoded,
        blobs_repaired: tally.blobs,
    })
}

/// Decode, filter, clean and frame every scheduled blob of one input, and
/// write the framed blobs in schedule order. Returns the number of input
/// blobs decoded and of elements written.
///
/// The ordered pool is what bounds memory here. Worker output is large
/// (~1.6 MB framed per planet node blob, tens of thousands of node blobs), and
/// ordering alone would not cap it: one slow blob at the head lets workers
/// race ahead while their results wait for it. The pool admits schedule
/// position `k` only once `k` is within the window of the earliest unwritten
/// position, so at most a window of results is alive between decode and the
/// end of its write, whatever the input size. Each result holds one
/// input blob's rebuilt output; a block that switches kind often frames into
/// several smaller blobs, still bounded by that one block.
#[allow(clippy::too_many_arguments)]
fn run_filtered_pass(
    file: &PinnedInput,
    kind_filter: Option<&BlobFilter>,
    tf: TypeFilter,
    clean: &CleanAttrs,
    compression: Compression,
    writer: &mut PbfWriter<crate::file_writer::FileWriter>,
    mut repair: Option<&mut repair::RepairTally>,
    host: &crate::host::Entered<'_>,
) -> Result<(u64, u64)> {
    // Cat accepts partial indexdata. A blob without a claim is decoded even
    // with a kind filter, so it can be written under fresh indexdata. The
    // workers start before the first selected blob is asked for, and the
    // header walk runs with helpers from that demand on.
    host.invocation.marker("CAT_FILTERED_START");
    let mut blobs_decoded: u64 = 0;
    let mut total_elements: u64 = 0;
    let mut phase = KindPhase::default();

    // Each worker keeps one BlockBuilder and its refs scratch across blobs
    // (built on the worker's own thread, so the builder need not be Send),
    // and frames every block as it fills, straight from the builder's
    // buffer: no builder is preallocated per blob and no encode buffer
    // changes hands. A failed blob ends the pool, located with its input and
    // ordinal.
    //
    // On the streamed pool a finished worker never blocks, so the window is
    // also how many finished results can wait for a busy writer; at 64 it is
    // about workers plus the counted pool's result channel at width 30
    // (`ordered_pool::single_terminal_window`). The consumer only writes raw
    // frames and, on the counted pool this pass ran on before, waited on the
    // workers most of the run (planet on bygg, 30 workers: no window or send
    // wait, consumer idle for 89 % of the wall; `reference/performance/cat.md`,
    // "cat --clean's peak against the README row"). That evidence predates
    // the streamed pool; no planet peak has been read since.
    let window = std::num::NonZeroUsize::new(crate::tunables::POOL_REORDER_CAPACITY_WIDE);
    let worker_init = || {
        (
            crate::commands::framed_blocks::WorkerBuilder::new(BlockBuilder::new()),
            Vec::<i64>::new(),
        )
    };
    let repairing = repair.is_some();
    let work = |buffer: crate::read::block::BlockBuffer<'_>,
                (worker, refs_buf): &mut (
        crate::commands::framed_blocks::WorkerBuilder,
        Vec<i64>,
    )| {
        let (block, merged) = if repairing {
            buffer.block_rescuing(repair::rescue, repair::MERGED_CONTEXT)?
        } else {
            (buffer.block()?, None)
        };
        let bb = worker.task()?;
        let mut output = crate::commands::framed_blocks::FramedBlocks::new(
            compression,
            &host.invocation.metrics().writer,
        )
        .cutting();
        let count = process_block(&block, bb, &mut output, &tf, clean, refs_buf)?;
        flush_local(bb, &mut output)?;
        crate::retention::release_scratch(refs_buf);
        Ok((output.frames, count, merged))
    };
    // Called in schedule order. The writer stages frames until the whole
    // command succeeds, so a later framing refusal cannot publish them.
    let mut write_blob = |(framed, count, merged)| -> Result<()> {
        blobs_decoded += 1;
        for (kind, blob) in framed {
            phase.enter(kind, &host.invocation);
            writer.write_raw_owned(blob)?;
        }
        total_elements += count;
        if let Some((tally, merged)) = repair.as_deref_mut().zip(merged) {
            tally.add(merged);
        }
        Ok(())
    };
    let pass = classify::stream_project_phase_ordered(
        file.into(),
        classify::StreamFilter {
            blob: kind_filter,
            ..classify::StreamFilter::ALL
        },
        StreamIndex::AcceptPartial,
        None,
        window,
        worker_init,
        work,
        |_, _, result| write_blob(result),
        host,
    );
    phase.close(&host.invocation);
    host.invocation.marker("CAT_FILTERED_END");
    pass?;

    Ok((blobs_decoded, total_elements))
}

/// The sidecar kind phase of one `--clean` pass: `CAT_NODES_*`,
/// `CAT_WAYS_*` and `CAT_RELATIONS_*`, the names the earlier one-phase-per-kind
/// shape emitted (the recorded planet baseline's phases), now driven by the
/// output.
///
/// A phase opens when the first blob of its kind is about to be written, and
/// closes when a blob of a greater kind (node < way < relation) is, or when
/// the pass ends. They are write-side kind transitions, not execution
/// barriers: the pool decodes up to its admission window of tasks ahead of
/// the write, so work on the next kind overlaps the phase before it, and the
/// wait for the first next-kind result is charged to the phase before. A
/// per-phase comparison against the per-kind shape is therefore approximate,
/// with no time bound the code enforces; the wall and the enclosing
/// `CAT_FILTERED_*` pair are the exact figures.
///
/// A blob of an equal or lower kind changes nothing, so an unsorted input
/// cannot flood the marker stream: each phase is named by the greatest kind
/// written so far, at most three pairs per input. Work that writes nothing (an
/// unselected kind's unindexed blobs) opens no phase, so a pass that writes
/// nothing has the `CAT_FILTERED_*` pair alone.
#[derive(Default)]
struct KindPhase(Option<ElementKind>);

impl KindPhase {
    fn enter(&mut self, kind: ElementKind, invocation: &crate::host::Recorder) {
        if self.0.is_some_and(|open| kind <= open) {
            return;
        }
        self.close(invocation);
        invocation.marker(Self::marker(kind, true));
        self.0 = Some(kind);
    }

    fn close(&mut self, invocation: &crate::host::Recorder) {
        if let Some(open) = self.0.take() {
            invocation.marker(Self::marker(open, false));
        }
    }

    fn marker(kind: ElementKind, start: bool) -> &'static str {
        match (kind, start) {
            (ElementKind::Node, true) => "CAT_NODES_START",
            (ElementKind::Node, false) => "CAT_NODES_END",
            (ElementKind::Way, true) => "CAT_WAYS_START",
            (ElementKind::Way, false) => "CAT_WAYS_END",
            (ElementKind::Relation, true) => "CAT_RELATIONS_START",
            (ElementKind::Relation, false) => "CAT_RELATIONS_END",
        }
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use std::path::Path;

    use super::*;
    use crate::host::{Diagnostics, Host};
    use crate::output::{Output, Overwrite};
    use crate::write::HeaderBuilder;

    const WAYS: TypeFilter = TypeFilter {
        nodes: false,
        ways: true,
        relations: false,
    };

    fn header_frame() -> Vec<u8> {
        let mut writer = PbfWriter::new(Vec::new(), Compression::None);
        writer
            .write_header(&HeaderBuilder::new().build().unwrap())
            .unwrap();
        writer.into_inner().unwrap()
    }

    fn data_frame(kind: ElementKind, id: i64) -> Vec<u8> {
        let mut block = BlockBuilder::new();
        let tags = std::iter::empty::<(&str, &str)>();
        match kind {
            ElementKind::Node => block.add_node(id, 0, 0, tags, None),
            ElementKind::Way => block.add_way(id, tags, &[1], None),
            ElementKind::Relation => block.add_relation(id, tags, &[], None),
        }
        let mut writer = PbfWriter::new(Vec::new(), Compression::None);
        writer
            .write_primitive_block(block.take().unwrap().unwrap())
            .unwrap();
        writer.into_inner().unwrap()
    }

    fn write_input(path: &Path, data: &[Vec<u8>]) {
        let mut bytes = header_frame();
        for frame in data {
            bytes.extend_from_slice(frame);
        }
        std::fs::write(path, bytes).unwrap();
    }

    /// The previous path read each frame whole before deciding whether to
    /// write it. These fixtures only contain data with readable indexdata.
    fn buffered_reference(path: &Path, filter: Option<TypeFilter>) -> Result<Vec<u8>> {
        let owner = Host::for_tests();
        let host = owner.entered();
        let pin = PinnedInput::pin(path, &host)?;
        let header = cat_output_header(
            &[read_header(&pin, false, &host)?],
            Ways::BlobsCopied,
            &HeaderOverrides::default(),
            &host,
        )?;
        let mut writer = PbfWriter::new(Vec::new(), Compression::None);
        let framed = writer.write_header(&header.bytes);
        let inner = writer.into_inner();
        let mut bytes = framed.and(inner)?;
        let mut frames = Frames::of_file_input(
            FileReader::open_in(&pin, false, &host.invocation)?,
            path,
            &host,
        );
        frames.accept_partial_index();
        let filter = filter.map(|tf| BlobFilter::new(tf.nodes, tf.ways, tf.relations));
        while let Some(frame) = frames.next_raw()? {
            if matches!(frame.blob_type, BlobKind::OsmData)
                && filter
                    .as_ref()
                    .is_none_or(|filter| frame.index().is_some_and(|idx| filter.wants_index(&idx)))
            {
                bytes.extend_from_slice(&frame.frame_bytes);
            }
        }
        Ok(bytes)
    }

    fn run_cat(
        input: &Path,
        dest: &Path,
        filter: Option<TypeFilter>,
        backend: OutputBackend,
        host: &Host,
    ) -> Result<ConcatenateStats> {
        concatenate(
            &[input],
            Output::new(dest, Overwrite::Refuse, &Diagnostics::discard())?,
            &ConcatenateOptions {
                type_filter: filter.unwrap_or_else(TypeFilter::all),
                compression: Compression::None,
                backend: Some(backend),
                ..ConcatenateOptions::default()
            },
            host,
        )
    }

    #[test]
    fn indexed_cat_matches_buffered_reference() {
        let scratch = pbfhogg_test_scratch::scratch();
        let input = scratch.path().join("indexed.pbf");
        let data = [
            data_frame(ElementKind::Way, 10),
            data_frame(ElementKind::Way, 11),
            data_frame(ElementKind::Node, 1),
            data_frame(ElementKind::Way, 12),
            data_frame(ElementKind::Way, 13),
        ];
        write_input(&input, &data);

        for (name, filter, backend, blobs) in [
            ("plain", None, OutputBackend::Buffered, 5),
            ("ways-parallel", Some(WAYS), OutputBackend::Parallel, 4),
            ("ways-buffered", Some(WAYS), OutputBackend::Buffered, 4),
        ] {
            let dest = scratch.path().join(name);
            let host = Host::for_tests();
            let stats = run_cat(&input, &dest, filter, backend, &host).unwrap();
            assert_eq!(
                std::fs::read(dest).unwrap(),
                buffered_reference(&input, filter).unwrap()
            );
            assert_eq!(stats.blobs_copied, blobs);
            assert_eq!(stats.blobs_opened, 0);
        }
    }

    #[test]
    fn type_filtered_cat_refuses_truncated_or_malformed_rejected_frames() {
        let scratch = pbfhogg_test_scratch::scratch();
        let input = scratch.path().join("rejected.pbf");
        let dest = scratch.path().join("out.pbf");
        let first = data_frame(ElementKind::Way, 10);
        // Cat submits the kept way before it reaches the bad node frame.
        let rejected = data_frame(ElementKind::Node, 1);
        let header_len = u32::from_be_bytes(rejected[..4].try_into().unwrap());
        let body_start = 4 + header_len as usize;

        let mut truncated = rejected.clone();
        truncated.pop().unwrap();
        let mut bad_header = rejected;
        bad_header.insert(body_start, 0x0f);
        bad_header[..4].copy_from_slice(&(header_len + 1).to_be_bytes());

        for bad in [truncated, bad_header] {
            write_input(&input, &[first.clone(), bad]);
            let reference = buffered_reference(&input, Some(WAYS)).unwrap_err();
            for backend in [OutputBackend::Buffered, OutputBackend::Parallel] {
                let Err(error) = run_cat(&input, &dest, Some(WAYS), backend, &Host::for_tests())
                else {
                    panic!("cat accepted a malformed frame");
                };
                assert_eq!(error.report(), reference.report(), "{backend:?}");
                assert!(!dest.exists());
            }
        }
    }

    #[test]
    fn type_filtered_cat_preserves_opaque_envelope_handling() {
        let scratch = pbfhogg_test_scratch::scratch();
        let input = scratch.path().join("rejected.pbf");
        let dest = scratch.path().join("out.pbf");
        let mut rejected = data_frame(ElementKind::Node, 1);
        let header_len = u32::from_be_bytes(rejected[..4].try_into().unwrap());
        let body = &mut rejected[4 + header_len as usize..];
        body.fill(0xff);
        let error = decompress_blob_raw_into(body, &mut Vec::new()).unwrap_err();
        assert!(matches!(
            error.kind(),
            crate::ErrorKind::WireFormat {
                msg: "varint overflows u64"
            }
        ));
        write_input(&input, &[data_frame(ElementKind::Way, 10), rejected]);

        run_cat(
            &input,
            &dest,
            Some(WAYS),
            OutputBackend::Buffered,
            &Host::for_tests(),
        )
        .unwrap();
        assert_eq!(
            std::fs::read(dest).unwrap(),
            buffered_reference(&input, Some(WAYS)).unwrap()
        );
    }
}
