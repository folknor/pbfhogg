//! Exact positional `O_DIRECT` reads.
//!
//! `read_aligned` reads any byte range at any offset through aligned
//! `pread(2)` calls over the range's enclosing aligned span, at the
//! alignment `crate::direct_io` discovered for the file, into an
//! [`AlignedScratch`]. `DirectPositional` wraps a file and its scratch: the
//! transport of the direct header walk (`HeaderWalker::open_direct`).
//! Sequential direct reads go through `read::direct_extents` instead.

use std::alloc::{self, Layout};
use std::cell::RefCell;
use std::fs::File;
use std::io;
use std::ptr::NonNull;

// ---------------------------------------------------------------------------
// DirectPositional - exact positional reads through O_DIRECT
// ---------------------------------------------------------------------------

/// A growable aligned byte buffer, zeroed on every growth so the whole of it
/// can be handed to `pread` as an initialised slice. It keeps its size until
/// it is released.
pub(crate) struct AlignedScratch {
    align: usize,
    alloc: Option<(NonNull<u8>, Layout)>,
}

impl AlignedScratch {
    /// An empty buffer whose allocations are aligned to `align`, a power of
    /// two (what `crate::direct_io` resolves for a file; the aligned reads
    /// mask with `align - 1`, so anything else is refused here, once).
    pub(crate) fn new(align: usize) -> Self {
        assert!(
            align.is_power_of_two(),
            "direct I/O alignment {align} is not a power of two"
        );
        Self { align, alloc: None }
    }

    /// The alignment its allocations keep.
    pub(crate) fn align(&self) -> usize {
        self.align
    }

    /// The bytes its allocation holds (the aligned span of the largest read
    /// since it was last released, alignment padding included).
    pub(crate) fn held(&self) -> usize {
        self.alloc.map_or(0, |(_, layout)| layout.size())
    }

    /// Free the allocation if it holds more than
    /// `READ_BUF_MAX_RETAINED_CAPACITY`, the read buffers' retention line
    /// (`crate::read::read_buf`), counted as a read-buffer release. The held
    /// size is the aligned span, padding included. Call once a read's bytes
    /// are done with.
    pub(crate) fn release_outlier(&mut self, invocation: &crate::host::Recorder) {
        self.release_past(crate::tunables::READ_BUF_MAX_RETAINED_CAPACITY, invocation);
    }

    /// [`release_outlier`](Self::release_outlier) at `limit`, for a holder on
    /// a different line (`ReadBuf::release_past`); counted the same way.
    /// Returns whether it released.
    pub(crate) fn release_past(
        &mut self,
        limit: usize,
        invocation: &crate::host::Recorder,
    ) -> bool {
        let held = self.held();
        if held > limit {
            self.free();
            invocation
                .metrics()
                .decompress
                .record_read_buf_release(held);
            return true;
        }
        false
    }

    /// The bytes at `range` of the allocation, as the last read left them;
    /// empty for an empty range. A range past the allocation is a broken
    /// caller, refused by the slice bounds check.
    pub(crate) fn held_bytes(&self, range: std::ops::Range<usize>) -> &[u8] {
        if range.is_empty() {
            return &[];
        }
        match self.alloc {
            // Safety: the allocation holds `layout.size()` initialised bytes
            // (zeroed at allocation, overwritten only by reads), borrowed
            // shared through `&self`.
            Some((ptr, layout)) => {
                let all = unsafe { std::slice::from_raw_parts(ptr.as_ptr(), layout.size()) };
                &all[range]
            }
            None => &[][range],
        }
    }

    fn free(&mut self) {
        if let Some((ptr, layout)) = self.alloc.take() {
            // Safety: allocated with this layout by `alloc_aligned_zeroed`.
            unsafe { alloc::dealloc(ptr.as_ptr(), layout) };
        }
    }

    /// The first `len` bytes, growing the allocation to hold them. A growth
    /// frees the old allocation before making the new one, so the two are
    /// never held at once (the read overwrites what it needs).
    fn slice_mut(&mut self, len: usize) -> io::Result<&mut [u8]> {
        if self.held() < len {
            self.free();
            self.alloc = Some(crate::direct_io::alloc_aligned_zeroed(len, self.align)?);
        }
        match self.alloc {
            // Safety: the allocation holds at least `len` zeroed (so
            // initialised) bytes, exclusively owned through `&mut self`.
            Some((ptr, _)) => Ok(unsafe { std::slice::from_raw_parts_mut(ptr.as_ptr(), len) }),
            // Only `len == 0` leaves nothing allocated.
            None => Ok(&mut []),
        }
    }
}

// Safety: the scratch exclusively owns its allocation (no alias of the
// pointer leaves it except borrows tied to `&self`/`&mut self`), every
// mutation goes through `&mut self`, and freeing it on another thread than
// the one that allocated it is allowed by the global allocator. So moving it
// to a worker thread is sound; it stays `!Sync`, and `DirectPositional`'s
// `RefCell` keeps that type single-threaded on its own.
unsafe impl Send for AlignedScratch {}

impl Drop for AlignedScratch {
    fn drop(&mut self) {
        self.free();
    }
}

/// Fill `out` exactly with the bytes at `offset`, through `pread` calls that
/// each keep `scratch`'s alignment (a power of two) in file offset, buffer
/// address and length, as `O_DIRECT` requires.
///
/// The bytes are read over the enclosing aligned span into `scratch` (whose
/// allocations keep that alignment) and only the requested part is copied
/// out. The read stops as soon as the requested bytes are present: the
/// span's padding exists to make the calls legal, so a range ending at the
/// file's end inside an aligned block is a complete read. A short transfer is
/// not taken for the end of the file: the next call is rebased to the aligned
/// offset at or below the bytes still missing, re-reading at most one partial
/// block, so a filesystem whose real alignment is finer than `align` and
/// returns a count that is not a multiple of it is still read to the end.
/// A call that delivers nothing, or nothing past what is already held, ends
/// the read with `UnexpectedEof` (the kind `FileExt::read_exact_at` gives a
/// short file); because every other call adds bytes, the loop terminates.
/// `Interrupted` is retried. `pread(buf, at)` is the raw positional read,
/// injected so tests can drive any sequence of transfers.
pub(crate) fn read_aligned(
    out: &mut [u8],
    offset: u64,
    scratch: &mut AlignedScratch,
    pread: impl FnMut(&mut [u8], u64) -> io::Result<usize>,
) -> io::Result<()> {
    if out.is_empty() {
        return Ok(());
    }
    let read = read_aligned_in(out.len(), offset, scratch, pread)?;
    out.copy_from_slice(read);
    Ok(())
}

/// [`read_aligned`] without the copy out: the `len` bytes at `offset`,
/// borrowed from `scratch` where the aligned read left them. Same reads,
/// same termination, same errors.
pub(crate) fn read_aligned_in(
    len: usize,
    offset: u64,
    scratch: &mut AlignedScratch,
    mut pread: impl FnMut(&mut [u8], u64) -> io::Result<usize>,
) -> io::Result<&[u8]> {
    if len == 0 {
        return Ok(&[]);
    }
    // A power of two, checked once in `AlignedScratch::new`.
    let align = scratch.align;
    let overflow = || io::Error::new(io::ErrorKind::InvalidInput, "direct read range overflows");
    let align64 = u64::try_from(align).map_err(|_| overflow())?;
    let start = offset & !(align64 - 1);
    // offset - start < align, a usize.
    let lead = usize::try_from(offset - start).map_err(|_| overflow())?;
    let need = lead.checked_add(len).ok_or_else(overflow)?;
    let span = need
        .checked_add(align - 1)
        .map(|n| n & !(align - 1))
        .ok_or_else(overflow)?;
    start
        .checked_add(u64::try_from(span).map_err(|_| overflow())?)
        .ok_or_else(overflow)?;
    let buf = scratch.slice_mut(span)?;
    let mut have = 0_usize;
    while have < need {
        let base = have & !(align - 1);
        // base < span, so start + base was checked above.
        let at = start + base as u64;
        let n = match pread(&mut buf[base..span], at) {
            Ok(n) => n.min(span - base),
            Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
            Err(e) => return Err(e),
        };
        if n == 0 || base + n <= have {
            return Err(io::Error::new(
                io::ErrorKind::UnexpectedEof,
                "direct read ended short of the requested bytes",
            ));
        }
        have = base + n;
    }
    Ok(&buf[lead..need])
}

/// Append the `len` bytes of `file` at `offset` to `out`, read through
/// `scratch` ([`read_aligned_in`]). A failure leaves `out` as it was.
pub(crate) fn append_aligned(
    file: &File,
    len: usize,
    offset: u64,
    scratch: &mut AlignedScratch,
    out: &mut Vec<u8>,
) -> io::Result<()> {
    use std::os::unix::fs::FileExt as _;
    read_aligned_in(len, offset, scratch, |dst, at| file.read_at(dst, at))
        .map(|bytes| out.extend_from_slice(bytes))
}

/// An `O_DIRECT` file read by position: any byte range at any offset, read
/// through [`read_aligned`] at the file's direct I/O alignment. The aligned
/// scratch it reads into sits behind a `RefCell`, so a read takes `&self` as
/// a buffered `pread` does; the price is that this type, and anything sharing
/// it through an `Arc`, stays on the thread that made it.
pub(crate) struct DirectPositional {
    file: std::sync::Arc<File>,
    /// The file's direct I/O alignment, for reads through another scratch.
    align: usize,
    /// Owns the file's direct I/O alignment too.
    scratch: RefCell<AlignedScratch>,
    /// The invocation the scratch's releases count into.
    permit: crate::host::Permit,
}

impl DirectPositional {
    /// `file`, opened `O_DIRECT` by `crate::direct_io` with the alignment
    /// `align` it reported, read for `invocation`.
    pub(crate) fn new(file: File, align: usize, invocation: &crate::host::Recorder) -> Self {
        Self::shared(std::sync::Arc::new(file), align, invocation)
    }

    /// [`Self::new`] over a file other readers share, each with its own
    /// scratch (a positional-mode walk and its speculative helpers).
    pub(crate) fn shared(
        file: std::sync::Arc<File>,
        align: usize,
        invocation: &crate::host::Recorder,
    ) -> Self {
        Self {
            file,
            align,
            scratch: RefCell::new(AlignedScratch::new(align)),
            permit: invocation.permit(),
        }
    }

    /// The `O_DIRECT` file itself.
    pub(crate) fn file(&self) -> &File {
        &self.file
    }

    /// The file's direct I/O alignment (a power of two).
    pub(crate) fn align(&self) -> usize {
        self.align
    }

    /// Fill `buf` exactly with the bytes at `offset`; `UnexpectedEof` when
    /// the file ends first. The bytes are copied out of the aligned scratch,
    /// so the scratch follows the read buffers' retention limit after every
    /// read, failed ones included: a large read does not pin its span here
    /// for the rest of the walk. This serves the walker's header probes and
    /// windows; payload reads into a `ReadBuf` go through
    /// `Positional::read_into`, which lends them from the buffer's own
    /// aligned scratch instead of copying.
    pub(crate) fn read_exact_at(&self, buf: &mut [u8], offset: u64) -> io::Result<()> {
        use std::os::unix::fs::FileExt as _;
        let mut scratch = self.scratch.borrow_mut();
        let read = read_aligned(buf, offset, &mut scratch, |dst, at| {
            self.file.read_at(dst, at)
        });
        scratch.release_outlier(&self.permit);
        read
    }

    /// [`Self::read_exact_at`], appending the `len` bytes to `out`, which a
    /// failure leaves as it was.
    pub(crate) fn append_exact_at(
        &self,
        len: usize,
        offset: u64,
        out: &mut Vec<u8>,
    ) -> io::Result<()> {
        let mut scratch = self.scratch.borrow_mut();
        let read = append_aligned(&self.file, len, offset, &mut scratch, out);
        scratch.release_outlier(&self.permit);
        read
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    const ALIGN: usize = crate::direct_io::DIO_ALIGN_FLOOR;

    /// A file of `len` bytes, byte `i` being `i % 251`, read by a fake
    /// `pread` that asserts every call is aligned and serves at most
    /// `chunks[k]` bytes on call `k` (the last entry repeating), or
    /// `Interrupted` for a zero entry.
    fn fake_read(
        len: usize,
        chunks: &[usize],
        offset: u64,
        want: usize,
    ) -> (io::Result<Vec<u8>>, usize) {
        let file: Vec<u8> = (0..len).map(|i| u8::try_from(i % 251).unwrap()).collect();
        let mut scratch = AlignedScratch::new(ALIGN);
        let mut out = vec![0xEE_u8; want];
        let mut calls = 0_usize;
        let result = read_aligned(&mut out, offset, &mut scratch, |dst, at| {
            assert_eq!(at % ALIGN as u64, 0, "unaligned offset {at}");
            assert_eq!(dst.as_ptr() as usize % ALIGN, 0, "unaligned buffer");
            assert_eq!(dst.len() % ALIGN, 0, "unaligned length {}", dst.len());
            let chunk = chunks[calls.min(chunks.len() - 1)];
            calls += 1;
            if chunk == 0 {
                return Err(io::Error::from(io::ErrorKind::Interrupted));
            }
            let at = usize::try_from(at).unwrap();
            let avail = file.len().saturating_sub(at);
            let n = dst.len().min(avail).min(chunk);
            if n > 0 {
                dst[..n].copy_from_slice(&file[at..at + n]);
            }
            Ok(n)
        });
        let expect = (offset..offset + want as u64)
            .map(|i| u8::try_from(i % 251).unwrap())
            .collect::<Vec<_>>();
        (
            result.map(|()| {
                assert_eq!(out, expect, "wrong bytes copied out");
                out
            }),
            calls,
        )
    }

    #[test]
    fn a_read_returns_exactly_the_requested_bytes() {
        let big = usize::MAX;
        // Zero length: no call at all.
        assert_eq!(fake_read(100, &[big], 7, 0).1, 0);
        for (offset, want) in [
            (0, 1),
            (1, 10),
            (ALIGN as u64 - 1, 2),
            (ALIGN as u64, ALIGN),
            (100, 3 * ALIGN + 17),
        ] {
            let (r, calls) = fake_read(8 * ALIGN, &[big], offset, want);
            r.unwrap_or_else(|e| panic!("{offset}+{want}: {e}"));
            assert_eq!(calls, 1, "{offset}+{want}");
        }
    }

    #[test]
    fn a_range_ending_at_the_file_end_inside_a_block_is_complete() {
        let len = 2 * ALIGN + 300;
        // Ends exactly at EOF, mid block; and an exact aligned EOF.
        fake_read(len, &[usize::MAX], 50, len - 50).0.unwrap();
        fake_read(2 * ALIGN, &[usize::MAX], 10, 2 * ALIGN - 10)
            .0
            .unwrap();
    }

    #[test]
    fn a_range_past_the_file_end_is_unexpected_eof() {
        let len = 2 * ALIGN + 300;
        for (offset, want) in [(0, len + 1), (len as u64, 1), (len as u64 + 5000, 4)] {
            let err = fake_read(len, &[usize::MAX], offset, want).0.unwrap_err();
            assert_eq!(err.kind(), io::ErrorKind::UnexpectedEof, "{offset}+{want}");
        }
    }

    #[test]
    fn short_transfers_are_rebased_and_retried() {
        let len = 8 * ALIGN;
        // Aligned partial transfers, unaligned ones (a filesystem whose real
        // alignment is finer), interruptions, and one that already covers
        // the request before the padding is read.
        for chunks in [
            &[ALIGN][..],
            &[512, usize::MAX][..],
            &[ALIGN + 100, ALIGN][..],
            &[0, 0, 700, usize::MAX][..],
            &[300, 0, ALIGN][..],
        ] {
            fake_read(len, chunks, 123, 3 * ALIGN)
                .0
                .unwrap_or_else(|e| panic!("{chunks:?}: {e}"));
        }
        // The first transfer covers the requested bytes: no second call for
        // the rest of the span.
        let (r, calls) = fake_read(len, &[ALIGN, 0], 10, 100);
        r.unwrap();
        assert_eq!(calls, 1);
    }

    #[test]
    fn a_range_whose_span_overflows_is_refused_before_any_read() {
        let mut scratch = AlignedScratch::new(ALIGN);
        for offset in [u64::MAX - 1, u64::MAX - ALIGN as u64 + 2] {
            let mut out = [0_u8; 4];
            let err = read_aligned(&mut out, offset, &mut scratch, |_, _| {
                panic!("a read was issued for an overflowing range")
            })
            .unwrap_err();
            assert_eq!(err.kind(), io::ErrorKind::InvalidInput, "{offset}");
        }
    }

    #[test]
    fn a_transfer_that_adds_nothing_ends_the_read() {
        // Every call returns only bytes already held: no progress, so the
        // read fails rather than looping.
        let (r, calls) = fake_read(8 * ALIGN, &[ALIGN + 10, 10], 0, 3 * ALIGN);
        assert_eq!(r.unwrap_err().kind(), io::ErrorKind::UnexpectedEof);
        assert_eq!(calls, 2);
    }

    #[test]
    fn a_real_direct_file_reads_like_a_buffered_one() {
        let dir = crate::path_guard::tests::scratch();
        let path = dir.path().join("positional.bin");
        let bytes: Vec<u8> = (0..3 * ALIGN + 777)
            .map(|i| u8::try_from(i % 253).unwrap())
            .collect();
        std::fs::write(&path, &bytes).unwrap();
        // The typed direct-io refusal skips, announced; any other failure,
        // a refusal labelled for another feature included, fails.
        let (file, align) = match crate::direct_io::open_for_read(&path) {
            Ok(opened) => opened,
            Err(e) if crate::test_support::is_direct_io_refusal(&e) => {
                crate::test_support::skip(format!("O_DIRECT not supported: {e}"));
                return;
            }
            Err(e) => panic!("{e}"),
        };
        let call = crate::host::Call::detached();
        let reader = DirectPositional::new(file, align, &call);
        for (offset, want) in [(0, 1), (5, 4000), (4095, 2), (100, bytes.len() - 100)] {
            let mut out = vec![0_u8; want];
            reader.read_exact_at(&mut out, offset as u64).unwrap();
            assert_eq!(out, bytes[offset..offset + want], "{offset}+{want}");
        }
        let mut out = vec![0_u8; 10];
        let err = reader
            .read_exact_at(&mut out, bytes.len() as u64 - 5)
            .unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::UnexpectedEof);
        // An append lands after what the buffer held, or leaves it.
        let mut out = b"held".to_vec();
        reader.append_exact_at(4000, 5, &mut out).unwrap();
        assert_eq!(&out[..4], b"held");
        assert_eq!(&out[4..], &bytes[5..4005]);
        let err = reader
            .append_exact_at(10, bytes.len() as u64 - 5, &mut out)
            .unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::UnexpectedEof);
        assert_eq!(out.len(), 4004);
        // A file truncated after open fails the bytes it lost.
        std::fs::OpenOptions::new()
            .write(true)
            .open(&path)
            .unwrap()
            .set_len(ALIGN as u64)
            .unwrap();
        let mut out = vec![0_u8; 10];
        let err = reader
            .read_exact_at(&mut out, ALIGN as u64 + 1)
            .unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::UnexpectedEof);
    }
}
