//! The sequential `O_DIRECT` input: extents read ahead of the consumer, and
//! frame bodies handed to workers straight out of the aligned storage the
//! kernel read them into.
//!
//! [`DirectExtents`] is the one front-to-back direct reader. It reads the
//! input with aligned positional reads into extents: aligned allocations
//! owned by an [`ExtentPool`] and shared by reference count. It comes in two
//! kinds:
//!
//! - A leasing source, for a front-to-back walk
//!   ([`Frames::next_leased`](crate::read::frame::Frames::next_leased)). A
//!   frame body that lies whole in one extent is returned as a `Bytes` lease
//!   over exactly its bytes, so it is never copied; the extent goes back to
//!   the pool when the source has moved on and the last lease is dropped.
//!   Prefix and header bytes are copied out (into the walk's header buffer).
//!   It reads ahead from its first byte.
//! - A copying stream ([`DirectExtents::stream`]), the direct
//!   `FileReader` under every other direct read: `BlobReader`,
//!   `ElementReader` and the raw-frame walks. Every byte is copied out, a
//!   skip reads and discards, and nothing is leased. It starts on the demand
//!   reader below, in its bounce buffer only, one transfer at a time, and
//!   starts reading ahead once its position passes
//!   `DIRECT_STREAM_READ_AHEAD_AFTER` at an aligned offset with nothing read
//!   and undelivered, so a header probe that ends in its first transfer
//!   starts no thread and reads only that transfer. Transfers that keep
//!   stopping unaligned never reach such an offset, and the demand reader
//!   serves the whole input. The demand reader keeps its drained bounce
//!   window for a later handoff. A start that cannot spawn a thread is not
//!   retried.
//!
//! # Read-ahead
//!
//! On a regular file the source reads ahead of the walk. Two worker threads
//! (`DIRECT_READ_AHEAD_WORKERS`), owned by the source and joined when it is
//! dropped, each fill one whole extent per transfer; the walk keeps
//! `DIRECT_READ_AHEAD_JOBS` extents issued and takes the replies in file
//! order. Throughput comes from the bytes in flight: one 256 KiB transfer at
//! a time on the walk's thread, or several narrow ones, ran the drive at
//! about half the rate whole-extent transfers reach, and a wide read on the
//! walk's own thread stalls dispatch for its duration. A job owns its extent
//! outright until its reply, and a published extent (a chunk) is never
//! written again, so leases and reads never share an allocation. A request
//! that spans two chunks is copied, which costs a body's bytes once per
//! extent boundary. Admission happens on the walk's thread and never waits,
//! as below.
//!
//! Read-ahead is speculative. Anything it cannot finish cleanly (a failed
//! transfer, a lost worker, an extent the pool will not grant when nothing
//! is issued, or a thread that cannot be spawned) ends it for the rest of
//! the source: the workers are stopped and joined, the chunks already
//! published are delivered, and the demand reader below serves every byte
//! from the first one read-ahead did not deliver. A read-ahead failure is
//! never reported itself; the demand reader reads the same bytes again and
//! reports what it finds, at the request that needs them. A prefix a wide
//! transfer returned before failing is kept, as any successful read is.
//! Only the end of the input ends read-ahead without a handoff. Teardown
//! stops each worker before its next transfer, so dropping the source waits
//! for at most the transfer each worker is in.
//!
//! The rest of this documentation describes the demand reader: one
//! transfer at a time, issued only while a request is short of bytes. It is
//! the whole source on a non-regular input. It delivers piece by piece, at
//! most one transfer per piece, so a failed transfer returns before any of
//! its bytes are delivered and the source's position is always the end of
//! what it delivered. A copying stream's demand reader never takes an
//! extent; the ranges, switches and admission below concern a leasing
//! source's.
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
//! tail after a successful request is shorter than one transfer: reads
//! happen only while short of a need, and each adds at most one transfer.
//! A failed lease can leave several transfers unread.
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
//! end of the input (a file that shrank after open reads as one ending
//! there), as is the refill cutoff at the length a regular file had at
//! open.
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
//! serves reads one transfer at a time, as a copying stream's demand reader
//! always does, and frame bodies are copied out of it. The next body tries
//! admission again. If an earlier failed lease left more unread bytes
//! than fit in the bounce window, a refused switch returns an I/O error
//! without moving the cursor or discarding those bytes.
//!
//! Cancellation is not checked here: the frame walk checks it before every
//! header, so a frame whose header was read is finished, as on every source.

use std::alloc::{self, Layout};
use std::collections::VecDeque;
use std::fs::File;
use std::io;
use std::path::Path;
use std::ptr::NonNull;
use std::sync::atomic::AtomicBool;
use std::sync::atomic::Ordering::{Acquire, Relaxed, Release};
use std::sync::mpsc::{Receiver, Sender, SyncSender, sync_channel};
use std::sync::{Arc, Mutex, PoisonError, Weak};

use bytes::Bytes;

use crate::error::Result;
use crate::tunables::{
    DIRECT_EXTENT_BYTES, DIRECT_EXTENT_CAP_BYTES, DIRECT_READ_AHEAD_JOBS,
    DIRECT_READ_AHEAD_WORKERS, DIRECT_STREAM_READ_AHEAD_AFTER, IO_BUF_BYTES,
};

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

    /// The whole allocation, through exclusive ownership: a read-ahead job
    /// owns its extent outright until it is published.
    fn whole_mut(&mut self) -> &mut [u8] {
        // Safety: the allocation is `capacity` zeroed (so initialised) bytes,
        // and `&mut self` proves no lease or other slice of it exists.
        unsafe { std::slice::from_raw_parts_mut(self.ptr.as_ptr(), self.capacity()) }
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
        Ok(self.admit_owned(size, align)?.map(Arc::new))
    }

    /// [`Self::admit`], returning the extent unshared.
    fn admit_owned(self: &Arc<Self>, size: usize, align: usize) -> io::Result<Option<Extent>> {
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

    fn extent(self: &Arc<Self>, ptr: NonNull<u8>, layout: Layout) -> Extent {
        Extent {
            ptr,
            layout,
            pool: Arc::downgrade(self),
        }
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
    /// Nanoseconds the walk waited for a read-ahead job's reply.
    pub(crate) read_wait_ns: u64,
    /// 1 when the source handed over from read-ahead to demand reads.
    pub(crate) handoffs: u64,
}

impl ExtentStats {
    fn add(self, other: Self) -> Self {
        Self {
            leased: self.leased + other.leased,
            copied: self.copied + other.copied,
            tail_moved: self.tail_moved + other.tail_moved,
            read_wait_ns: self.read_wait_ns + other.read_wait_ns,
            handoffs: self.handoffs + other.handoffs,
        }
    }
}

/// The demand reader: one synchronous transfer at a time, issued only while
/// a request is short of bytes. It is the whole source where read-ahead
/// never starts, and the rest of it after a handoff (see the module docs).
struct Demand {
    file: Arc<File>,
    align: usize,
    /// The refill cutoff: the length at open for a regular file, unbounded
    /// otherwise. A transfer starting below it may still return bytes past
    /// it, should the file have grown.
    read_limit: u64,
    eof: bool,
    /// Whether this reader reads into leasable extents. A copying source's
    /// never does: it serves every byte from its bounce buffer, one
    /// `IO_BUF_BYTES` transfer at a time.
    leases: bool,
    pool: Arc<ExtentPool>,
    bounce: Bounce,
    window: Window,
    base: u64,
    cursor: u64,
    valid_end: u64,
    stats: ExtentStats,
}

impl Demand {
    fn new(
        file: Arc<File>,
        align: usize,
        read_limit: u64,
        pool: Arc<ExtentPool>,
        leases: bool,
    ) -> Result<Self> {
        // Two transfers: a moved tail (under one transfer) plus the aligned
        // lead below it fits whenever the pool refuses an extent.
        let bounce = Bounce::new(2 * IO_BUF_BYTES, align)?;
        Ok(Self {
            file,
            align,
            read_limit,
            eof: false,
            leases,
            pool,
            bounce,
            window: Window::Bounce,
            base: 0,
            cursor: 0,
            valid_end: 0,
            stats: ExtentStats::default(),
        })
    }

    #[cfg(test)]
    fn with_pool(file: File, align: usize, pool: Arc<ExtentPool>) -> Result<Self> {
        let read_limit = file.metadata()?.len();
        Self::new(Arc::new(file), align, read_limit, pool, true)
    }

    /// Continue at `at`, the first byte read-ahead did not deliver, from a
    /// drained bounce window: an unused reader, or a copying one whose
    /// stream read-ahead took over at its position. Bytes below `at` are
    /// never read again into anything this reader delivers: the first
    /// transfer below an unaligned `at` keeps only the bytes past it, as
    /// every rebased transfer does.
    fn restart_at(&mut self, at: u64) {
        assert!(
            self.unread() == 0 && !self.eof && matches!(self.window, Window::Bounce),
            "a demand reader restarts only drained, before its end, in its bounce window"
        );
        self.base = at;
        self.cursor = at;
        self.valid_end = at;
    }

    /// What this reader has delivered so far.
    #[cfg(test)]
    fn stats(&self) -> ExtentStats {
        self.stats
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
    /// bounce buffer if they fit. Returns the extent when the window is
    /// now one, or an error if the unread bytes cannot move.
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
                    if lead + unread > self.bounce.capacity() {
                        return Err(io::Error::new(
                            io::ErrorKind::OutOfMemory,
                            "direct read extent pool cannot grow the window and the unread bytes exceed the bounce buffer",
                        ));
                    }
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

    /// Refill the bounce window once every byte in it is delivered: one
    /// `IO_BUF_BYTES` transfer from the aligned offset at or below the
    /// position, re-reading at most one partial block. Returns the bytes
    /// added; 0 latches the end of the input.
    fn refill_bounce<P>(&mut self, pread: &mut P) -> io::Result<usize>
    where
        P: FnMut(&File, &mut [u8], u64) -> io::Result<usize>,
    {
        assert!(
            self.cursor == self.valid_end && matches!(self.window, Window::Bounce),
            "bounce refill with undelivered bytes or outside the bounce window"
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

    /// Deliver at most `max` (nonzero) bytes through `sink`, issuing at most
    /// one refill: the unread bytes when there are any, else what one refill
    /// adds. Returns the bytes delivered, 0 only at the end of the input. A
    /// failed refill returns before anything reaches `sink`, so a caller
    /// counting delivered bytes never runs behind this reader's position.
    fn piece<P>(&mut self, max: usize, pread: &mut P, sink: impl FnOnce(&[u8])) -> io::Result<usize>
    where
        P: FnMut(&File, &mut [u8], u64) -> io::Result<usize>,
    {
        if self.unread() == 0 {
            let extent = if self.leases {
                self.reserve(max.min(IO_BUF_BYTES))?
            } else {
                None
            };
            let added = match extent {
                Some(extent) => self.refill_extent(&extent, pread)?,
                None => self.refill_bounce(pread)?,
            };
            if added == 0 {
                return Ok(0);
            }
        }
        let take = max.min(self.unread());
        sink(self.window_bytes(self.cursor, take));
        self.cursor += take as u64;
        Ok(take)
    }

    #[cfg(test)]
    fn append_with<P>(&mut self, n: usize, out: &mut Vec<u8>, pread: &mut P) -> io::Result<usize>
    where
        P: FnMut(&File, &mut [u8], u64) -> io::Result<usize>,
    {
        out.reserve(n);
        let mut done = 0;
        while done < n {
            let got = self.piece(n - done, pread, |bytes| out.extend_from_slice(bytes))?;
            if got == 0 {
                break;
            }
            done += got;
        }
        Ok(done)
    }

    /// Up to `n` bytes as one lease over an extent, short only at the end of
    /// the input, or `None`, having consumed nothing, when the pool refuses
    /// the extent (the caller copies the body instead, piece by piece).
    fn try_lease<P>(&mut self, n: usize, pread: &mut P) -> io::Result<Option<(Bytes, usize)>>
    where
        P: FnMut(&File, &mut [u8], u64) -> io::Result<usize>,
    {
        assert!(self.leases, "a copying source never leases");
        let Some(extent) = self.reserve(n)? else {
            return Ok(None);
        };
        let got = self.gather(&extent, n, pread)?;
        let capacity = extent.capacity();
        let lease = Lease {
            extent,
            start: span(self.base, self.cursor),
            len: got,
        };
        self.cursor += got as u64;
        self.stats.leased += got as u64;
        Ok(Some((Bytes::from_owner(lease), capacity)))
    }
}

// ---------------------------------------------------------------------------
// Read-ahead
// ---------------------------------------------------------------------------

/// The positional read every transfer issues, shared by the read-ahead
/// workers and the demand reader. Tests substitute a scripted file.
pub(crate) trait ReadAt: Send + Sync {
    fn read_at(&self, buf: &mut [u8], offset: u64) -> io::Result<usize>;
}

impl ReadAt for File {
    fn read_at(&self, buf: &mut [u8], offset: u64) -> io::Result<usize> {
        std::os::unix::fs::FileExt::read_at(self, buf, offset)
    }
}

/// How a read-ahead job ended.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum JobEnd {
    /// The whole extent was read and the input continues past it.
    Full,
    /// The input ends at the reply's `hi`: a transfer added nothing, or
    /// the reads reached the length at open.
    End,
    /// A transfer failed at `hi`. The error is not kept: the demand reader
    /// reads from `hi` again and reports what it finds there.
    Failed,
    /// Teardown stopped the job. Only sent once the walk has stopped
    /// listening, so never read as the end of the input.
    Stopped,
}

/// One extent to fill from `base`, owned by the job until its reply.
struct Job {
    base: u64,
    extent: Extent,
    reply: SyncSender<Reply>,
}

struct Reply {
    extent: Extent,
    /// Every byte in `[base, hi)` was read and keeps that value.
    hi: u64,
    end: JobEnd,
}

/// Fill `extent` with the input from `base` (aligned), one transfer per
/// call as wide as the rest of the extent. A positive short transfer
/// continues where it stopped; one that stops unaligned continues through
/// `scratch` at the aligned offset below, keeping only the bytes past the
/// frontier. Reads are issued only below `read_limit`, as the demand reader
/// issues them; bytes a transfer returns past it are kept.
fn fill_job(
    reader: &dyn ReadAt,
    extent: &mut Extent,
    base: u64,
    align: usize,
    read_limit: u64,
    stop: &AtomicBool,
    scratch: &mut Option<Bounce>,
) -> (u64, JobEnd) {
    let capacity = extent.capacity();
    let mut valid = 0;
    // loop-ends: each pass issues one transfer, which adds bytes toward the
    // extent's end or ends the job; the stop is a check, not a wait.
    loop {
        let pos = base + valid as u64;
        if pos >= read_limit {
            return (pos, JobEnd::End);
        }
        if valid == capacity {
            return (pos, JobEnd::Full);
        }
        if stop.load(Acquire) {
            return (pos, JobEnd::Stopped);
        }
        let at = floor_align(pos, align);
        let lead = span(at, pos);
        let result = if lead == 0 {
            reader
                .read_at(&mut extent.whole_mut()[valid..], at)
                .map(|n| n.min(capacity - valid))
        } else {
            let bounce = match scratch {
                Some(bounce) => bounce,
                None => match Bounce::new(IO_BUF_BYTES, align) {
                    Ok(bounce) => scratch.insert(bounce),
                    Err(_) => return (pos, JobEnd::Failed),
                },
            };
            reader.read_at(bounce.bytes_mut(), at).map(|n| {
                let n = n.min(IO_BUF_BYTES);
                if n > lead {
                    let add = (n - lead).min(capacity - valid);
                    extent.whole_mut()[valid..valid + add]
                        .copy_from_slice(&bounce.bytes()[lead..lead + add]);
                    add
                } else {
                    0
                }
            })
        };
        match result {
            Ok(0) => return (pos, JobEnd::End),
            Ok(added) => valid += added,
            Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
            Err(_) => return (pos, JobEnd::Failed),
        }
    }
}

/// One read-ahead worker: fills the jobs sent to it, in order, until its
/// channel closes or the source stops it. A job received after the stop is
/// dropped unread, which releases its extent and its reply sender.
fn run_worker(
    jobs: &Receiver<Job>,
    reader: &dyn ReadAt,
    align: usize,
    read_limit: u64,
    stop: &AtomicBool,
) {
    let mut scratch = None;
    // loop-ends: each pass waits on the job channel, which wakes on a job
    // or on the source closing it in teardown.
    while let Ok(job) = jobs.recv() {
        if stop.load(Acquire) {
            break;
        }
        let Job {
            base,
            mut extent,
            reply,
        } = job;
        let (hi, end) = fill_job(
            reader,
            &mut extent,
            base,
            align,
            read_limit,
            stop,
            &mut scratch,
        );
        // Capacity one and one send per job, so this never blocks; a closed
        // receiver hands the reply back, and dropping it returns the extent
        // to the pool.
        if let Err(unheard) = reply.send(Reply { extent, hi, end }) {
            drop(unheard);
        }
    }
}

struct Worker {
    jobs: Option<Sender<Job>>,
    thread: Option<std::thread::JoinHandle<()>>,
}

/// The read-ahead workers and the jobs issued to them, in file order.
struct ReadAhead {
    workers: Vec<Worker>,
    stop: Arc<AtomicBool>,
    /// The base and reply of every issued job not yet consumed.
    pending: VecDeque<(u64, Receiver<Reply>)>,
    /// Where the next job starts: the end of the last issued one.
    issue_at: u64,
    next_worker: usize,
}

impl ReadAhead {
    /// Start `count` workers whose first job reads from `from` (aligned), or
    /// `None` when not even one can be spawned.
    fn start(
        count: usize,
        reader: &Arc<dyn ReadAt>,
        align: usize,
        read_limit: u64,
        from: u64,
    ) -> Option<Self> {
        let stop = Arc::new(AtomicBool::new(false));
        let mut ahead = Self {
            workers: Vec::with_capacity(count),
            stop,
            pending: VecDeque::new(),
            issue_at: from,
            next_worker: 0,
        };
        for _ in 0..count {
            let (tx, rx) = std::sync::mpsc::channel();
            let (reader, stop) = (Arc::clone(reader), Arc::clone(&ahead.stop));
            #[allow(
                clippy::disallowed_methods,
                reason = "a session thread: the source keeps its handle and joins it in teardown"
            )]
            let spawned = std::thread::Builder::new()
                .name("pbfhogg-read-ahead".to_owned())
                .spawn(move || run_worker(&rx, &*reader, align, read_limit, &stop));
            match spawned {
                Ok(thread) => ahead.workers.push(Worker {
                    jobs: Some(tx),
                    thread: Some(thread),
                }),
                Err(_) => break,
            }
        }
        // Dropping a partial set runs the same teardown as any other.
        (!ahead.workers.is_empty()).then_some(ahead)
    }

    /// Issue jobs until `depth` are outstanding, the reads reach
    /// `read_limit`, or the pool has no extent to spare. Admission never
    /// waits; an extent the pool refuses or fails to allocate is simply not
    /// read ahead.
    fn top_up(&mut self, pool: &Arc<ExtentPool>, align: usize, read_limit: u64, depth: usize) {
        while self.pending.len() < depth && self.issue_at < read_limit {
            let Ok(Some(extent)) = pool.admit_owned(pool.extent_bytes, align) else {
                return;
            };
            let worker = &self.workers[self.next_worker % self.workers.len()];
            let Some(jobs) = &worker.jobs else {
                return;
            };
            let (reply, receiver) = sync_channel(1);
            let base = self.issue_at;
            if jobs
                .send(Job {
                    base,
                    extent,
                    reply,
                })
                .is_err()
            {
                // The worker is gone; the returned job and its extent drop.
                return;
            }
            self.pending.push_back((base, receiver));
            self.issue_at = base + pool.extent_bytes as u64;
            self.next_worker += 1;
        }
    }
}

impl Drop for ReadAhead {
    /// Stop every worker and wait for each to exit. The stop is checked
    /// before every transfer, so a worker finishes at most the one it is in;
    /// closing the reply receivers first means no reply is waited on, and
    /// closing the job channels lets an idle worker leave its receive.
    fn drop(&mut self) {
        self.stop.store(true, Release);
        self.pending.clear();
        for worker in &mut self.workers {
            worker.jobs = None;
        }
        for worker in &mut self.workers {
            if let Some(thread) = worker.thread.take()
                && let Err(payload) = thread.join()
            {
                crate::error::discard_panic(payload);
            }
        }
    }
}

/// A run of input read ahead, published whole: `[lo, hi)` of `extent`,
/// whose first byte is at file offset `base`. Never written again.
struct Chunk {
    extent: Arc<Extent>,
    base: u64,
    hi: u64,
}

impl Chunk {
    fn bytes(&self, at: u64, len: usize) -> &[u8] {
        self.extent.bytes(span(self.base, at), len)
    }
}

// ---------------------------------------------------------------------------
// DirectExtents
// ---------------------------------------------------------------------------

/// When a source starts reading ahead.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Startup {
    /// At open: a leasing walk, which reads the whole input.
    Eager,
    /// Once a copying stream passes `DIRECT_STREAM_READ_AHEAD_AFTER`, so a
    /// probe that stops inside its first transfer starts no worker.
    Lazy,
}

/// A front-to-back `O_DIRECT` reader. A leasing source (`Frames::next_leased`)
/// hands frame bodies out of its extents; a copying one (every direct
/// `FileReader`) copies out of them. See the module docs.
pub(crate) struct DirectExtents {
    file: Arc<File>,
    reader: Arc<dyn ReadAt>,
    align: usize,
    read_limit: u64,
    pool: Arc<ExtentPool>,
    /// Read-ahead, while it lasts.
    ahead: Option<ReadAhead>,
    /// Read-ahead threads to start; 0 where it never runs.
    workers: usize,
    /// A lazy source that has not yet tried to start read-ahead. Cleared
    /// by the one attempt, so a source that started it and handed over, or
    /// failed to start it, stays on the demand reader.
    pending_start: bool,
    /// Put off that attempt ([`Self::hold_read_ahead`]).
    start_held: bool,
    depth: usize,
    /// Published chunks, contiguous from `cursor` to `frontier`.
    held: VecDeque<Chunk>,
    cursor: u64,
    frontier: u64,
    /// Read-ahead found the end of the input at `frontier`.
    ended: bool,
    /// Serves every byte past `frontier` once read-ahead has handed over,
    /// or the whole input when it never started.
    demand: Demand,
    stats: ExtentStats,
}

impl DirectExtents {
    /// A source over `file`, already opened `O_DIRECT` by `crate::direct_io`
    /// with the alignment `align` it reported; `path` names it in a failure.
    pub(crate) fn from_opened(file: File, align: usize, path: &Path) -> Result<Self> {
        Self::with_pool(file, align, path, ExtentPool::for_walk())
    }

    /// A leasing source over `file` drawing its extents from `pool`.
    pub(crate) fn with_pool(
        file: File,
        align: usize,
        path: &Path,
        pool: Arc<ExtentPool>,
    ) -> Result<Self> {
        Self::opened(file, align, path, pool, Startup::Eager)
    }

    /// A copying stream over `file`, as [`Self::from_opened`] opens it: the
    /// direct `FileReader`. It reads on demand, one transfer at a time,
    /// until it passes `DIRECT_STREAM_READ_AHEAD_AFTER`, and never leases.
    pub(crate) fn stream(file: File, align: usize, path: &Path) -> Result<Self> {
        Self::opened(file, align, path, ExtentPool::for_walk(), Startup::Lazy)
    }

    fn opened(
        file: File,
        align: usize,
        path: &Path,
        pool: Arc<ExtentPool>,
        startup: Startup,
    ) -> Result<Self> {
        let metadata = file.metadata().map_err(|e| {
            crate::Error::from(e).context(format!("failed to stat {}", path.display()))
        })?;
        let file = Arc::new(file);
        let reader: Arc<dyn ReadAt> = Arc::clone(&file) as Arc<dyn ReadAt>;
        let (read_limit, workers) = if metadata.is_file() {
            (metadata.len(), DIRECT_READ_AHEAD_WORKERS)
        } else {
            (u64::MAX, 0)
        };
        Self::build(
            file,
            reader,
            align,
            read_limit,
            pool,
            workers,
            DIRECT_READ_AHEAD_JOBS,
            startup,
        )
        .map_err(|e| {
            e.context(format!(
                "failed to set up direct reads of {}",
                path.display()
            ))
        })
    }

    /// The source with `workers` read-ahead threads keeping `depth` jobs
    /// issued, started as `startup` says. With none (a non-regular input,
    /// an empty file, or no thread to be had) it reads on demand throughout.
    #[allow(clippy::too_many_arguments)]
    fn build(
        file: Arc<File>,
        reader: Arc<dyn ReadAt>,
        align: usize,
        read_limit: u64,
        pool: Arc<ExtentPool>,
        workers: usize,
        depth: usize,
        startup: Startup,
    ) -> Result<Self> {
        let leases = startup == Startup::Eager;
        let demand = Demand::new(
            Arc::clone(&file),
            align,
            read_limit,
            Arc::clone(&pool),
            leases,
        )?;
        let workers = if read_limit > 0 && read_limit != u64::MAX {
            workers
        } else {
            0
        };
        let ahead = (workers > 0 && startup == Startup::Eager)
            .then(|| ReadAhead::start(workers, &reader, align, read_limit, 0))
            .flatten();
        let mut source = Self {
            file,
            reader,
            align,
            read_limit,
            pool,
            ahead,
            workers,
            pending_start: workers > 0 && startup == Startup::Lazy,
            start_held: false,
            depth,
            held: VecDeque::new(),
            cursor: 0,
            frontier: 0,
            ended: false,
            demand,
            stats: ExtentStats::default(),
        };
        source.top_up();
        Ok(source)
    }

    /// The opened file, for its metadata and descriptor. Every read is
    /// positional, so its file offset is never used or moved.
    pub(crate) fn file(&self) -> &File {
        &self.file
    }

    /// The file's direct I/O alignment (a power of two).
    pub(crate) fn align(&self) -> usize {
        self.align
    }

    /// The opened file, shared, for a reader that goes on by position after
    /// this source is dropped (`FileReader`'s positional mode).
    pub(crate) fn shared_file(&self) -> Arc<File> {
        Arc::clone(&self.file)
    }

    /// Hold back a lazy source's read-ahead, or let it go: while held it reads
    /// on demand, and the first read after that can start it. For the header
    /// read of a caller whose required threads do not exist yet.
    pub(crate) fn hold_read_ahead(&mut self, held: bool) {
        self.start_held = held;
    }

    /// Start read-ahead on a lazy source at its position, once: when the
    /// demand reader is drained (so no read byte is left behind it), before
    /// its end, past `DIRECT_STREAM_READ_AHEAD_AFTER`, and at an aligned
    /// offset, where a job can start. The demand reader stays as it is,
    /// drained in its bounce window, for a handoff to restart.
    fn start_read_ahead(&mut self) {
        if !self.pending_start || self.start_held || self.demand.unread() > 0 || self.demand.eof {
            return;
        }
        let at = self.cursor;
        assert_eq!(
            at, self.demand.cursor,
            "a lazy source reads on demand until it starts"
        );
        if at < DIRECT_STREAM_READ_AHEAD_AFTER as u64
            || at >= self.read_limit
            || floor_align(at, self.align) != at
        {
            return;
        }
        self.pending_start = false;
        self.ahead = ReadAhead::start(self.workers, &self.reader, self.align, self.read_limit, at);
        self.frontier = at;
        self.top_up();
    }

    /// What this source has delivered so far.
    #[cfg(test)]
    fn stats(&self) -> ExtentStats {
        self.stats.add(self.demand.stats)
    }

    /// Add this source's totals to `invocation`'s direct-I/O counters.
    pub(crate) fn record(&self, invocation: &crate::host::Invocation) {
        let Ok(call) = invocation.call() else {
            return;
        };
        self.record_into(&call);
    }

    pub(crate) fn record_into(&self, recorder: &crate::host::Recorder) {
        let stats = self.stats.add(self.demand.stats);
        let metrics = &recorder.metrics().direct_io;
        metrics.extent_leased_bytes.fetch_add(stats.leased, Relaxed);
        metrics
            .extent_copied_body_bytes
            .fetch_add(stats.copied, Relaxed);
        metrics
            .extent_tail_move_bytes
            .fetch_add(stats.tail_moved, Relaxed);
        metrics
            .extent_read_wait_ns
            .fetch_add(stats.read_wait_ns, Relaxed);
        metrics
            .extent_demand_handoffs
            .fetch_add(stats.handoffs, Relaxed);
        crate::counters::record_max(
            &metrics.extent_bytes_high_water,
            self.pool.high_water() as u64,
        );
    }

    fn top_up(&mut self) {
        if let Some(ahead) = &mut self.ahead {
            ahead.top_up(&self.pool, self.align, self.read_limit, self.depth);
        }
    }

    /// Read-ahead stops for good; the demand reader takes every byte from
    /// `frontier` on. Dropping it joins the workers.
    fn hand_over(&mut self) {
        self.ahead = None;
        self.demand.restart_at(self.frontier);
        self.stats.handoffs += 1;
    }

    /// Publish the next job's chunk, or end read-ahead: at the end of the
    /// input, or by handing over to the demand reader on anything else (a
    /// failed or lost job, or no job issued because the pool had no extent).
    /// Each call publishes, latches the end, or hands over.
    fn advance(&mut self) {
        self.top_up();
        let Some(ahead) = &mut self.ahead else {
            return;
        };
        let Some((base, receiver)) = ahead.pending.pop_front() else {
            self.hand_over();
            return;
        };
        let waited = std::time::Instant::now();
        let reply = receiver.recv();
        self.stats.read_wait_ns += u64::try_from(waited.elapsed().as_nanos()).unwrap_or(u64::MAX);
        let Ok(Reply { extent, hi, end }) = reply else {
            self.hand_over();
            return;
        };
        assert_eq!(
            base, self.frontier,
            "read-ahead replies arrive in file order"
        );
        if hi > base {
            self.held.push_back(Chunk {
                extent: Arc::new(extent),
                base,
                hi,
            });
            self.frontier = hi;
        }
        match end {
            JobEnd::Full => self.top_up(),
            JobEnd::End => {
                self.ended = true;
                self.ahead = None;
            }
            JobEnd::Failed | JobEnd::Stopped => self.hand_over(),
        }
    }

    /// Deliver up to `n` bytes through `sink`, short only at the end of the
    /// input; with `once`, return after the first bytes delivered (one span
    /// of a chunk, or one demand piece). The position advances by exactly
    /// what reached `sink`, so a demand-reader error, returned even after
    /// bytes went to `sink`, leaves the source where those bytes end.
    fn deliver_with(
        &mut self,
        n: usize,
        once: bool,
        mut sink: impl FnMut(&[u8]),
    ) -> io::Result<usize> {
        let mut done = 0;
        while done < n {
            let got = if let Some(chunk) = self.held.front() {
                let take = (n - done).min(span(self.cursor, chunk.hi));
                sink(chunk.bytes(self.cursor, take));
                self.cursor += take as u64;
                if self.cursor == chunk.hi {
                    self.held.pop_front();
                }
                take
            } else if self.ended {
                break;
            } else if self.ahead.is_some() {
                self.advance();
                continue;
            } else {
                self.start_read_ahead();
                if self.ahead.is_some() {
                    continue;
                }
                let reader = &self.reader;
                let got = self.demand.piece(
                    n - done,
                    &mut |_: &File, buf: &mut [u8], at| reader.read_at(buf, at),
                    &mut sink,
                )?;
                if got == 0 {
                    break;
                }
                self.cursor += got as u64;
                got
            };
            done += got;
            if once {
                break;
            }
        }
        Ok(done)
    }

    fn deliver(&mut self, n: usize, sink: impl FnMut(&[u8])) -> io::Result<usize> {
        self.deliver_with(n, false, sink)
    }

    /// `Read::read`: the next bytes, up to `buf`'s length, from one span;
    /// 0 for an empty `buf` or at the end of the input. A failure has
    /// consumed nothing.
    pub(crate) fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let mut at = 0;
        self.deliver_with(buf.len(), true, |bytes| {
            buf[at..at + bytes.len()].copy_from_slice(bytes);
            at += bytes.len();
        })
    }

    /// Pass over `n` bytes, reading them: `UnexpectedEof` when the input
    /// ends first. Whether the skipped bytes exist is judged by delivering
    /// them, as a stream's bounded read is; the read-ahead was going to
    /// read them anyway, and on a demand reader the payloads it passes are
    /// usually within a transfer of the next header.
    pub(crate) fn skip(&mut self, n: u64) -> io::Result<()> {
        let mut rest = n;
        while rest > 0 {
            let step = usize::try_from(rest).unwrap_or(usize::MAX);
            let got = self.deliver(step, |_| {})?;
            if got < step {
                return Err(io::Error::new(
                    io::ErrorKind::UnexpectedEof,
                    "skip past end of file",
                ));
            }
            rest -= got as u64;
        }
        Ok(())
    }

    /// Up to `n` bytes as one `Bytes`, short only at the end of the input:
    /// a lease when they lie in one extent, else a copy.
    fn lease_bytes(&mut self, n: usize) -> io::Result<(Bytes, usize)> {
        while self.held.is_empty() && !self.ended && self.ahead.is_some() {
            self.advance();
        }
        if let Some(chunk) = self.held.front() {
            if self.cursor + n as u64 <= chunk.hi {
                let lease = Lease {
                    extent: Arc::clone(&chunk.extent),
                    start: span(chunk.base, self.cursor),
                    len: n,
                };
                let capacity = chunk.extent.capacity();
                self.cursor += n as u64;
                if self.cursor == chunk.hi {
                    self.held.pop_front();
                }
                self.stats.leased += n as u64;
                return Ok((Bytes::from_owner(lease), capacity));
            }
        } else if !self.ended {
            let reader = &self.reader;
            let leased = self
                .demand
                .try_lease(n, &mut |_: &File, buf: &mut [u8], at| {
                    reader.read_at(buf, at)
                })?;
            if let Some(leased) = leased {
                self.cursor += leased.0.len() as u64;
                return Ok(leased);
            }
        }
        // Spanning chunks, chunks and the demand reader, or an extent the
        // pool refused: copied.
        let mut body = Vec::with_capacity(n);
        let got = self.deliver(n, |bytes| body.extend_from_slice(bytes))?;
        self.stats.copied += got as u64;
        let capacity = body.capacity();
        Ok((Bytes::from(body), capacity))
    }
}

impl crate::read::frame::FrameSource for DirectExtents {
    fn fill(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let mut at = 0;
        self.deliver(buf.len(), |bytes| {
            buf[at..at + bytes.len()].copy_from_slice(bytes);
            at += bytes.len();
        })
    }

    fn append(&mut self, n: usize, out: &mut Vec<u8>) -> io::Result<usize> {
        out.reserve(n);
        self.deliver(n, |bytes| out.extend_from_slice(bytes))
    }
}

impl crate::read::frame::LeaseSource for DirectExtents {
    fn lease(&mut self, n: usize) -> io::Result<(Bytes, usize)> {
        self.lease_bytes(n)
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
        source: Demand,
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
            let source = Demand::with_pool(file, ALIGN, pool).unwrap();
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

        /// A lease, or a copy where the pool refuses the extent, as
        /// `DirectExtents::lease_bytes` falls back.
        fn lease(&mut self, n: usize) -> Bytes {
            let fake = &mut self.fake;
            let leased = self
                .source
                .try_lease(n, &mut |_: &File, dst: &mut [u8], at| fake.pread(dst, at))
                .unwrap();
            if let Some((body, _)) = leased {
                return body;
            }
            let body = self.append(n);
            self.source.stats.copied += body.len() as u64;
            Bytes::from(body)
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

    /// A source that cannot be set up over an open file names the input. An
    /// alignment no allocation can have stands in for memory running out.
    #[test]
    fn a_failed_setup_names_the_input() {
        let dir = crate::path_guard::tests::scratch();
        let path = dir.path().join("in.bin");
        std::fs::write(&path, b"bytes").unwrap();
        let file = File::open(&path).unwrap();
        let err = DirectExtents::from_opened(file, 3, &path).err().unwrap();
        let named = format!("failed to set up direct reads of {}", path.display());
        assert!(err.report().contains(&named), "{}", err.report());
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
    fn a_failed_lease_then_refused_growth_preserves_the_unread_bytes() {
        let extent = 4 * IO_BUF_BYTES;
        let mut h = Harness::new(2 * extent, &[usize::MAX], extent, extent);
        let fake = &mut h.fake;
        let err = h
            .source
            .try_lease(extent, &mut |_: &File, dst: &mut [u8], at| {
                if at == (3 * IO_BUF_BYTES) as u64 {
                    return Err(io::Error::from_raw_os_error(libc::EIO));
                }
                fake.pread(dst, at)
            })
            .unwrap_err();
        assert_eq!(err.raw_os_error(), Some(libc::EIO));

        let err = h
            .source
            .try_lease(extent + ALIGN, &mut |_: &File, _: &mut [u8], _| {
                panic!("a refused extent switch issues no read")
            })
            .unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::OutOfMemory);
        assert!(err.to_string().contains("unread bytes exceed"));
        assert_eq!(h.source.cursor, 0);
        assert_eq!(h.source.unread(), 3 * IO_BUF_BYTES);

        let body = h.lease(extent);
        assert_eq!(&body[..], h.expected(0, extent));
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

    // -----------------------------------------------------------------------
    // Read-ahead
    // -----------------------------------------------------------------------

    /// A file of bytes `i % 251` for the read-ahead source. Each transfer
    /// returns at most `max` bytes. A transfer that would return `fault` fails while
    /// `faults` is above zero (`usize::MAX`: always), and one covering
    /// `panic_at` panics once.
    struct Scripted {
        data: Vec<u8>,
        max: usize,
        fault: u64,
        faults: std::sync::atomic::AtomicUsize,
        panic_at: u64,
        panicked: AtomicBool,
    }

    impl Scripted {
        fn new(len: usize, max: usize) -> Self {
            Self {
                data: (0..len).map(|i| u8::try_from(i % 251).unwrap()).collect(),
                max,
                fault: u64::MAX,
                faults: std::sync::atomic::AtomicUsize::new(0),
                panic_at: u64::MAX,
                panicked: AtomicBool::new(false),
            }
        }
    }

    impl ReadAt for Scripted {
        fn read_at(&self, dst: &mut [u8], at: u64) -> io::Result<usize> {
            use std::sync::atomic::Ordering::SeqCst;
            assert_eq!(at % ALIGN as u64, 0, "unaligned offset {at}");
            assert_eq!(dst.as_ptr() as usize % ALIGN, 0, "unaligned buffer");
            assert_eq!(dst.len() % ALIGN, 0, "unaligned length {}", dst.len());
            let covers = |x: u64| at <= x && x < at + dst.len() as u64;
            if covers(self.panic_at) && !self.panicked.swap(true, SeqCst) {
                panic!("scripted worker loss");
            }
            // A fault is in the bytes the transfer would return, so a short
            // transfer below it succeeds and a later one fails.
            let avail = usize::try_from(at).map_or(0, |a| self.data.len().saturating_sub(a));
            let returns = dst.len().min(self.max).min(avail);
            if at <= self.fault
                && self.fault < at + returns as u64
                && self
                    .faults
                    .try_update(SeqCst, SeqCst, |left| match left {
                        0 => None,
                        usize::MAX => Some(usize::MAX),
                        n => Some(n - 1),
                    })
                    .is_ok()
            {
                return Err(io::Error::from_raw_os_error(libc::EIO));
            }
            let at =
                usize::try_from(at).map_err(|_| io::Error::from(io::ErrorKind::InvalidInput))?;
            let n = dst
                .len()
                .min(self.max)
                .min(self.data.len().saturating_sub(at));
            dst[..n].copy_from_slice(&self.data[at..at + n]);
            Ok(n)
        }
    }

    const AHEAD_EXTENT: usize = 64 * 1024;

    struct Ahead {
        _dir: pbfhogg_test_scratch::TestScratch,
        source: DirectExtents,
        data: Vec<u8>,
    }

    impl Ahead {
        fn new(script: Scripted, cap: usize) -> Self {
            Self::with_startup(script, cap, Startup::Eager)
        }

        /// A copying stream, as `DirectExtents::stream` builds one.
        fn stream(script: Scripted) -> Self {
            Self::with_startup(script, 64 << 20, Startup::Lazy)
        }

        fn with_startup(script: Scripted, cap: usize, startup: Startup) -> Self {
            let dir = crate::path_guard::tests::scratch();
            let path = dir.path().join("ahead.bin");
            std::fs::write(&path, b"").unwrap();
            let file = Arc::new(File::open(&path).unwrap());
            let data = script.data.clone();
            let len = data.len() as u64;
            let source = DirectExtents::build(
                file,
                Arc::new(script),
                ALIGN,
                len,
                ExtentPool::new(AHEAD_EXTENT, cap),
                2,
                4,
                startup,
            )
            .unwrap();
            Self {
                _dir: dir,
                source,
                data,
            }
        }

        /// Alternate 7-byte copied heads with leased bodies of `sizes`,
        /// checking every byte, until the sizes run out or a read fails;
        /// returns the offset reached and the failure.
        fn walk(&mut self, sizes: &[usize]) -> (usize, Option<io::Error>) {
            use crate::read::frame::{FrameSource as _, LeaseSource as _};
            let mut at = 0;
            let mut held = Vec::new();
            for &size in sizes {
                let mut head = Vec::new();
                match self.source.append(7, &mut head) {
                    Ok(n) => assert_eq!(head[..], self.data[at..at + n]),
                    Err(e) => return (at, Some(e)),
                }
                at += 7;
                match self.source.lease(size) {
                    Ok((body, _)) => {
                        let end = (at + size).min(self.data.len());
                        assert_eq!(&body[..], &self.data[at..end], "body at {at}");
                        at = end;
                        held.push(body);
                    }
                    Err(e) => return (at, Some(e)),
                }
            }
            (at, None)
        }
    }

    fn sizes_for(len: usize) -> Vec<usize> {
        let pattern = [5000, 70_000, 9, 30_000, 150_000, 1, 64 * 1024 - 7, 12_345];
        let mut sizes = Vec::new();
        let mut total = 0;
        for &size in pattern.iter().cycle() {
            if total + size + 7 > len {
                break;
            }
            total += size + 7;
            sizes.push(size);
        }
        sizes
    }

    #[test]
    fn read_ahead_leases_bodies_within_an_extent_and_copies_spanning_ones() {
        let len = 3_000_000;
        let mut h = Ahead::new(Scripted::new(len, usize::MAX), 64 << 20);
        let sizes = sizes_for(len);
        let (_, failure) = h.walk(&sizes);
        assert!(failure.is_none());
        let stats = h.source.stats();
        assert_eq!(stats.handoffs, 0);
        assert_eq!(
            stats.leased + stats.copied,
            sizes.iter().sum::<usize>() as u64
        );
        assert!(stats.leased > 0 && stats.copied > 0, "{stats:?}");
    }

    #[test]
    fn short_transfers_continue_inside_a_job() {
        // Aligned shorts continue in place; unaligned ones rebase through
        // the worker's scratch buffer, keeping the bytes already read.
        for max in [3 * ALIGN, ALIGN + 512] {
            let len = 1_000_000;
            let mut h = Ahead::new(Scripted::new(len, max), 64 << 20);
            let (_, failure) = h.walk(&sizes_for(len));
            assert!(failure.is_none(), "max {max}");
            assert_eq!(h.source.stats().handoffs, 0, "max {max}");
        }
    }

    #[test]
    fn a_transient_read_ahead_failure_hands_over_and_loses_nothing() {
        let len = 1_000_000;
        let mut script = Scripted::new(len, usize::MAX);
        script.fault = 600_000;
        script.faults = std::sync::atomic::AtomicUsize::new(1);
        let mut h = Ahead::new(script, 64 << 20);
        let (_, failure) = h.walk(&sizes_for(len));
        assert!(failure.is_none());
        assert_eq!(h.source.stats().handoffs, 1);
    }

    #[test]
    fn a_persistent_failure_is_reported_only_where_a_demand_read_needs_it() {
        // Every byte before the demand transfer that covers the fault is
        // delivered; the request that reaches it fails, and is an error,
        // never a short count.
        let len = 1_000_000;
        let fault = 600_000;
        let mut script = Scripted::new(len, usize::MAX);
        script.fault = fault;
        script.faults = std::sync::atomic::AtomicUsize::new(usize::MAX);
        let mut h = Ahead::new(script, 64 << 20);
        let (at, failure) = h.walk(&sizes_for(len));
        assert!(failure.is_some());
        // The failing request started below the fault and within one of
        // the walk's largest requests (a head plus a 150,000-byte body) of
        // the extent that holds it.
        let extent_start = fault - fault % AHEAD_EXTENT as u64;
        assert!(at as u64 <= fault, "reached {at}");
        assert!(at as u64 + 150_007 >= extent_start, "reached {at}");
        assert_eq!(h.source.stats().handoffs, 1);
    }

    #[test]
    fn a_lost_worker_hands_over_and_loses_nothing() {
        let len = 1_000_000;
        let mut script = Scripted::new(len, usize::MAX);
        script.panic_at = 300_000;
        let mut h = Ahead::new(script, 64 << 20);
        let (_, failure) = h.walk(&sizes_for(len));
        assert!(failure.is_none());
        assert_eq!(h.source.stats().handoffs, 1);
    }

    #[test]
    fn a_refused_extent_hands_over_to_demand_reads() {
        // A cap below one extent: nothing is read ahead, and the demand
        // reader copies every body through its bounce buffer.
        let len = 500_000;
        let mut h = Ahead::new(Scripted::new(len, usize::MAX), 4096);
        let sizes = sizes_for(len);
        let (_, failure) = h.walk(&sizes);
        assert!(failure.is_none());
        let stats = h.source.stats();
        assert_eq!(stats.handoffs, 1);
        assert_eq!(stats.leased, 0);
        assert_eq!(stats.copied, sizes.iter().sum::<usize>() as u64);
    }

    #[test]
    fn read_ahead_ends_where_the_input_does() {
        use crate::read::frame::{FrameSource as _, LeaseSource as _};
        // A file ending in a partial block, read past its end: the request
        // is short and the end is sticky.
        let len = 3 * AHEAD_EXTENT + 100;
        let mut h = Ahead::new(Scripted::new(len, usize::MAX), 64 << 20);
        let (all, _) = h.source.lease(len + 50).unwrap();
        assert_eq!(&all[..], &h.data[..]);
        assert!(h.source.lease(10).unwrap().0.is_empty());
        let mut out = Vec::new();
        assert_eq!(h.source.append(4, &mut out).unwrap(), 0);
        assert_eq!(h.source.stats().handoffs, 0);
    }

    // -----------------------------------------------------------------------
    // Copying streams
    // -----------------------------------------------------------------------

    impl Ahead {
        fn append(&mut self, n: usize) -> io::Result<Vec<u8>> {
            let mut out = Vec::new();
            crate::read::frame::FrameSource::append(&mut self.source, n, &mut out)?;
            Ok(out)
        }

        /// The source's position, which must agree with its demand
        /// reader's while that reader serves it.
        fn at(&self) -> u64 {
            self.source.cursor
        }
    }

    #[test]
    fn a_probe_inside_the_first_transfer_starts_no_worker() {
        let len = 4 * IO_BUF_BYTES;
        let mut h = Ahead::stream(Scripted::new(len, usize::MAX));
        assert_eq!(h.append(7).unwrap(), h.data[..7]);
        h.source.skip(60_000).unwrap();
        assert_eq!(h.append(1000).unwrap(), h.data[60_007..61_007]);
        assert!(h.source.ahead.is_none() && h.source.pending_start);
    }

    #[test]
    fn a_held_stream_starts_no_worker_until_it_is_let_go() {
        let len = 8 * IO_BUF_BYTES;
        let mut h = Ahead::stream(Scripted::new(len, usize::MAX));
        h.source.hold_read_ahead(true);
        let head = 2 * IO_BUF_BYTES;
        assert_eq!(h.append(head).unwrap(), h.data[..head]);
        assert!(h.source.ahead.is_none() && h.source.pending_start);
        h.source.hold_read_ahead(false);
        assert_eq!(h.append(len).unwrap(), h.data[head..]);
        assert!(!h.source.pending_start);
    }

    #[test]
    fn a_stream_starts_reading_ahead_inside_one_request_and_loses_nothing() {
        // One request crosses the first transfer: its first piece drains
        // the demand reader, then read-ahead serves the rest.
        let len = 2_000_000;
        let mut h = Ahead::stream(Scripted::new(len, usize::MAX));
        assert_eq!(h.append(100).unwrap(), h.data[..100]);
        assert_eq!(h.append(500_000).unwrap(), h.data[100..500_100]);
        assert!(!h.source.pending_start);
        // Skips, one-span reads and appends to the end, every byte checked.
        h.source.skip(300_000).unwrap();
        let mut at = 800_100;
        let mut buf = vec![0_u8; 100_000];
        let n = h.source.read(&mut buf).unwrap();
        assert!(n > 0 && n <= buf.len());
        assert_eq!(buf[..n], h.data[at..at + n]);
        at += n;
        let rest = h.append(len).unwrap();
        assert_eq!(rest, h.data[at..]);
        assert_eq!(h.source.read(&mut buf).unwrap(), 0);
        assert_eq!(h.source.read(&mut []).unwrap(), 0);
        let stats = h.source.stats();
        assert_eq!((stats.handoffs, stats.leased), (0, 0), "{stats:?}");
    }

    #[test]
    fn stream_reads_and_skips_match_the_file_under_short_transfers() {
        // Aligned shorts reach an aligned position and start read-ahead;
        // unaligned ones never leave the demand reader at one, so it serves
        // the whole input.
        for (max, reads_ahead) in [(usize::MAX, true), (3 * ALIGN, true), (ALIGN + 100, false)] {
            let len = 1_500_000;
            let mut h = Ahead::stream(Scripted::new(len, max));
            let mut at = 0;
            for (skip, read) in [
                (0, 10),
                (15, 100),
                (IO_BUF_BYTES + 448, 2 * ALIGN),
                (300_000, 1),
            ] {
                h.source.skip(skip as u64).unwrap();
                at += skip;
                assert_eq!(
                    h.append(read).unwrap(),
                    h.data[at..at + read],
                    "max {max} at {at}"
                );
                at += read;
            }
            assert_eq!(
                h.source.ahead.is_some() || h.source.ended,
                reads_ahead,
                "max {max}"
            );
            // To the end exactly, then past it.
            h.source.skip((len - at) as u64).unwrap();
            assert!(h.append(4).unwrap().is_empty(), "max {max}");
            let err = h.source.skip(1).unwrap_err();
            assert_eq!(err.kind(), io::ErrorKind::UnexpectedEof, "max {max}");
        }
    }

    #[test]
    fn a_skip_past_the_end_is_unexpected_eof_before_and_after_read_ahead() {
        let len = 2 * IO_BUF_BYTES + 300;
        for first in [10, IO_BUF_BYTES + 10] {
            let mut h = Ahead::stream(Scripted::new(len, usize::MAX));
            assert_eq!(h.append(first).unwrap(), h.data[..first]);
            let err = h.source.skip((len + 5000 - first) as u64).unwrap_err();
            assert_eq!(err.kind(), io::ErrorKind::UnexpectedEof, "after {first}");
        }
    }

    #[test]
    fn a_failed_demand_transfer_keeps_what_was_delivered_and_the_position() {
        // A positive short transfer, then a failing one inside the same
        // request: the bytes of the first are delivered, the source stands
        // at their end, and a retry continues from there.
        let len = 200_000;
        let mut script = Scripted::new(len, 3 * ALIGN);
        script.fault = 20_000;
        script.faults = std::sync::atomic::AtomicUsize::new(1);
        let mut h = Ahead::stream(script);
        let mut out = Vec::new();
        let err =
            crate::read::frame::FrameSource::append(&mut h.source, 30_000, &mut out).unwrap_err();
        assert_eq!(err.raw_os_error(), Some(libc::EIO));
        assert_eq!(out, h.data[..3 * ALIGN]);
        assert_eq!(h.at(), 3 * ALIGN as u64);
        assert_eq!(h.source.demand.cursor, h.at());
        assert_eq!(
            h.append(30_000).unwrap(),
            h.data[3 * ALIGN..3 * ALIGN + 30_000]
        );
    }

    #[test]
    fn a_stream_hands_over_after_a_partial_first_job() {
        // Read-ahead starts at the first aligned position past one
        // transfer; its first job stops part way on a failed transfer, and
        // the demand reader continues from the end of what it published.
        let len = 1_200_000;
        let mut script = Scripted::new(len, 3 * ALIGN);
        script.fault = IO_BUF_BYTES as u64 + 40_000;
        script.faults = std::sync::atomic::AtomicUsize::new(1);
        let mut h = Ahead::stream(script);
        let all = h.append(len + 10).unwrap();
        assert!(all == h.data, "bytes differ");
        let stats = h.source.stats();
        assert_eq!(stats.handoffs, 1, "{stats:?}");
    }

    #[test]
    fn dropping_a_source_with_jobs_outstanding_joins_its_workers() {
        use crate::read::frame::LeaseSource as _;
        let len = 2_000_000;
        let mut h = Ahead::new(Scripted::new(len, usize::MAX), 64 << 20);
        let (first, _) = h.source.lease(10).unwrap();
        assert_eq!(&first[..], &h.data[..10]);
        drop(h);
        // The lease outlives the source, its workers and its pool.
        assert_eq!(first.len(), 10);
    }
}
