//! `seekable-walk`: one walk of a file through the public
//! `BlobReader::seekable_from_path`, the seekable reader a library user opens
//! from a path. It names only that constructor, `next_header_skip_blob` and
//! the iterator, so the same source measures whatever transport the
//! constructor gives on each revision.

use pbfhogg::BlobReader;
use std::path::Path;
use std::time::Instant;

/// How the walk passes each frame.
#[derive(Clone, Copy, clap::ValueEnum)]
pub(crate) enum Walk {
    /// Read each header and pass its payload: `next_header_skip_blob`.
    Headers,
    /// Read every frame whole: the iterator.
    Frames,
    /// Read every 50th frame whole with the iterator and pass the rest with
    /// `next_header_skip_blob`: a selective walk that switches between the
    /// two on one reader.
    Mixed,
}

/// Walk `input` from its start to its end and report the frame count and
/// the walk's wall (`frames=`, `elapsed_ms=`), plus the declared payload
/// total of a header walk (`payload_bytes=`). Any frame error fails the
/// instrument, so a revision that cannot read the file never reads as
/// faster. The reader is opened without the host, as a library user opens
/// it, so the walk checks the host's cancellation itself between frames.
pub(crate) fn walk(
    input: &Path,
    walk: Walk,
    host: &pbfhogg::host::Host,
) -> Result<(), crate::Failure> {
    let start = Instant::now();
    let mut reader = BlobReader::seekable_from_path(input)?;
    let mut frames: u64 = 0;
    let mut payload_bytes: u64 = 0;
    match walk {
        Walk::Headers => {
            while let Some(next) = reader.next_header_skip_blob() {
                host.invocation.check()?;
                let (header, _) = next?;
                frames += 1;
                payload_bytes += u64::try_from(header.get_blob_size()).unwrap_or(0);
            }
        }
        Walk::Frames => {
            for blob in reader.by_ref() {
                host.invocation.check()?;
                std::hint::black_box(blob?);
                frames += 1;
            }
        }
        Walk::Mixed => loop {
            host.invocation.check()?;
            if frames % 50 == 0 {
                let Some(blob) = reader.next() else { break };
                std::hint::black_box(blob?);
            } else {
                let Some(next) = reader.next_header_skip_blob() else {
                    break;
                };
                let (header, _) = next?;
                payload_bytes += u64::try_from(header.get_blob_size()).unwrap_or(0);
            }
            frames += 1;
        },
    }
    let elapsed_ms = start.elapsed().as_millis();
    eprintln!("frames={frames}");
    eprintln!("payload_bytes={payload_bytes}");
    eprintln!("elapsed_ms={elapsed_ms}");
    Ok(())
}
