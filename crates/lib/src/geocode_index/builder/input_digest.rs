//! The input's whole-file XXH3-128 and size, recorded in the index header so
//! a consumer can check which PBF an index was built from.
//!
//! The build never reads its input as one sequential stream (a header walk,
//! then per-kind blob preads in kind order), so the digest is a read of its
//! own: a fourth open of the pinned input, advised `SEQUENTIAL` on its own
//! description so the passes' `RANDOM` description is left alone, read on a
//! background thread and joined only for the header write. The digest is of
//! every byte of the file, frame headers, compressed payloads and frames of
//! unknown type included, and so equals a plain whole-file XXH3-128 (seed
//! zero) of the same file.
//!
//! The thread starts with pass 2, not before. The node pass then reads the
//! front of a sorted file at about the same time, so the page cache can serve
//! one from the other's read; started beside the way pass, the hash competes
//! with it for the device. The thread advises the kernel ahead of itself, to
//! leave as little as possible for pass 3, which has scratch traffic of its
//! own; on the indexed planet it was done before pass 3 began. A file that has
//! lost most of its nodes builds slower this way than with an early start, and
//! gets no rule of its own: the index takes every coordinate from the nodes
//! (`reference/performance/geocode.md`).
//!
//! What it proves rests on the pin: it names the file the passes read, but a
//! pin is not a snapshot (`PinnedInput`). The hashed size is checked against
//! the size the schedule walk framed, and the file's size is checked again
//! once the last pass has read it, so a truncation or growth that persists
//! is refused; a same-size rewrite during the build is not caught, and the
//! input must stay unchanged for the build's duration.
//!
//! A failed hash read is reported when the header is due, not the moment it
//! happens: the build is refused before anything is published, but the
//! passes running at the time are not interrupted. A build that fails first
//! raises the stop flag, which the hash sees between chunks.

use std::fs::File;
use std::io::Read;
use std::sync::atomic::{AtomicBool, Ordering};

use crate::error::{Error, Result};
use crate::fadvise::{WillNeedExtent, will_need_extent};
use crate::read::input::PinnedInput;
use crate::read::stream_ahead;
use crate::tunables::GEOCODE_INPUT_HASH_CHUNK_BYTES;

/// The recorded identity of an input.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct InputDigest {
    pub(super) xxh3_128: u128,
    pub(super) bytes: u64,
}

/// Open the input for the hash: on the calling thread, through the pin, so
/// it is counted and verified like every other open of the build.
pub(super) fn open(input: &PinnedInput, invocation: &crate::host::Invocation) -> Result<File> {
    let file = input.open()?;
    crate::fadvise::advise(&file, 0, 0, crate::fadvise::Hint::Sequential, invocation);
    Ok(file)
}

/// Hash `file` from its start to its end. `walked_size` (the size the schedule
/// walk framed) bounds the read-ahead advice and nothing else. Stops with a
/// cancellation when the invocation is cancelled, and returns `Ok(None)` when
/// `stop` is raised (the build failed and no longer wants the answer).
pub(super) fn hash(
    mut file: File,
    input: &PinnedInput,
    walked_size: u64,
    stop: &AtomicBool,
    invocation: &crate::host::Recorder,
) -> Result<Option<InputDigest>> {
    let mut hasher = xxhash_rust::xxh3::Xxh3::new();
    let mut buf = vec![0u8; GEOCODE_INPUT_HASH_CHUNK_BYTES];
    let mut bytes: u64 = 0;
    let whole = WillNeedExtent::within(walked_size, 0, u64::MAX);
    let mut advised: u64 = 0;
    // loop-ends: each pass reads one chunk; the loop ends at end of file, on
    // a read error, a cancellation, or the stop flag the failed passes raise.
    loop {
        if stop.load(Ordering::Relaxed) {
            return Ok(None);
        }
        invocation.check()?;
        // The lead grows with what was read, so no pass advises much at once.
        let ahead = (bytes + stream_ahead::lead(bytes)).saturating_sub(advised);
        if let Some(extent) = whole.and_then(|whole| whole.part(advised, ahead)) {
            advised += will_need_extent(&file, extent, invocation);
        }
        let n = match file.read(&mut buf) {
            Ok(0) => break,
            Ok(n) => n,
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(e) => {
                return Err(Error::from(e).context(format!(
                    "failed to read {} for its digest",
                    input.path().display()
                )));
            }
        };
        hasher.update(&buf[..n]);
        bytes += n as u64;
    }
    // Its time is when the read reached the end of the file. A marker would
    // cut whichever pass was running into two segments.
    invocation.counter("geocode_input_digest_bytes", bytes);
    Ok(Some(InputDigest {
        xxh3_128: hasher.digest128(),
        bytes,
    }))
}

/// Refuse a digest whose extent is not the file the build framed: the size
/// the schedule walk saw, and the size the pinned file has now, after the
/// last pass read it.
pub(super) fn check_extent(
    digest: InputDigest,
    walked_size: u64,
    input: &PinnedInput,
) -> Result<InputDigest> {
    let now = input.metadata()?.len();
    if digest.bytes != walked_size || now != walked_size {
        return Err(Error::invalid_data(format!(
            "{} changed size during the geocode build (framed {walked_size} bytes, \
             hashed {}, {now} now); the input must stay unchanged while it is built",
            input.path().display(),
            digest.bytes,
        )));
    }
    Ok(digest)
}

/// Raises the hash worker's stop flag when dropped, so a pass that fails or
/// unwinds inside the scope ends the hash before the scope joins it.
pub(super) struct StopOnDrop<'a>(pub(super) &'a AtomicBool);

impl StopOnDrop<'_> {
    /// The passes succeeded: let the hash run to its end.
    pub(super) fn disarm(self) {
        std::mem::forget(self);
    }
}

impl Drop for StopOnDrop<'_> {
    fn drop(&mut self) {
        self.0.store(true, Ordering::Relaxed);
    }
}
