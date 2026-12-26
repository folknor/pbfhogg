//! The front of a PBF input, read once: the leading OsmHeader and the
//! first-data-blob indexdata hint that a command's preconditions depend on.
//!
//! Before this existed, a command asked those questions through separate
//! opens - a `require_indexdata` probe, a reader for the header, another for
//! `is_sorted` - each re-reading the same prefix with its own failure path.
//! An [`InputFront`] is one open serving all of them, in whatever order the
//! caller asks, so a command's refusals keep the order its checks are
//! written in: the header is decoded only when asked for, and the indexdata
//! hint is read only when asked for.
//!
//! It is a precondition read, not a data path. The passes that follow open
//! their own descriptors: `posix_fadvise` advice and readahead state belong
//! to an open file description, so the header walker's `FADV_RANDOM` and a
//! buffered pass's `FADV_SEQUENTIAL` stay off the descriptions the other
//! passes read through. Handing this reader's file down to them would merge
//! that state, and the wrong advice on a pool does cost: altw external's
//! run-reading stage 2 reads three times slower under the walker's
//! `RANDOM` (`InputSource::open_random_access`). A command that pins its input opens this front, and every pass
//! after it, from the [`PinnedInput`](crate::PinnedInput), so
//! the separate descriptions are all of one file.
//!
//! Under direct reads the front is opened `O_DIRECT` even where the passes
//! after it are buffered (add-locations-to-ways, extract), and a system
//! that refuses that open fails the run. That is on purpose (ADR-0012). Opening
//! such a front buffered, or falling back to it, would drop what the caller
//! asked for without a word, and the route, so what the passes read, is often
//! decided by what the front says.

use std::path::Path;

use crate::HeaderBlock;
use crate::error::{Error, Result};
use crate::file_reader::FileReader;
use crate::frame::Frames;
use crate::read::probe::{
    counts_as_indexed, front_frames, indexdata_policy, leading_header_frame,
    probe_to_first_data_blob,
};

/// Where a failure on the header frame sits: the input, blob 0, byte 0 (the
/// location the header readers this replaced stamped).
#[cold]
fn header_location(path: &Path) -> crate::error::Location {
    crate::error::Location::new(
        Some(&std::sync::Arc::from(path)),
        Some(0),
        Some(crate::ByteOffset(0)),
    )
}

/// `(is_sorted, has_indexdata)` of a PBF, from one front read: the sorted
/// flag from the decoded OsmHeader, then the first OsmData blob's indexdata
/// hint (a file with no data blob counts as indexed). A file without a
/// leading header is the missing-header error, ahead of either answer.
/// Partially indexed files surface at the consuming site, not here.
pub(crate) fn sorted_and_indexed<'a>(
    source: impl Into<crate::read::input::InputSource<'a>>,
    direct_io: bool,
    host: &crate::host::Entered<'_>,
) -> Result<(bool, bool)> {
    let mut front = InputFront::open(source, direct_io, host)?;
    let sorted = front.is_sorted()?;
    let indexed = front.indexed()?;
    Ok((sorted, indexed))
}

/// See the module doc.
pub(crate) struct InputFront<'a> {
    path: &'a Path,
    /// Positioned after the header frame until the indexdata hint is read,
    /// then dropped, so the descriptor does not outlive the questions.
    frames: Option<Frames<FileReader>>,
    /// The header frame's Blob payload, until [`Self::header`] decodes it.
    header_payload: Vec<u8>,
    header: Option<HeaderBlock>,
    /// Whether the first OsmData blob has indexdata, once read.
    hint: Option<bool>,
}

impl<'a> InputFront<'a> {
    /// Open `path` (O_DIRECT when `direct_io`, as the probes it replaces
    /// did) and read its header frame. A zero-byte file, or one whose first
    /// frame is not an OsmHeader, is the missing-header error, decided before
    /// any payload is read. The header payload is read here but decoded only
    /// by [`Self::header`].
    pub(crate) fn open(
        source: impl Into<crate::read::input::InputSource<'a>>,
        direct_io: bool,
        host: &crate::host::Entered<'_>,
    ) -> Result<Self> {
        let source = source.into();
        let path = source.path();
        let mut frames = front_frames(
            FileReader::open_in(source, direct_io, &host.invocation)?,
            path,
            &host.diagnostics,
            &host.invocation,
        );
        leading_header_frame(&mut frames, path)?;
        let mut header_payload = Vec::new();
        frames.read_payload(&mut header_payload)?;
        Ok(Self {
            path,
            frames: Some(frames),
            header_payload,
            header: None,
            hint: None,
        })
    }

    /// The decoded header, decoded on the first call.
    pub(crate) fn header(&mut self) -> Result<&HeaderBlock> {
        if self.header.is_none() {
            let header = crate::blob::decode_blob_to_headerblock(&self.header_payload)
                .map_err(|e| e.locate(header_location(self.path)))?;
            self.header_payload = Vec::new();
            self.header = Some(header);
        }
        self.header
            .as_ref()
            .ok_or_else(|| Error::internal("input front: header slot empty after decode"))
    }

    /// The decoded header, owned; ends the front.
    pub(crate) fn into_header(mut self) -> Result<HeaderBlock> {
        self.header()?;
        self.header
            .take()
            .ok_or_else(|| Error::internal("input front: header slot empty after decode"))
    }

    /// Whether the header declares `Sort.Type_then_ID`.
    pub(crate) fn is_sorted(&mut self) -> Result<bool> {
        Ok(self.header()?.is_sorted())
    }

    /// Whether the first OsmData blob carries indexdata, the hint
    /// `probe_blob_indexes` answers (a file with no data blob counts as
    /// indexed). Read on the first call, which releases the descriptor.
    pub(crate) fn indexed(&mut self) -> Result<bool> {
        if let Some(indexed) = self.hint {
            return Ok(indexed);
        }
        let mut frames = self
            .frames
            .take()
            .ok_or_else(|| Error::internal("input front: reader released before the hint"))?;
        let first = probe_to_first_data_blob(&mut frames)?;
        let indexed = counts_as_indexed(first.as_ref());
        self.hint = Some(indexed);
        Ok(indexed)
    }

    /// [`require_indexdata`](crate::read::probe::require_indexdata) on this front's hint: the same policy,
    /// reason and forced-run Note, without another open.
    pub(crate) fn require_indexdata(
        &mut self,
        force: bool,
        reason: &str,
        host: &crate::host::Entered<'_>,
    ) -> Result<bool> {
        let present = self.indexed()?;
        indexdata_policy(present, self.path, force, reason, host)
    }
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

/// Check that a PBF file declares `LocationsOnWays`, which `needed_for` cannot
/// do without. The error is [`ErrorKind::MissingFeature`] with `needed_for`
/// as its context, located at `path`; every operation that needs the
/// declaration refuses through here, so the kind is one.
///
/// [`ErrorKind::MissingFeature`]: crate::ErrorKind::MissingFeature
pub(crate) fn require_locations_on_ways(
    header: &HeaderBlock,
    path: &Path,
    needed_for: &'static str,
) -> Result<()> {
    if header.has_locations_on_ways() {
        return Ok(());
    }
    Err(
        crate::error::new_missing_feature(HeaderBlock::LOCATIONS_ON_WAYS)
            .context(needed_for)
            .locate(crate::error::Location::in_file(path)),
    )
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::InputFront;
    use crate::ErrorKind;

    /// One frame: `[len][BlobHeader{type, datasize}][Blob{raw: payload}]`.
    fn frame(kind: &str, payload: &[u8]) -> Vec<u8> {
        let mut blob = vec![0x0A, u8::try_from(payload.len()).unwrap()];
        blob.extend_from_slice(payload);
        let mut header = vec![0x0A, u8::try_from(kind.len()).unwrap()];
        header.extend_from_slice(kind.as_bytes());
        header.extend_from_slice(&[0x18, u8::try_from(blob.len()).unwrap()]);
        let mut out = u32::try_from(header.len()).unwrap().to_be_bytes().to_vec();
        out.extend_from_slice(&header);
        out.extend_from_slice(&blob);
        out
    }

    /// The front keeps the order its caller asks in: on a file whose header
    /// payload does not decode and whose first data blob has no indexdata,
    /// the indexdata refusal (or the forced pass) comes first and the header
    /// failure only when the header is asked for.
    #[test]
    fn indexdata_question_precedes_header_decode() {
        let dir = crate::path_guard::tests::scratch();
        let path = dir.path().join("front.osm.pbf");
        let mut bytes = frame("OSMHeader", &[0xFF, 0xFF, 0xFF]);
        bytes.extend_from_slice(&frame("OSMData", &[0x00]));
        std::fs::write(&path, bytes).unwrap();
        let host_owner = crate::host::Host::for_tests();
        let host = host_owner.entered();

        let mut front = InputFront::open(&path, false, &host).unwrap();
        let refused = front
            .require_indexdata(false, "test reason", &host)
            .unwrap_err();
        assert!(
            matches!(refused.kind(), ErrorKind::MissingIndexdata { .. }),
            "{refused:?}"
        );

        let mut forced = InputFront::open(&path, false, &host).unwrap();
        assert!(
            !forced
                .require_indexdata(true, "test reason", &host)
                .unwrap()
        );
        crate::test_support::assert_err_kind!(
            forced.header(),
            crate::ErrorKind::WireFormat {
                msg: "truncated varint"
            }
        );
    }

    /// A first data frame whose payload is cut short is the located
    /// truncation for both front probes, never an indexdata answer, and
    /// comes ahead of the missing-indexdata refusal (this fixture carries no
    /// indexdata), forced or not.
    #[test]
    fn a_truncated_first_data_payload_is_the_truncation() {
        let dir = crate::path_guard::tests::scratch();
        let path = dir.path().join("cut.osm.pbf");
        let mut bytes = frame("OSMHeader", &[]);
        let header_len = bytes.len();
        bytes.extend_from_slice(&frame("OSMData", &[0x01, 0x02, 0x03, 0x04]));
        bytes.truncate(bytes.len() - 1);
        std::fs::write(&path, bytes).unwrap();
        let host_owner = crate::host::Host::for_tests();
        let host = host_owner.entered();
        let is_cut = |err: &crate::Error| {
            matches!(err.kind(), ErrorKind::Io(e) if e.kind() == std::io::ErrorKind::UnexpectedEof)
                && err.blob_index() == Some(1)
                && err.byte_offset().map(|o| o.0) == Some(u64::try_from(header_len).unwrap())
        };

        let err = InputFront::open(&path, false, &host)
            .unwrap()
            .indexed()
            .unwrap_err();
        assert!(is_cut(&err), "{err:?}");
        for force in [false, true] {
            let err = InputFront::open(&path, false, &host)
                .unwrap()
                .require_indexdata(force, "test reason", &host)
                .unwrap_err();
            assert!(is_cut(&err), "force {force}: {err:?}");
        }
        let err = crate::probe_blob_indexes(&path, &Default::default(), &host).unwrap_err();
        assert!(is_cut(&err), "{err:?}");
    }

    /// A header-only file is indexed to the front;
    /// a file opening with a data blob is the missing-header error.
    #[test]
    fn header_only_is_indexed_and_headerless_is_missing_header() {
        let dir = crate::path_guard::tests::scratch();
        let host_owner = crate::host::Host::for_tests();
        let host = host_owner.entered();
        let header_only = dir.path().join("header-only.osm.pbf");
        std::fs::write(&header_only, frame("OSMHeader", &[])).unwrap();
        let mut front = InputFront::open(&header_only, false, &host).unwrap();
        assert!(front.indexed().unwrap());
        assert!(!front.is_sorted().unwrap());

        let headerless = dir.path().join("headerless.osm.pbf");
        std::fs::write(&headerless, frame("OSMData", &[0x00])).unwrap();
        let err = InputFront::open(&headerless, false, &host).err().unwrap();
        assert!(matches!(err.kind(), ErrorKind::MissingHeader), "{err:?}");
    }
}
