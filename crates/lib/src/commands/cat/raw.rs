//! Cat's header-first type filter with verbatim reads of retained frames.

use crate::error::Result;
use crate::file_reader::FileReader;
use crate::host::Entered;
use crate::read::frame::{FrameHeader, Frames};
use crate::read::input::PinnedInput;

pub(super) struct RawInput {
    pub(super) frames: Frames<FileReader>,
}

impl RawInput {
    /// Open `input` for the header-first walk, by position where it is a
    /// regular file: a frame the type filter drops is passed over by its
    /// declared extent and never read (`read::positional_source`).
    pub(super) fn open(
        input: &PinnedInput,
        direct_reads: bool,
        host: &Entered<'_>,
    ) -> Result<Self> {
        let reader = FileReader::open_in(input, direct_reads, &host.invocation)?;
        let mut frames = Frames::of_file_input(reader, input.path(), host);
        // Cat repairs partial indexing by reading and reindexing the blobs
        // that have no readable claim.
        frames.accept_partial_index();
        let frames = frames.into_positional().unwrap_or_else(|frames| frames);
        Ok(Self { frames })
    }

    pub(super) fn next_header(&mut self) -> Result<Option<FrameHeader>> {
        self.frames.next_header()
    }

    /// The pending frame whole, verbatim: its length prefix and the
    /// `BlobHeader` bytes the walk read, then its payload.
    pub(super) fn read_frame(&mut self, header: &FrameHeader) -> Result<Vec<u8>> {
        let raw_header = self.frames.header_bytes();
        assert_eq!(raw_header.len(), header.header_len);
        let header_len = u32::try_from(header.header_len)
            .map_err(|_| crate::Error::internal("a concatenated frame header exceeds u32"))?;
        let mut frame = Vec::with_capacity(header.payload_offset() + header.data_size);
        frame.extend_from_slice(&header_len.to_be_bytes());
        frame.extend_from_slice(raw_header);
        self.frames.read_payload(&mut frame)?;
        Ok(frame)
    }
}
