//! Leased `O_DIRECT` input extents: frame bodies handed to workers straight
//! out of the aligned storage the kernel read them into.
//!
//! [`DirectExtents`] is a frame source for a front-to-back walk
//! ([`Frames::next_leased`](crate::read::frame::Frames::next_leased)). It
//! reads the input with aligned positional reads into extents: aligned
//! allocations owned by an [`ExtentPool`] and shared by reference count. A
//! frame body that lies whole in the current extent is returned as a
//! `Bytes` lease over exactly its bytes, so it is never copied; the extent
//! goes back to the pool when the source has moved on and the last lease is
//! dropped. Prefix and header bytes are still copied out (into the walk's
//! header buffer), as `DirectReader` delivers them.
//!
//! # Ranges
//!
//! Three positions describe the source, all absolute file offsets: `base`,
//! the aligned offset the current window's storage starts at; `cursor`,
//! the logical read position (every byte below it has been delivered); and
//! `valid_end`, the physical frontier (every byte below it was read and
//! keeps the value first read, so it never moves backward). `base <= cursor
//! <= valid_end <= base + capacity`. A lease covers delivered bytes, below
//! `cursor`; a read writes only at or past `valid_end`. That disjointness
//! is the whole soundness argument for leases being read on worker threads
//! while the source writes the same allocation (see [`Extent`]).
//!
//! # Extent switches
//!
//! Before gathering `need` bytes the source reserves them: when the current
//! extent cannot hold `[cursor, cursor + need)`, it switches once to a new
//! extent based at `cursor` rounded down to the alignment, sized to the
//! larger of the pool's extent size and the need, and copies the unread
//! bytes `[cursor, valid_end)` over. It never switches again while
//! gathering that need, so a body never straddles two extents. The unread
//! tail is shorter than one transfer: reads happen only while short of a
//! need, and each adds at most one transfer.
//!
//! # Short transfers
//!
//! A transfer that stops at an aligned offset continues in place. One that
//! stops unaligned (a filesystem whose real alignment is finer than the one
//! used, or the final partial block of a regular file) leaves `valid_end`
//! where no direct read can start, so the next read goes into a bounce
//! buffer at the aligned offset below it and only the bytes past
//! `valid_end` are copied into the extent: the bytes already read keep the
//! values first observed. A transfer adding nothing past `valid_end` is the
//! end of the input, as for `DirectReader`, as is the refill cutoff at the
//! length a regular file had at open.
//!
//! # Admission
//!
//! The pool charges every extent it has allocated, held or cached, against
//! a byte cap. Cat shares one pool across its inputs, so queued writer
//! leases stay charged when the walk opens the next file. A switch whose
//! extent the cap refuses never waits for a
//! lease to be released (the walk runs on the thread that folds results,
//! and a result may own a lease, so waiting there could deadlock); the
//! unread bytes move into the source's bounce buffer instead, which then
//! serves reads as `DirectReader`'s buffer does and frame bodies are copied
//! out of it. The next body tries admission again.
//!
//! Cancellation is not checked here: the frame walk checks it before every
//! header, so a frame whose header was read is finished, as on every source.

use std::alloc::{self, Layout};
use std::fs::File;
use std::io;
use std::path::Path;
use std::ptr::NonNull;
use std::sync::atomic::Ordering::Relaxed;
use std::sync::{Arc, Mutex, PoisonError, Weak};

use bytes::Bytes;

use crate::error::Result;
use crate::tunables::{DIRECT_EXTENT_BYTES, DIRECT_EXTENT_CAP_BYTES, IO_BUF_BYTES};

/// The raw positional read every transfer issues. Injected so tests can
/// drive any sequence of transfers.
fn pread_file(file: &File, buf: &mut [u8], offset: u64) -> io::Result<usize> {
    use std::os::unix::fs::FileExt as _;
    file.read_at(buf, offset)
}

/// `x` rounded down to `align`, a power of two.
const fn floor_align(x: u64, align: usize) -> u64 {
    x & !(align as u64 - 1)
}

/// A distance between two positions of one window, which never exceeds the
/// window's capacity (a `usize`).
#[allow(clippy::cast_possible_truncation)]
const fn span(from: u64, to: u64) -> usize {
    (to - from) as usize
}

// ---------------------------------------------------------------------------
// Extent and pool
// ---------------------------------------------------------------------------

/// One aligned allocation, zeroed once when allocated (so any range of it
/// is initialised and can be handed to `pread` as a slice), shared between
/// the source and the leases over it.
///
/// No method hands out a reference to the whole allocation. Leases read
/// exactly their own range; the source writes exactly a read's destination
/// range, through the private [`Self::dest`], which only this module can
/// call.
struct Extent {
    ptr: NonNull<u8>,
    layout: Layout,
    pool: Weak<ExtentPool>,
}

// Safety: an `Extent` is an owned allocation. Shared access is to disjoint
// ranges only: every shared slice (`bytes`) covers bytes already read and
// never written again, and the one mutable slice (`dest`, called only by the
// `DirectExtents` that holds the extent as its current window, on its own
// thread) covers bytes at or past that source's `valid_end`, which no shared
// slice reaches. Freeing on another thread is allowed by the allocator.
unsafe impl Send for Extent {}
// Safety: as for `Send`; `&Extent` exposes reads of published ranges only
// outside this module.
unsafe impl Sync for Extent {}

impl Extent {
    fn capacity(&self) -> usize {
        self.layout.size()
    }

    /// The bytes at `[start, start + len)`. Callers pass only ranges that
    /// were read and are never written again (below the source's
    /// `valid_end`); the bound is checked in release.
    fn bytes(&self, start: usize, len: usize) -> &[u8] {
        assert!(
            start
                .checked_add(len)
                .is_some_and(|end| end <= self.capacity()),
            "extent read out of bounds"
        );
        // Safety: in bounds (checked), initialised (zeroed at allocation),
        // and no mutable slice overlaps it (see the type's safety comment).
        unsafe { std::slice::from_raw_parts(self.ptr.as_ptr().add(start), len) }
    }

    /// The destination of one read: `[start, start + len)`, which must lie
    /// at or past the owning source's `valid_end` so no lease overlaps it.
    #[allow(clippy::mut_from_ref)]
    fn dest(&self, start: usize, len: usize) -> &mut [u8] {
        assert!(
            start
                .checked_add(len)
                .is_some_and(|end| end <= self.capacity()),
            "extent write out of bounds"
        );
        // Safety: in bounds (checked) and initialised; only the source whose
        // current window this is calls it, for a range past every delivered
        // byte, and it holds the slice only for the duration of one read or
        // copy, so no other slice of the range exists meanwhile.
        unsafe { std::slice::from_raw_parts_mut(self.ptr.as_ptr().add(start), len) }
    }
}

impl Drop for Extent {
    fn drop(&mut self) {
        match self.pool.upgrade() {
            Some(pool) => pool.give_back(self.ptr, self.layout),
            // Safety: allocated with this layout by the pool, which is gone.
            None => unsafe { alloc::dealloc(self.ptr.as_ptr(), self.layout) },
        }
    }
}

/// A lease over `[start, start + len)` of an extent: the owner of a body's
/// `Bytes`.
struct Lease {
    extent: Arc<Extent>,
    start: usize,
    len: usize,
}

impl AsRef<[u8]> for Lease {
    fn as_ref(&self) -> &[u8] {
        self.extent.bytes(self.start, self.len)
    }
}

/// A cached free allocation of the pool's extent size.
struct FreeExtent(NonNull<u8>, Layout);

// Safety: an owned allocation no one else references.
unsafe impl Send for FreeExtent {}

struct PoolState {
    free: Vec<FreeExtent>,
    /// Bytes of every live allocation, held or cached.
    charged: usize,
    high_water: usize,
}

/// The allocations shared by one or more sequential sources, charged against a byte cap.
/// Extents of exactly `extent_bytes` are cached on release and reused (they
/// are zeroed once, at allocation); larger ones, sized to one large frame,
/// are freed.
pub(crate) struct ExtentPool {
    extent_bytes: usize,
    cap: usize,
    state: Mutex<PoolState>,
}

impl ExtentPool {
    pub(crate) fn for_walk() -> Arc<Self> {
        Self::new(DIRECT_EXTENT_BYTES, DIRECT_EXTENT_CAP_BYTES)
    }
    fn new(extent_bytes: usize, cap: usize) -> Arc<Self> {
        Arc::new(Self {
            extent_bytes,
            cap,
            state: Mutex::new(PoolState {
                free: Vec::new(),
                charged: 0,
                high_water: 0,
            }),
        })
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, PoolState> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn layout(size: usize, align: usize) -> io::Result<Layout> {
        Layout::from_size_align(size, align)
            .map_err(|e| io::Error::new(io::ErrorKind::InvalidInput, e))
    }

    /// An extent of `size` bytes (a multiple of the alignment), or `None`
    /// when the cap refuses it after every cached allocation that cannot
    /// serve it has been freed. Never waits.
    fn admit(self: &Arc<Self>, size: usize, align: usize) -> io::Result<Option<Arc<Extent>>> {
        let layout = Self::layout(size, align)?;
        let mut state = self.lock();
        if size == self.extent_bytes
            && let Some(index) = state.free.iter().rposition(|slot| slot.1.align() >= align)
        {
            let FreeExtent(ptr, layout) = state.free.swap_remove(index);
            return Ok(Some(self.extent(ptr, layout)));
        }
        while state.charged.saturating_add(size) > self.cap {
            let Some(FreeExtent(ptr, freed_layout)) = state.free.pop() else {
                return Ok(None);
            };
            // Safety: the cache retains the original allocation layout.
            unsafe { alloc::dealloc(ptr.as_ptr(), freed_layout) };
            state.charged -= self.extent_bytes;
        }
        let (ptr, layout) = crate::direct_io::alloc_aligned_zeroed(layout.size(), layout.align())?;
        state.charged += size;
        state.high_water = state.high_water.max(state.charged);
        Ok(Some(self.extent(ptr, layout)))
    }

    fn extent(self: &Arc<Self>, ptr: NonNull<u8>, layout: Layout) -> Arc<Extent> {
        Arc::new(Extent {
            ptr,
            layout,
            pool: Arc::downgrade(self),
        })
    }

    /// An extent's last reference is gone: cache an allocation of the
    /// extent size, free any other. The charge falls only when freed.
    fn give_back(&self, ptr: NonNull<u8>, layout: Layout) {
        let mut state = self.lock();
        if layout.size() == self.extent_bytes {
            state.free.push(FreeExtent(ptr, layout));
        } else {
            // Safety: allocated with this layout by `admit`.
            unsafe { alloc::dealloc(ptr.as_ptr(), layout) };
            state.charged -= layout.size();
        }
    }

    fn high_water(&self) -> usize {
        self.lock().high_water
    }
}

impl Drop for ExtentPool {
    fn drop(&mut self) {
        let state = self.state.get_mut().unwrap_or_else(PoisonError::into_inner);
        for FreeExtent(ptr, layout) in state.free.drain(..) {
            // Safety: each cached allocation retains its original layout.
            unsafe { alloc::dealloc(ptr.as_ptr(), layout) };
        }
    }
}

// ---------------------------------------------------------------------------
// Bounce buffer
// ---------------------------------------------------------------------------

/// The source's own aligned buffer: the staging area for a read that must
/// start below an unaligned `valid_end`, and the window itself while the pool
/// refuses an extent. Never leased.
struct Bounce {
    ptr: NonNull<u8>,
    layout: Layout,
}

// Safety: an owned allocation, reached only through `&self`/`&mut self`.
unsafe impl Send for Bounce {}

impl Bounce {
    fn new(size: usize, align: usize) -> io::Result<Self> {
        let (ptr, layout) = crate::direct_io::alloc_aligned_zeroed(size, align)?;
        Ok(Self { ptr, layout })
    }

    fn capacity(&self) -> usize {
        self.layout.size()
    }

    fn bytes(&self) -> &[u8] {
        // Safety: the allocation is `capacity` zeroed (so initialised) bytes.
        unsafe { std::slice::from_raw_parts(self.ptr.as_ptr(), self.capacity()) }
    }

    fn bytes_mut(&mut self) -> &mut [u8] {
        // Safety: as `bytes`, exclusively borrowed.
        unsafe { std::slice::from_raw_parts_mut(self.ptr.as_ptr(), self.capacity()) }
    }
}

impl Drop for Bounce {
    fn drop(&mut self) {
        // Safety: allocated with this layout in `new`.
        unsafe { alloc::dealloc(self.ptr.as_ptr(), self.layout) };
    }
}

// ---------------------------------------------------------------------------
// DirectExtents
// ---------------------------------------------------------------------------

/// Where the unread bytes live.
enum Window {
    /// A leasable extent.
    Extent(Arc<Extent>),
    /// The bounce buffer, while the pool refuses an extent.
    Bounce,
}

/// What one source did with the bytes it delivered as frame bodies, for the
/// direct-I/O counters.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct ExtentStats {
    /// Body bytes handed out as leases over an extent, uncopied.
    pub(crate) leased: u64,
    /// Body bytes copied out of the bounce buffer while the pool refused an
    /// extent.
    pub(crate) copied: u64,
    /// Read-but-undelivered bytes copied into a new window at a switch.
    pub(crate) tail_moved: u64,
}

/// A front-to-back `O_DIRECT` reader that leases frame bodies out of its
/// extents. See the module docs.
pub(crate) struct DirectExtents {
    file: File,
    align: usize,
    /// The refill cutoff, as `DirectReader`'s: the length at open for a
    /// regular file, unbounded otherwise.
    read_limit: u64,
    eof: bool,
    pool: Arc<ExtentPool>,
    bounce: Bounce,
    window: Window,
    base: u64,
    cursor: u64,
    valid_end: u64,
    stats: ExtentStats,
}

impl DirectExtents {
    /// A source over `file`, already opened `O_DIRECT` by `crate::direct_io`
    /// with the alignment `align` it reported; `path` names it in a failure.
    pub(crate) fn from_opened(file: File, align: usize, path: &Path) -> Result<Self> {
        Self::with_pool(file, align, path, ExtentPool::for_walk())
    }

    pub(crate) fn with_pool(
        file: File,
        align: usize,
        path: &Path,
        pool: Arc<ExtentPool>,
    ) -> Result<Self> {
        let metadata = file.metadata().map_err(|e| {
            crate::Error::from(e).context(format!("failed to stat {}", path.display()))
        })?;
        let read_limit = if metadata.is_file() {
            metadata.len()
        } else {
            u64::MAX
        };
        // Two transfers: a moved tail (under one transfer) plus the aligned
        // lead below it fits whenever the pool refuses an extent.
        let bounce = Bounce::new(2 * IO_BUF_BYTES, align)?;
        Ok(Self {
            file,
            align,
            read_limit,
            eof: false,
            pool,
            bounce,
            window: Window::Bounce,
            base: 0,
            cursor: 0,
            valid_end: 0,
            stats: ExtentStats::default(),
        })
    }

    /// What this source has delivered so far.
    #[cfg(test)]
    fn stats(&self) -> ExtentStats {
        self.stats
    }

    /// Add this source's totals to `invocation`'s direct-I/O counters.
    pub(crate) fn record(&self, invocation: &crate::host::Invocation) {
        let Ok(call) = invocation.call() else {
            return;
        };
        let metrics = &call.metrics().direct_io;
        metrics
            .extent_leased_bytes
            .fetch_add(self.stats.leased, Relaxed);
        metrics
            .extent_copied_body_bytes
            .fetch_add(self.stats.copied, Relaxed);
        metrics
            .extent_tail_move_bytes
            .fetch_add(self.stats.tail_moved, Relaxed);
        crate::counters::record_max(
            &metrics.extent_bytes_high_water,
            self.pool.high_water() as u64,
        );
    }

    fn unread(&self) -> usize {
        span(self.cursor, self.valid_end)
    }

    /// The window's bytes at `[at, at + len)`, absolute; read bytes only.
    fn window_bytes(&self, at: u64, len: usize) -> &[u8] {
        let off = span(self.base, at);
        match &self.window {
            Window::Extent(extent) => extent.bytes(off, len),
            Window::Bounce => &self.bounce.bytes()[off..off + len],
        }
    }

    /// Make room for `[cursor, cursor + need)` in one window. In an extent
    /// that holds it, nothing moves; otherwise the pool is asked for a new
    /// extent and the unread bytes move into it, or, refused, into the
    /// bounce buffer. Returns the extent when the window is now one.
    fn reserve(&mut self, need: usize) -> io::Result<Option<Arc<Extent>>> {
        if let Window::Extent(extent) = &self.window
            && self.cursor + need as u64 <= self.base + extent.capacity() as u64
        {
            return Ok(Some(Arc::clone(extent)));
        }
        let new_base = floor_align(self.cursor, self.align);
        let lead = span(new_base, self.cursor);
        let wanted =
            crate::direct_io::round_up(lead + need, self.align).max(self.pool.extent_bytes);
        match self.pool.admit(wanted, self.align)? {
            Some(extent) => {
                let unread = self.unread();
                if unread > 0 {
                    let from = self.window_bytes(self.cursor, unread);
                    extent.dest(lead, unread).copy_from_slice(from);
                    self.stats.tail_moved += unread as u64;
                }
                self.window = Window::Extent(Arc::clone(&extent));
                self.base = new_base;
                Ok(Some(extent))
            }
            None => {
                if let Window::Extent(extent) = &self.window {
                    let unread = self.unread();
                    assert!(
                        lead + unread <= self.bounce.capacity(),
                        "a moved tail is under one transfer"
                    );
                    let from = extent.bytes(span(self.base, self.cursor), unread);
                    self.bounce.bytes_mut()[lead..lead + unread].copy_from_slice(from);
                    self.stats.tail_moved += unread as u64;
                    self.window = Window::Bounce;
                    self.base = new_base;
                }
                Ok(None)
            }
        }
    }

    /// One read into `extent`, the current window, past `valid_end`,
    /// retrying `Interrupted`. Returns the bytes it added; 0 latches the end
    /// of the input. The caller has reserved room: `valid_end` is below the
    /// extent's end.
    fn refill_extent<P>(&mut self, extent: &Extent, pread: &mut P) -> io::Result<usize>
    where
        P: FnMut(&File, &mut [u8], u64) -> io::Result<usize>,
    {
        loop {
            if self.eof {
                return Ok(0);
            }
            if self.valid_end >= self.read_limit {
                self.eof = true;
                return Ok(0);
            }
            let at = floor_align(self.valid_end, self.align);
            let lead = span(at, self.valid_end);
            let dest_off = span(self.base, at);
            let len = (extent.capacity() - dest_off).min(IO_BUF_BYTES);
            let result = if lead == 0 {
                pread(&self.file, extent.dest(dest_off, len), at)
            } else {
                pread(&self.file, &mut self.bounce.bytes_mut()[..len], at)
            };
            let got = match result {
                Ok(n) => n.min(len),
                Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
                Err(e) => return Err(e),
            };
            if got <= lead {
                self.eof = true;
                return Ok(0);
            }
            if lead > 0 {
                // Only the bytes past the frontier: those below it keep the
                // values first read.
                extent
                    .dest(dest_off + lead, got - lead)
                    .copy_from_slice(&self.bounce.bytes()[lead..got]);
            }
            self.valid_end = at + got as u64;
            return Ok(got - lead);
        }
    }

    /// Refill the bounce window once every byte in it is delivered, as
    /// `DirectReader::fill_with` does. Returns the bytes added; 0 latches the
    /// end of the input.
    fn refill_bounce<P>(&mut self, pread: &mut P) -> io::Result<usize>
    where
        P: FnMut(&File, &mut [u8], u64) -> io::Result<usize>,
    {
        assert_eq!(
            self.cursor, self.valid_end,
            "bounce refill with undelivered bytes"
        );
        loop {
            if self.eof {
                return Ok(0);
            }
            if self.valid_end >= self.read_limit {
                self.eof = true;
                return Ok(0);
            }
            let at = floor_align(self.valid_end, self.align);
            let lead = span(at, self.valid_end);
            let got = match pread(&self.file, &mut self.bounce.bytes_mut()[..IO_BUF_BYTES], at) {
                Ok(n) => n.min(IO_BUF_BYTES),
                Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
                Err(e) => return Err(e),
            };
            if got <= lead {
                self.eof = true;
                return Ok(0);
            }
            self.base = at;
            self.valid_end = at + got as u64;
            return Ok(got - lead);
        }
    }

    /// Read until `need` bytes past `cursor` are in the extent window or
    /// the input ends; returns how many are (at most `need`).
    fn gather<P>(&mut self, extent: &Extent, need: usize, pread: &mut P) -> io::Result<usize>
    where
        P: FnMut(&File, &mut [u8], u64) -> io::Result<usize>,
    {
        while self.unread() < need {
            if self.refill_extent(extent, pread)? == 0 {
                break;
            }
        }
        Ok(self.unread().min(need))
    }

    /// Deliver up to `n` bytes through `sink`, as reads that stop short only
    /// at the end of the input; returns the bytes delivered.
    fn deliver<P>(
        &mut self,
        n: usize,
        pread: &mut P,
        mut sink: impl FnMut(&[u8]),
    ) -> io::Result<usize>
    where
        P: FnMut(&File, &mut [u8], u64) -> io::Result<usize>,
    {
        if let Some(extent) = self.reserve(n)? {
            let got = self.gather(&extent, n, pread)?;
            sink(self.window_bytes(self.cursor, got));
            self.cursor += got as u64;
            return Ok(got);
        }
        let mut delivered = 0;
        while delivered < n {
            if self.unread() == 0 && self.refill_bounce(pread)? == 0 {
                break;
            }
            let take = (n - delivered).min(self.unread());
            sink(self.window_bytes(self.cursor, take));
            self.cursor += take as u64;
            delivered += take;
        }
        Ok(delivered)
    }

    fn fill_with<P>(&mut self, buf: &mut [u8], pread: &mut P) -> io::Result<usize>
    where
        P: FnMut(&File, &mut [u8], u64) -> io::Result<usize>,
    {
        let mut at = 0;
        self.deliver(buf.len(), pread, |bytes| {
            buf[at..at + bytes.len()].copy_from_slice(bytes);
            at += bytes.len();
        })
    }

    fn append_with<P>(&mut self, n: usize, out: &mut Vec<u8>, pread: &mut P) -> io::Result<usize>
    where
        P: FnMut(&File, &mut [u8], u64) -> io::Result<usize>,
    {
        out.reserve(n);
        self.deliver(n, pread, |bytes| out.extend_from_slice(bytes))
    }

    /// Up to `n` bytes as one `Bytes`, short only at the end of the input:
    /// a lease over the extent when the pool admits one, else a copy.
    fn lease_with<P>(&mut self, n: usize, pread: &mut P) -> io::Result<(Bytes, usize)>
    where
        P: FnMut(&File, &mut [u8], u64) -> io::Result<usize>,
    {
        if let Some(extent) = self.reserve(n)? {
            let got = self.gather(&extent, n, pread)?;
            let capacity = extent.capacity();
            let lease = Lease {
                extent,
                start: span(self.base, self.cursor),
                len: got,
            };
            self.cursor += got as u64;
            self.stats.leased += got as u64;
            return Ok((Bytes::from_owner(lease), capacity));
        }
        let mut body = Vec::with_capacity(n);
        let got = self.append_with(n, &mut body, pread)?;
        self.stats.copied += got as u64;
        let capacity = body.capacity();
        Ok((Bytes::from(body), capacity))
    }
}

impl crate::read::frame::FrameSource for DirectExtents {
    fn fill(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        self.fill_with(buf, &mut pread_file)
    }

    fn append(&mut self, n: usize, out: &mut Vec<u8>) -> io::Result<usize> {
        self.append_with(n, out, &mut pread_file)
    }
}

impl crate::read::frame::LeaseSource for DirectExtents {
    fn lease(&mut self, n: usize) -> io::Result<(Bytes, usize)> {
        self.lease_with(n, &mut pread_file)
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    const ALIGN: usize = 4096;

    /// A file of bytes `i % 251` served by a fake `pread` that asserts each
    /// call is aligned and returns at most `chunks[k]` bytes on call `k`
    /// (the last entry repeating), or `Interrupted` for a zero entry.
    struct FakeFile {
        data: Vec<u8>,
        chunks: Vec<usize>,
        calls: usize,
    }

    impl FakeFile {
        fn pread(&mut self, dst: &mut [u8], at: u64) -> io::Result<usize> {
            assert_eq!(at % ALIGN as u64, 0, "unaligned offset {at}");
            assert_eq!(dst.as_ptr() as usize % ALIGN, 0, "unaligned buffer");
            assert_eq!(dst.len() % ALIGN, 0, "unaligned length {}", dst.len());
            let chunk = self.chunks[self.calls.min(self.chunks.len() - 1)];
            self.calls += 1;
            if chunk == 0 {
                return Err(io::Error::from(io::ErrorKind::Interrupted));
            }
            let at =
                usize::try_from(at).map_err(|_| io::Error::from(io::ErrorKind::InvalidInput))?;
            let avail = self.data.len().saturating_sub(at);
            let n = dst.len().min(avail).min(chunk);
            if n > 0 {
                dst[..n].copy_from_slice(&self.data[at..at + n]);
            }
            Ok(n)
        }
    }

    struct Harness {
        _dir: pbfhogg_test_scratch::TestScratch,
        source: DirectExtents,
        fake: FakeFile,
    }

    impl Harness {
        fn new(len: usize, chunks: &[usize], extent: usize, cap: usize) -> Self {
            let dir = crate::path_guard::tests::scratch();
            let path = dir.path().join("extents.bin");
            let data: Vec<u8> = (0..len).map(|i| u8::try_from(i % 251).unwrap()).collect();
            std::fs::write(&path, &data).unwrap();
            let file = File::open(&path).unwrap();
            let pool = ExtentPool::new(extent, cap);
            let source = DirectExtents::with_pool(file, ALIGN, &path, pool).unwrap();
            Self {
                _dir: dir,
                source,
                fake: FakeFile {
                    data,
                    chunks: chunks.to_vec(),
                    calls: 0,
                },
            }
        }

        fn lease(&mut self, n: usize) -> Bytes {
            let fake = &mut self.fake;
            self.source
                .lease_with(n, &mut |_: &File, dst: &mut [u8], at| fake.pread(dst, at))
                .unwrap()
                .0
        }

        fn append(&mut self, n: usize) -> Vec<u8> {
            let fake = &mut self.fake;
            let mut out = Vec::new();
            self.source
                .append_with(n, &mut out, &mut |_: &File, dst: &mut [u8], at| {
                    fake.pread(dst, at)
                })
                .unwrap();
            out
        }

        fn expected(&self, from: usize, len: usize) -> &[u8] {
            &self.fake.data[from..from + len]
        }
    }

    /// Alternate small copied reads with leased bodies of `sizes`, checking
    /// every byte against the file and holding every lease to the end.
    fn walk(h: &mut Harness, sizes: &[usize]) -> Vec<Bytes> {
        let mut at = 0;
        let mut held = Vec::new();
        for &size in sizes {
            let head = h.append(7);
            assert_eq!(head, h.expected(at, 7));
            at += 7;
            let body = h.lease(size);
            assert_eq!(&body[..], h.expected(at, size), "body at {at}");
            at += size;
            held.push(body);
        }
        held
    }

    #[test]
    fn bodies_are_leased_across_extent_switches() {
        let sizes = [5000, 70_000, 300_000, 9, 600_000, 123_456, 1];
        let len: usize = sizes.iter().map(|s| s + 7).sum();
        let mut h = Harness::new(len, &[usize::MAX], IO_BUF_BYTES, 64 << 20);
        let held = walk(&mut h, &sizes);
        let stats = h.source.stats();
        assert_eq!(stats.copied, 0);
        assert_eq!(stats.leased, sizes.iter().sum::<usize>() as u64);
        // A tail moved at a switch is under one transfer per switch.
        assert!(stats.tail_moved < (IO_BUF_BYTES * sizes.len()) as u64);
        // The leases outlive the source and the pool.
        drop(h);
        assert_eq!(held[4].len(), 600_000);
    }

    #[test]
    fn unaligned_short_transfers_keep_every_byte_and_the_copy_bounded() {
        // Every transfer stops unaligned: one block plus 512 bytes, so each
        // rebased read adds one block through the bounce buffer. A large
        // body gathers without moving its prefix between extents.
        let sizes = [2_000_000, 3, 40_000];
        let len: usize = sizes.iter().map(|s| s + 7).sum();
        let mut h = Harness::new(len, &[ALIGN + 512], 1 << 20, 64 << 20);
        walk(&mut h, &sizes);
        let stats = h.source.stats();
        assert_eq!(stats.copied, 0);
        assert!(stats.tail_moved < (3 * IO_BUF_BYTES) as u64, "{stats:?}");
    }

    #[test]
    fn interruptions_are_retried() {
        let sizes = [100_000, 300_000];
        let len: usize = sizes.iter().map(|s| s + 7).sum();
        let mut h = Harness::new(
            len,
            &[0, 8192, 0, 0, 20_000, 0, usize::MAX],
            IO_BUF_BYTES,
            64 << 20,
        );
        walk(&mut h, &sizes);
    }

    #[test]
    fn a_refused_extent_copies_through_the_bounce_buffer_and_loses_nothing() {
        // A cap below one extent: every body is a copy, and bytes read past
        // a body stay in the bounce window for the next header.
        let sizes = [5000, 700_000, 17, 300_000];
        let len: usize = sizes.iter().map(|s| s + 7).sum();
        let mut h = Harness::new(len, &[usize::MAX], IO_BUF_BYTES, 4096);
        walk(&mut h, &sizes);
        let stats = h.source.stats();
        assert_eq!(stats.leased, 0);
        assert_eq!(stats.copied, sizes.iter().sum::<usize>() as u64);
    }

    #[test]
    fn admission_resumes_once_leases_are_dropped() {
        // A cap of exactly one extent: while a lease holds it the next body
        // is copied; once dropped, the cached extent is reused.
        let extent = IO_BUF_BYTES;
        let len = 4 * extent;
        let mut h = Harness::new(len, &[usize::MAX], extent, extent);
        let first = h.lease(200_000);
        assert_eq!(&first[..], h.expected(0, 200_000));
        let second = h.lease(200_000);
        assert_eq!(&second[..], h.expected(200_000, 200_000));
        assert_eq!(h.source.stats().copied, 200_000);
        drop(first);
        drop(second);
        let third = h.lease(100_000);
        assert_eq!(&third[..], h.expected(400_000, 100_000));
        assert_eq!(h.source.stats().leased, 300_000);
    }

    #[test]
    fn a_body_past_the_end_is_short_and_the_end_is_sticky() {
        let mut h = Harness::new(10_000, &[usize::MAX], IO_BUF_BYTES, 64 << 20);
        let head = h.append(7);
        assert_eq!(head, h.expected(0, 7));
        let body = h.lease(20_000);
        assert_eq!(&body[..], h.expected(7, 10_000 - 7));
        assert!(h.lease(10).is_empty());
        assert!(h.append(4).is_empty());
    }

    #[test]
    fn a_file_ending_in_a_partial_block_reads_to_its_end() {
        // The last transfer is unaligned and reaches the length at open,
        // the refill cutoff, so the request past it is short.
        let len = 3 * ALIGN + 100;
        let mut h = Harness::new(len, &[usize::MAX], IO_BUF_BYTES, 64 << 20);
        let all = h.lease(len + 50);
        assert_eq!(&all[..], h.expected(0, len));
    }
}
