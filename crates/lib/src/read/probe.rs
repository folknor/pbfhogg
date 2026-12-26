//! Header-only probes shared by library readers and command preconditions.

use crate::Result;
use crate::blob::BlobKind;
use crate::file_reader::FileReader;
use crate::frame::{Frames, HeaderFields};
use std::path::Path;

/// How [`probe_blob_indexes`] looks at a file.
#[derive(Clone, Debug, Default)]
pub struct ProbeBlobIndexesOptions {
    /// Read with `O_DIRECT`. A build without it, or a system that refuses the
    /// open, fails the call.
    pub direct_reads: bool,
}

/// What the first data blob of a file says about its content, as
/// [`probe_blob_indexes`] found it.
///
/// Both are about records that pbfhogg adds to the header of a blob. That a
/// record is there and can be read does not mean that it is true.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub struct BlobIndexProbe {
    /// The blob has indexdata: the kind of its elements, their number and the
    /// range of their IDs.
    pub indexdata: bool,
    /// The blob has a list of the tag keys in it.
    pub tag_keys: bool,
}

/// Look whether a PBF has indexdata and lists of tag keys, by its first data
/// blob.
///
/// Some operations need indexdata, or refuse a file without it unless they are
/// told to go the slow way. This tells beforehand, from the first few hundred
/// bytes of an ordinary file. The answer is `None` for a file without a data
/// blob, which no operation refuses for want of indexdata.
///
/// Only the first data blob is looked at. In a file put together from several
/// others a later one can differ, and an operation that meets such a blob then
/// decides for itself. To look at all of them use `pbfhogg::inspect`, which
/// needs the `inspect` feature. `pbfhogg::transform::reindex` adds the records
/// to a file.
///
/// # Errors
///
/// By [`ErrorKind`](crate::ErrorKind):
///
/// - [`MissingHeader`](crate::ErrorKind::MissingHeader): the input is empty, or
///   does not begin with a header.
/// - [`UnsupportedRequiredFeature`](crate::ErrorKind::UnsupportedRequiredFeature)
///   and the kinds of a header that cannot be decoded: no other reader takes the
///   file either.
/// - [`Io`](crate::ErrorKind::Io): the input cannot be read, or ends inside the
///   blob that is looked at.
/// - [`InvalidArgument`](crate::ErrorKind::InvalidArgument) or
///   [`PlatformUnsupported`](crate::ErrorKind::PlatformUnsupported): direct reads
///   were asked for, and the build or the system has none.
/// - [`Cancelled`](crate::ErrorKind::Cancelled) and
///   [`Sealed`](crate::ErrorKind::Sealed): the invocation of the host was.
///
/// # Example
///
/// ```
/// # use std::sync::Arc;
/// # use pbfhogg::host::{Diagnostics, Executor, Host, Invocation, MachineProbe,
/// #     NoProcessActions, PageCachePolicy};
/// # let host = Host {
/// #     diagnostics: Diagnostics::discard(),
/// #     process: Arc::new(NoProcessActions),
/// #     resources: Arc::new(MachineProbe),
/// #     page_cache: PageCachePolicy::Keep,
/// #     executor: Executor::Ambient,
/// #     invocation: Invocation::new(),
/// # };
/// use std::path::Path;
///
/// let input = Path::new("tests/test.osm.pbf");
/// let probe = pbfhogg::probe_blob_indexes(input, &Default::default(), &host)?;
/// if probe.is_some_and(|blob| !blob.indexdata) {
///     println!("{} needs a reindex first", input.display());
/// }
/// # Ok::<(), pbfhogg::Error>(())
/// ```
pub fn probe_blob_indexes<'a>(
    input: impl Into<crate::read::input::InputSource<'a>>,
    options: &ProbeBlobIndexesOptions,
    host: &crate::host::Host,
) -> Result<Option<BlobIndexProbe>> {
    let host = &host.enter()?;
    host.invocation.decided(|| {
        let first = probe_first_data_blob(
            input,
            options.direct_reads,
            HeaderAdmission::Decode,
            &host.diagnostics,
            &host.invocation,
        )?;
        Ok(first.map(|blob| BlobIndexProbe {
            indexdata: blob.indexed(),
            tag_keys: blob
                .tagdata
                .is_some_and(|data| crate::blob_meta::TagIndex::deserialize(&data).is_some()),
        }))
    })
}

/// The index records in the header of a file's first data blob.
pub(crate) struct FirstDataBlob {
    indexdata: Option<[u8; crate::blob_meta::INDEX_SIZE]>,
    tagdata: Option<Box<[u8]>>,
}

impl FirstDataBlob {
    /// Whether the blob has indexdata that can be read.
    fn indexed(&self) -> bool {
        self.indexdata
            .is_some_and(|data| crate::blob_meta::BlobIndex::deserialize(&data).is_some())
    }
}

/// Whether a file counts as indexed by its first data blob, for the commands'
/// preconditions. Without a data blob nothing lacks indexdata, so it does.
pub(crate) fn counts_as_indexed(first: Option<&FirstDataBlob>) -> bool {
    first.is_none_or(FirstDataBlob::indexed)
}

/// What the first-data-blob probe does with the leading OsmHeader payload.
#[derive(Clone, Copy)]
pub(crate) enum HeaderAdmission {
    /// Read and decode it, refusing what every reader refuses: a question
    /// about the file for its own sake.
    Decode,
    /// Skip it: a command precondition whose command decodes the header
    /// itself, after the indexdata question.
    Skip,
}

// This is a first-data-blob hint, not validation of every blob. Keep the
// early return: an all-blob preflight previously caused a measured regression
// across header-walking commands (reference/performance/README.md). Consumers
// decide what absent metadata in later blobs means (fallback decode or a
// mid-run error); `inspect --indexed` reports this same hint.
pub(crate) fn probe_first_data_blob<'a>(
    input: impl Into<crate::read::input::InputSource<'a>>,
    direct_io: bool,
    admission: HeaderAdmission,
    diagnostics: &crate::host::Diagnostics,
    cancel: &crate::host::Invocation,
) -> Result<Option<FirstDataBlob>> {
    let source = input.into();
    let path = source.path();
    let mut frames = front_frames(
        FileReader::open_in(source, direct_io, cancel)?,
        path,
        diagnostics,
        cancel,
    );
    // The header comes first or the file is not a PBF: a zero-byte or
    // header-less file gets the one missing-header error here, ahead of any
    // question about indexdata.
    leading_header_frame(&mut frames, path)?;
    match admission {
        HeaderAdmission::Decode => {
            let mut payload = Vec::new();
            frames.read_payload(&mut payload)?;
            crate::blob::decode_blob_to_headerblock(&payload).map_err(|e| {
                e.locate(crate::error::Location::new(
                    Some(&std::sync::Arc::from(path)),
                    Some(0),
                    Some(crate::ByteOffset(0)),
                ))
            })?;
        }
        HeaderAdmission::Skip => frames.skip_payload()?,
    }
    probe_to_first_data_blob(&mut frames)
}

/// A frame walk over the front of `path` for the precondition probes,
/// observing `cancel`, the run's token.
pub(crate) fn front_frames(
    reader: FileReader,
    path: &Path,
    diagnostics: &crate::host::Diagnostics,
    cancel: &crate::host::Invocation,
) -> Frames<FileReader> {
    let mut frames = Frames::over_file(reader, Some(0), HeaderFields::INDEXES);
    frames.set_path(Some(std::sync::Arc::from(path)));
    frames.set_diagnostics(diagnostics.clone());
    frames.set_cancel(cancel.clone());
    // Positional: the probes skip the payloads they pass, so they are not
    // read (`read::positional_source`); a stream would read ahead into the
    // file to answer a question about its first frames.
    frames.into_positional().unwrap_or_else(|frames| frames)
}

/// Read the first frame's header, leaving the walk at its payload. A
/// zero-byte file, or one whose first frame is not an OsmHeader, is the
/// missing-header error, decided before any payload is read.
pub(crate) fn leading_header_frame(frames: &mut Frames<FileReader>, path: &Path) -> Result<()> {
    match frames.next_header()? {
        Some(header) if matches!(header.header.blob_type, BlobKind::OsmHeader) => Ok(()),
        _ => Err(crate::error::new_missing_header(path)),
    }
}

/// Continue a front-of-file read from the frame after the header to the
/// first OsmData frame's header, returning its index records, or `None` for
/// a file without a data blob. Every frame up to and including that data frame is skipped, not
/// read: the deciding frame's payload is skipped too, before it answers, so a
/// first data frame cut short is the located shape-4 truncation
/// (`reference/truncation-handling.md`) rather than a verdict drawn from a
/// header whose payload is not there. A truncated unindexed first frame is
/// therefore the truncation, never the missing-indexdata refusal.
pub(crate) fn probe_to_first_data_blob(
    frames: &mut Frames<FileReader>,
) -> Result<Option<FirstDataBlob>> {
    while let Some(header) = frames.next_header()? {
        frames.skip_payload()?;
        if matches!(header.header.blob_type, BlobKind::OsmData) {
            return Ok(Some(FirstDataBlob {
                indexdata: header.header.indexdata,
                tagdata: header.header.tagdata,
            }));
        }
    }
    Ok(None)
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
#[cfg(any(
    feature = "subset",
    feature = "transform",
    feature = "inspect",
    feature = "geocode-builder"
))]
pub(crate) fn require_indexdata<'a>(
    input: impl Into<crate::read::input::InputSource<'a>>,
    direct_io: bool,
    force: bool,
    reason: &str,
    host: &crate::host::Entered<'_>,
) -> Result<bool> {
    let source = input.into();
    // Hint only: the caller decodes its own header afterwards, so the
    // indexdata question comes first and header admission when the caller
    // reads the header, the order a caller holding the hint already keeps.
    let first = probe_first_data_blob(
        source,
        direct_io,
        HeaderAdmission::Skip,
        &host.diagnostics,
        &host.invocation,
    )?;
    let present = counts_as_indexed(first.as_ref());
    indexdata_policy(present, source.path(), force, reason, host)
}

/// The acceptance half of [`require_indexdata`], for a caller that already
/// holds the first-data-blob hint from its own read of the input's front.
#[cfg(any(
    feature = "changes",
    feature = "subset",
    feature = "transform",
    feature = "inspect",
    feature = "geojson",
    feature = "geocode-builder"
))]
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

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::{BlobIndexProbe, probe_blob_indexes};

    /// One frame whose blob header holds `records` beside its kind and size.
    fn frame(kind: &str, records: &[(u8, &[u8])]) -> Vec<u8> {
        let mut header = vec![0x0A, u8::try_from(kind.len()).unwrap()];
        header.extend_from_slice(kind.as_bytes());
        // An empty raw payload.
        header.extend_from_slice(&[0x18, 2]);
        for (field, data) in records {
            header.extend_from_slice(&[field << 3 | 2, u8::try_from(data.len()).unwrap()]);
            header.extend_from_slice(data);
        }
        let mut out = u32::try_from(header.len()).unwrap().to_be_bytes().to_vec();
        out.extend_from_slice(&header);
        out.extend_from_slice(&[0x0A, 0]);
        out
    }

    fn probe(frames: &[Vec<u8>]) -> Option<BlobIndexProbe> {
        let dir = crate::path_guard::tests::scratch();
        let path = dir.path().join("probe.osm.pbf");
        std::fs::write(&path, frames.concat()).unwrap();
        probe_blob_indexes(&path, &Default::default(), &crate::host::Host::for_tests()).unwrap()
    }

    /// A record counts only if a reader could use it, and a file without a
    /// data blob is told apart from one whose first data blob has no list of
    /// tag keys.
    #[test]
    fn a_record_counts_only_if_it_can_be_read() {
        let header = frame("OSMHeader", &[]);
        let foreign = frame("Extension", &[]);
        assert_eq!(probe(std::slice::from_ref(&header)), None);
        assert_eq!(probe(&[header.clone(), foreign.clone()]), None);

        let keys =
            crate::blob_meta::encode_tag_index([b"name".as_slice()].iter().copied()).unwrap();
        for (records, indexdata, tag_keys) in [
            (vec![], false, false),
            (vec![(4, keys.as_slice())], false, true),
            // A version nobody wrote, and a list cut short.
            (vec![(2, [0xFF; 25].as_slice())], false, false),
            (vec![(4, &keys[..keys.len() - 1])], false, false),
        ] {
            let found = probe(&[header.clone(), foreign.clone(), frame("OSMData", &records)]);
            assert_eq!(
                found,
                Some(BlobIndexProbe {
                    indexdata,
                    tag_keys
                }),
                "{records:?}"
            );
        }
    }

    /// The cancellation is noticed before the input is opened.
    #[test]
    fn a_tripped_token_comes_before_the_input() {
        let host = crate::host::Host::for_tests();
        host.invocation.cancel();
        let missing = std::path::Path::new("no-such-file.osm.pbf");
        let error = probe_blob_indexes(missing, &Default::default(), &host).unwrap_err();
        assert!(error.is_cancelled(), "{error:?}");
    }
}
