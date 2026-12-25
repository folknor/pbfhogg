//! Header-only probes shared by library readers and command preconditions.

use crate::Result;
use crate::blob::BlobKind;
use crate::file_reader::FileReader;
use crate::frame::{Frames, HeaderFields};
use std::path::Path;

/// Check if the first OsmData blob in a PBF has indexdata.
///
/// Decodes the leading OsmHeader first, so a file no pbfhogg reader admits
/// (an undecodable header, or a required feature pbfhogg does not implement,
/// [`crate::ErrorKind::UnsupportedRequiredFeature`]) is that error located at blob 0,
/// byte 0, not an answer. Then reads blob headers until the first OsmData
/// blob, skipping every payload, and returns whether it carries indexdata.
/// A file with a header and
/// no data blobs is vacuously indexed (no blob lacks indexdata), so it
/// returns true. A file with no leading OsmHeader blob, a zero-byte file
/// included, is the missing-header error naming it. Trusts the first blob
/// to be representative; a
/// partially-indexed PBF is not detected up front, and each consuming site
/// decides what a later unindexed blob means (some decode it on a fallback
/// path, some stop with an error mid-run).
///
/// One open of `input`: a path is opened as it is, a pin through the pin
/// (it does not pin a path itself, so a caller that opens the input again
/// pins it first and passes the pin).
pub fn has_indexdata<'a>(
    input: impl Into<crate::read::input::InputSource<'a>>,
    direct_io: bool,
    diagnostics: &crate::host::Diagnostics,
) -> Result<bool> {
    // A library probe with no run to observe: it is never cancelled.
    let cancel = crate::host::Call::detached();
    Ok(probe_first_data_blob(
        input,
        direct_io,
        HeaderAdmission::Decode,
        diagnostics,
        &cancel,
    )?
    .0)
}

/// [`has_indexdata`] for a run under `host`: the same probe, reporting to the
/// host's diagnostics and stopping at the next frame once its cancellation
/// token is tripped. The probe walks every frame between the header and the
/// first OsmData blob, however many extension frames that is.
pub fn has_indexdata_in<'a>(
    input: impl Into<crate::read::input::InputSource<'a>>,
    direct_io: bool,
    host: &crate::host::Host,
) -> Result<bool> {
    let host = &host.enter()?;
    Ok(probe_first_data_blob(
        input,
        direct_io,
        HeaderAdmission::Decode,
        &host.diagnostics,
        &host.invocation,
    )?
    .0)
}

/// Check if the first OsmData blob in a PBF has tagdata (`BlobHeader`
/// field 4, the per-blob tag key index).
///
/// O(1) header-only probe, the tagdata sibling of [`has_indexdata`]: reads
/// blob headers until the first OsmData blob and returns whether it carries
/// tagdata. Returns false if the file has no data blobs, and the
/// missing-header error for a file without a leading OsmHeader blob. Decodes
/// the leading header first and refuses what it refuses, as
/// [`has_indexdata`] does. Trusts the first blob to be representative.
pub fn has_tagdata(
    path: &Path,
    direct_io: bool,
    diagnostics: &crate::host::Diagnostics,
) -> Result<bool> {
    let cancel = crate::host::Call::detached();
    Ok(probe_first_data_blob(
        path,
        direct_io,
        HeaderAdmission::Decode,
        diagnostics,
        &cancel,
    )?
    .1)
}

/// What the first-data-blob probe does with the leading OsmHeader payload.
#[derive(Clone, Copy)]
pub(crate) enum HeaderAdmission {
    /// Read and decode it, refusing what every reader refuses: the public
    /// probes, which answer about a whole file.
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
) -> Result<(bool, bool)> {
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
/// observing `cancel` (the run's token, or a fresh one for a library probe
/// that has no run).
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
/// first OsmData frame's header, returning its `(indexdata, tagdata)`
/// presence. Every frame up to and including that data frame is skipped, not
/// read: the deciding frame's payload is skipped too, before it answers, so a
/// first data frame cut short is the located shape-4 truncation
/// (`reference/truncation-handling.md`) rather than a verdict drawn from a
/// header whose payload is not there. A truncated unindexed first frame is
/// therefore the truncation, never the missing-indexdata refusal.
pub(crate) fn probe_to_first_data_blob(frames: &mut Frames<FileReader>) -> Result<(bool, bool)> {
    while let Some(header) = frames.next_header()? {
        frames.skip_payload()?;
        if matches!(header.header.blob_type, BlobKind::OsmData) {
            let indexed = header
                .header
                .indexdata
                .is_some_and(|data| crate::blob_meta::BlobIndex::deserialize(&data).is_some());
            return Ok((indexed, header.header.tagdata.is_some()));
        }
    }
    // No data blob: nothing lacks indexdata, so the file counts as indexed.
    // It carries no tagdata, which is a statement about presence, not a
    // gate.
    Ok((true, false))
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
