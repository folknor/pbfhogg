//! Blob decompression helpers: the shared `DecompressPool` for buffer reuse,
//! the zlib thread-local state, and the suite of `decompress_*` entry points
//! called from pipelined and pread read paths.

use std::io::Cursor;
use std::sync::{Arc, Mutex};

use bytes::Bytes;
use flate2::Decompress;
use std::cell::RefCell;
use zstd::zstd_safe;

use crate::error::{BlobError, Error, Result, new_blob_error};
use crate::tunables::{
    DECOMPRESS_EXPANSION_GUESS, DECOMPRESS_POOL_MAX_BUFFERS, DECOMPRESS_POOL_MAX_RETAINED_BYTES,
    DECOMPRESS_POOL_MAX_RETAINED_CAPACITY,
};

use super::blob_wire::{BlobData, BlobEnvelope, MAX_BLOB_MESSAGE_SIZE, PayloadKind, WireBlob};

thread_local! {
    /// Per-thread reusable zlib decompressor state (~32 KB inflate tables).
    /// Reset via `Decompress::reset(true)` between blobs instead of allocating
    /// a fresh instance each time.
    static ZLIB_DECOMPRESS: RefCell<Decompress> = RefCell::new(Decompress::new(true));
    /// Per-thread reusable zstd decompression context, created on first use
    /// (creation can fail, which a `const` initializer could not report).
    static ZSTD_DECOMPRESS: RefCell<Option<zstd_safe::DCtx<'static>>> = const { RefCell::new(None) };
}

// Buffers rejected by a pool limit (`DECOMPRESS_POOL_MAX_RETAINED_CAPACITY`,
// `DECOMPRESS_POOL_MAX_RETAINED_BYTES`, `DECOMPRESS_POOL_MAX_BUFFERS`) are
// dropped and counted for the read sidecar.
//
// Sizing policy: every decode helper here sizes its destination from the
// blob itself - the declared `raw_size` (clamped, and checked against the
// decoded length afterwards) or the stored payload length - with
// `reserve_exact`, so a recycled buffer grows only to the largest payload it
// has held rather than doubling. Callers fetch pooled storage with no
// capacity hint of their own. The compressed-size guess
// (`DECOMPRESS_EXPANSION_GUESS`) applies only to a blob that declares no
// `raw_size`. Exact growth is not amortized: a run of steadily larger blobs
// regrows the buffer each time, which planet data does not do.
//
// Retention policy: every decode buffer kept from one blob to the next
// follows `DECOMPRESS_POOL_MAX_RETAINED_CAPACITY`, a pooled one through
// `DecompressPool::put`, a worker's plain one through
// `release_decode_outlier`, both counted in the same oversize-drop counter.
//
// Take loops: a sequential loop that decompresses into a loop-local buffer
// and moves it into the block (`ParseScratch::block(take(..), ..)`)
// keeps no decode buffer between blobs, so it has nothing to retain; what it
// pays instead is one exact-sized allocation per blob and, when the inline
// tables are appended, possibly a moving realloc. That is deliberately not
// pooled. On planet (bygg, `d7d4f967`) the whole table append took 3.79 core-s
// over 107,701 blocks on an unpooled path against 1,113 core-s of
// decompression and construction there, and 0.55 core-s over 50,816 blocks on
// a pooled one (`WireBlock::inline_tables`), two different workloads, so a
// small absolute cost rather than a measured pooling delta. Altw external
// stage 4, the busiest such loop on a measured command, builds about 33,000
// blocks this way at planet, each assembled in about 19 ms (bygg,
// `8ccb3a2e5`). A pool would add idle retention to save a part of that
// small cost. The block-parse scratch is the part worth reusing, and those
// loops keep it (`read::parse_scratch`, which holds it to the retention rule).

/// Thread-safe pool of decompression buffers for reuse across pipeline blobs.
///
/// The pipelined read path decodes into a `Vec<u8>` when it needs owned
/// payload storage. The resulting buffer can be wrapped as `Bytes` for
/// zero-copy protobuf parsing. Without pooling, that path incurs a fresh
/// allocation per data blob.
///
/// The pool holds `Vec<u8>` buffers returned by [`PooledBuffer`]'s `Drop` impl.
/// Buffers are popped via [`DecompressPool::get`] and returned automatically when
/// the `Bytes` (and the `PrimitiveBlock` holding slices of it) is dropped.
/// Extended inspect returns each compressed blob's decode buffer on its
/// worker and borrows uncompressed payloads from the read buffer. On indexed
/// Germany, checkout and return together took 17.2 worker-ms across 62,461
/// blobs, including 4.88 ms of contended acquisition. That bounds the mutex
/// savings from a worker-local projection buffer. See the shared decode
/// pool lock measurement in `reference/performance/read-pipeline.md`.
pub(crate) struct DecompressPool {
    /// The idle buffers and the sum of their capacities, kept together so
    /// `retained_bytes` is always exactly what the pool holds idle.
    idle: Mutex<IdleBuffers>,
    /// The pool permit of the invocation whose `pipeline_decompress_pool_*`
    /// counters this pool's drops count into, also for a buffer returned
    /// after the call ended. Every `PooledBuffer`'s `Arc` to the pool keeps it
    /// alive until the last buffer has returned and recorded, so no
    /// per-buffer work touches the invocation's transition word.
    permit: crate::host::Permit,
}

impl DecompressPool {
    /// Create a new empty pool for `invocation`, wrapped in `Arc` for shared
    /// ownership.
    pub fn new(invocation: &crate::host::Recorder) -> Arc<Self> {
        Arc::new(Self {
            idle: Mutex::new(IdleBuffers::default()),
            permit: invocation.permit(),
        })
    }

    /// Pop a buffer from the pool, or return an empty Vec if the pool is empty.
    // wontfix(type-result-fallible): .ok() on Mutex::lock() - poisoning means another
    // thread panicked; falling back to a fresh Vec is the correct recovery here.
    pub fn get(&self) -> Vec<u8> {
        self.idle
            .lock()
            .ok() // ok-deliberate: a poisoned pool hands out a fresh buffer
            .and_then(|mut idle| {
                let buf = idle.buffers.pop()?;
                idle.retained_bytes -= buf.capacity();
                Some(buf)
            })
            .unwrap_or_default()
    }

    /// Return a buffer to the pool for reuse.
    ///
    /// Retains it unless its capacity exceeds
    /// `DECOMPRESS_POOL_MAX_RETAINED_CAPACITY` (an outlier, dropped so it
    /// cannot pin its size in the pool), or keeping it would take the pool's
    /// idle capacity past `DECOMPRESS_POOL_MAX_RETAINED_BYTES` or its count
    /// past `DECOMPRESS_POOL_MAX_BUFFERS`. A rejected buffer is freed after the
    /// lock is released.
    fn put(&self, mut buf: Vec<u8>) {
        let capacity = buf.capacity();
        let metrics = &self.permit.metrics().decompress;
        if rejects_oversize(capacity, metrics) {
            return;
        }
        buf.clear();
        let rejected = match self.idle.lock() {
            Ok(mut idle)
                if idle.buffers.len() < DECOMPRESS_POOL_MAX_BUFFERS
                    && idle.retained_bytes + capacity <= DECOMPRESS_POOL_MAX_RETAINED_BYTES =>
            {
                idle.retained_bytes += capacity;
                idle.buffers.push(buf);
                None
            }
            Ok(_) => {
                metrics.record_full_drop(capacity);
                Some(buf)
            }
            Err(_) => {
                metrics.record_poisoned_drop(capacity);
                Some(buf)
            }
        };
        drop(rejected);
    }
}

/// The decode buffers' per-buffer retention limit, one predicate for both
/// kinds of holder: `true`, with the rejection counted as an oversize drop,
/// when `capacity` exceeds `DECOMPRESS_POOL_MAX_RETAINED_CAPACITY`.
fn rejects_oversize(
    capacity: usize,
    metrics: &crate::read::pipeline_metrics::DecompressPoolMetrics,
) -> bool {
    if capacity > DECOMPRESS_POOL_MAX_RETAINED_CAPACITY {
        metrics.record_oversize_drop(capacity);
        return true;
    }
    false
}

/// Apply the decode pool's per-buffer limit to a decode buffer a worker
/// keeps across blobs outside any pool: call it once per task, after the last read of the
/// decoded bytes and after any capacity sampling. A buffer one blob grew past
/// `DECOMPRESS_POOL_MAX_RETAINED_CAPACITY` is freed and counted as a
/// `pipeline_decompress_pool_oversize_drops`, as the pool would drop it, so
/// an outlier is not kept for the rest of the phase; a smaller one is kept
/// for the next blob.
///
/// This bounds what a worker holds after an outlier, not while it decodes
/// one: a worker decoding a blob at the size cap holds that much either way.
/// Releasing costs the next blob one fresh allocation sized exactly from its
/// declared `raw_size` (see "Sizing policy" above), which is small next to
/// decoding the blob.
pub(crate) fn release_decode_outlier(buf: &mut Vec<u8>, invocation: &crate::host::Recorder) {
    if rejects_oversize(buf.capacity(), &invocation.metrics().decompress) {
        drop(std::mem::take(buf));
    }
}

/// A pool's idle buffers; `retained_bytes` is the sum of their capacities.
#[derive(Default)]
struct IdleBuffers {
    buffers: Vec<Vec<u8>>,
    retained_bytes: usize,
}

/// Owner type for `Bytes::from_owner` that returns its buffer to a
/// [`DecompressPool`] on drop instead of freeing it.
struct PooledBuffer {
    vec: Vec<u8>,
    pool: Arc<DecompressPool>,
}

impl AsRef<[u8]> for PooledBuffer {
    fn as_ref(&self) -> &[u8] {
        &self.vec
    }
}

impl Drop for PooledBuffer {
    fn drop(&mut self) {
        let v = std::mem::take(&mut self.vec);
        self.pool.put(v);
    }
}

/// Get a decompression buffer - from the pool if available, otherwise fresh.
pub(crate) fn pool_get(pool: Option<&Arc<DecompressPool>>, capacity: usize) -> Vec<u8> {
    match pool {
        Some(p) => {
            let mut buf = p.get();
            // Pooled buffers are cleared on return. `reserve_exact` is relative
            // to length, so this asks for the full hint, and never doubles a
            // recycled buffer that is slightly too small.
            buf.reserve_exact(capacity);
            buf
        }
        None => Vec::with_capacity(capacity),
    }
}

/// Wrap decoded bytes as `Bytes` - returning to pool on drop if pooled.
pub(crate) fn pool_wrap(decoded: Vec<u8>, pool: Option<&Arc<DecompressPool>>) -> Bytes {
    match pool {
        Some(p) => Bytes::from_owner(PooledBuffer {
            vec: decoded,
            pool: Arc::clone(p),
        }),
        None => Bytes::from(decoded),
    }
}

/// Clamp a writer-declared `raw_size` capacity hint to the decompressed-content
/// cap.
///
/// `raw_size` is an unvalidated `int32` read straight off the wire, so a hostile
/// or corrupt blob can declare up to 2 GiB and drive the `Vec::reserve` that
/// precedes decompression into an outsized allocation - before the inflation
/// bound below ever runs. No legitimate blob decompresses past
/// `MAX_BLOB_MESSAGE_SIZE`, so any hint above it is a lie and clamping loses
/// nothing: a truthful hint below the cap still pre-sizes exactly.
pub(super) fn clamp_capacity_hint(hint: usize) -> usize {
    #[allow(clippy::cast_possible_truncation)]
    let cap = MAX_BLOB_MESSAGE_SIZE as usize;
    hint.min(cap)
}

/// The zstd error codes the decode loop tells apart, as `size_t` values
/// (`-ZSTD_error_*`), the form `SafeResult` carries.
const ZSTD_DST_TOO_SMALL: usize =
    (zstd_safe::zstd_sys::ZSTD_ErrorCode::ZSTD_error_dstSize_tooSmall as usize).wrapping_neg();
const ZSTD_MEMORY_ALLOCATION: usize =
    (zstd_safe::zstd_sys::ZSTD_ErrorCode::ZSTD_error_memory_allocation as usize).wrapping_neg();

/// Decompress zstd data into `buf` (appending after its current length),
/// bounded during decompression, on the thread's reusable context.
///
/// The payload is already in memory, so this is one-shot
/// `ZSTD_decompressDCtx`, which decodes every frame of the payload
/// (concatenated and skippable frames included) straight into the
/// destination, with no streaming window copy and no per-blob context.
/// Truncated frames and trailing bytes that are not a frame are refused by
/// zstd itself, which requires the whole input to be consumed.
///
/// # The bound
///
/// One-shot decoding writes at most the destination's size, so the
/// destination is the bound, and it is never larger than the budget
/// (`MAX_BLOB_MESSAGE_SIZE + 1` bytes past `start`; the surplus byte tells
/// "at the cap" from "over the cap"):
///
/// * Normally the destination is `buf`'s spare capacity, used only while
///   that is at most the budget. A caller's recycled buffer can carry more
///   spare capacity than the budget, which is why capacity alone is not
///   trusted (the same hazard `zlib_decompress_into` documents).
/// * A destination too small for the output (an absent or low `raw_size`
///   with a frame that records no content size) grows geometrically up to
///   the budget and the payload is decoded again from the start. Only
///   size-unknown input pays this; pbfhogg's writer records the content size.
///   Hostile input can make the retries rescan a long payload, a cost bounded
///   by the cap and paid only by input that is refused or mis-declared.
/// * If the capacity ever reaches past the budget, `buf` is resized to the
///   budget and the payload decoded into that explicitly bounded slice.
///
/// On every error `buf` is truncated back to `start`. For a payload that is
/// both corrupt and over the cap, which refusal wins is zstd's order of
/// detection; both are hard errors.
fn zstd_decompress_into(compressed: &[u8], buf: &mut Vec<u8>) -> Result<()> {
    let start = buf.len();
    let result = ZSTD_DECOMPRESS.with_borrow_mut(|slot| {
        let dctx = match slot {
            Some(dctx) => dctx,
            None => slot.insert(
                zstd_safe::DCtx::try_create()
                    .ok_or_else(|| std::io::Error::from(std::io::ErrorKind::OutOfMemory))?,
            ),
        };
        zstd_decode_bounded(dctx, compressed, buf, start)
    });
    if result.is_err() {
        buf.truncate(start);
    }
    result
}

#[allow(clippy::cast_possible_truncation)] // MAX_BLOB_MESSAGE_SIZE is 32 MiB
fn zstd_decode_bounded(
    dctx: &mut zstd_safe::DCtx<'static>,
    compressed: &[u8],
    buf: &mut Vec<u8>,
    start: usize,
) -> Result<()> {
    let budget = MAX_BLOB_MESSAGE_SIZE as usize + 1;
    if compressed.is_empty() {
        return Err(Error::io_kind(
            std::io::ErrorKind::UnexpectedEof,
            "zstd payload is empty: no frame to decode",
        ));
    }
    // The first frame's recorded content size is the exact size for a
    // single-frame payload; reserve it when the caller's hint fell short.
    if let Ok(Some(n)) = zstd_safe::get_frame_content_size(compressed)
        && let Ok(n) = usize::try_from(n)
        && n < budget
        && buf.capacity() - start < n
    {
        buf.reserve_exact(n);
    }
    loop {
        let spare = buf.capacity() - start;
        if spare > budget {
            return zstd_decode_into_slice(dctx, compressed, buf, start, budget);
        }
        let mut dst = Cursor::new(&mut *buf);
        // Position the cursor at the end of the content, which is `start`.
        std::io::Seek::seek(&mut dst, std::io::SeekFrom::End(0))?;
        match dctx.decompress(&mut dst, compressed) {
            Ok(n) => return zstd_size_within_cap(n),
            Err(ZSTD_DST_TOO_SMALL) if spare >= budget => {
                return Err(zstd_too_big());
            }
            Err(ZSTD_DST_TOO_SMALL) => {
                // `buf.len()` is still `start`: a failed call sets no length.
                let want = spare.saturating_mul(2).max(64 * 1024).min(budget);
                buf.reserve_exact(want);
            }
            Err(code) => return Err(zstd_error(code)),
        }
    }
}

/// The rare path: decode into `buf[start..start + budget]`, resized once
/// (zeroing at most the budget), so the slice length bounds the output
/// whatever `buf`'s capacity. Truncates to the decoded end on success.
fn zstd_decode_into_slice(
    dctx: &mut zstd_safe::DCtx<'static>,
    compressed: &[u8],
    buf: &mut Vec<u8>,
    start: usize,
    budget: usize,
) -> Result<()> {
    buf.resize(start + budget, 0);
    match dctx.decompress(&mut buf[start..], compressed) {
        Ok(n) => {
            buf.truncate(start + n);
            zstd_size_within_cap(n)
        }
        Err(ZSTD_DST_TOO_SMALL) => Err(zstd_too_big()),
        Err(code) => Err(zstd_error(code)),
    }
}

fn zstd_size_within_cap(n: usize) -> Result<()> {
    let size = n as u64;
    if size > MAX_BLOB_MESSAGE_SIZE {
        return Err(new_blob_error(BlobError::MessageTooBig { size }));
    }
    Ok(())
}

/// The output ran out of the budget: decoding stopped at the bound, so the
/// true size is unknown by design and `size` reports the boundary, as the
/// zlib branch does.
fn zstd_too_big() -> Error {
    new_blob_error(BlobError::MessageTooBig {
        size: MAX_BLOB_MESSAGE_SIZE + 1,
    })
}

fn zstd_error(code: usize) -> Error {
    if code == ZSTD_MEMORY_ALLOCATION {
        return Error::io_kind(std::io::ErrorKind::OutOfMemory, "zstd could not allocate");
    }
    Error::invalid_data(format!(
        "zstd decompress error: {}",
        zstd_safe::get_error_name(code)
    ))
}

/// Decompress zlib data into `buf` using the thread-local reusable decompressor.
///
/// Resets the decompressor state between calls instead of allocating a fresh
/// ~32 KB inflate state per blob.
///
/// Two adversarial-input bounds are enforced *by construction*, both inside the
/// inflate loop rather than after it:
///
/// * **Output size.** Growth stops one byte past `MAX_BLOB_MESSAGE_SIZE` and
///   the surplus byte is reported as `MessageTooBig`. Inflating a decompression
///   bomb to completion in order to discover it was too big has already done
///   the damage the cap exists to prevent.
/// * **Progress.** `Decompress::decompress_vec` reports a truncated deflate
///   stream (input exhausted with no final block) as `Ok(Status::BufError)`,
///   not `Err`. With the input empty and output space still available, the loop
///   would then consume nothing, produce nothing and never see `StreamEnd` -
///   spinning at 100 % CPU forever. An iteration that moves neither counter is
///   terminal and surfaces as a typed error.
///
/// # Why the budget cannot be left to the destination buffer
///
/// `decompress_vec` fills the destination to its *capacity*, so capacity - not
/// any limit this function computes - is what actually bounds one inflate step.
/// Every caller here hands in a reusable, caller-owned buffer whose capacity is
/// a function of what previous blobs happened to need, so a buffer that already
/// carries more than `MAX_BLOB_MESSAGE_SIZE` of spare capacity would let a bomb
/// inflate to that capacity in a single call, before the loop ever re-checked.
/// The same holds after every reserve: the loop asks for at most the bytes
/// left in the budget, but `reserve_exact` does not promise to allocate no
/// more. So whenever the capacity reaches past the budget - on entry, or
/// after a reserve - the rest of the stream is inflated into an explicitly
/// bounded slice instead ([`zlib_inflate_into_slice`]), whose length, not the
/// allocation, caps every step. No caller precondition remains.
// MAX_BLOB_MESSAGE_SIZE is 32 MiB, so the cast is exact on any target this
// crate builds for; the same allow covers `clamp_capacity_hint` above.
#[allow(clippy::cast_possible_truncation)]
fn zlib_decompress_into(compressed: &[u8], buf: &mut Vec<u8>) -> Result<()> {
    let budget = MAX_BLOB_MESSAGE_SIZE as usize + 1;
    ZLIB_DECOMPRESS.with_borrow_mut(|decompress| {
        decompress.reset(true);
        let start = buf.len();
        let limit = start
            .checked_add(budget)
            .ok_or_else(|| Error::internal("zlib destination offset overflows usize"))?;
        let mut input = compressed;
        loop {
            if buf.len() >= limit {
                return Err(zlib_too_big(buf, limit));
            }
            if buf.len() == buf.capacity() {
                // Double, but never ask past the bound.
                let want = buf.capacity().max(4096).min(limit - buf.len());
                buf.reserve_exact(want);
            }
            if buf.capacity() > limit {
                // Rare: a caller's buffer an earlier blob grew past the
                // budget's worth of spare capacity (the decode pool drops
                // buffers above `DECOMPRESS_POOL_MAX_RETAINED_CAPACITY`, under
                // the budget, so its buffers never get here), or an allocator
                // that gave more than was asked for.
                let pos = buf.len();
                let (pos, result) = zlib_inflate_into_slice(decompress, input, buf, pos, limit);
                buf.truncate(pos);
                result?;
                return zlib_size_within_cap(start, pos);
            }
            let before_in = decompress.total_in();
            let before_out = buf.len();
            let status = decompress
                .decompress_vec(input, buf, flate2::FlushDecompress::None)
                .map_err(|e| Error::invalid_data_with("zlib decompress error", e))?;
            let consumed = (decompress.total_in() - before_in) as usize;
            input = &input[consumed..];
            if matches!(status, flate2::Status::StreamEnd) {
                break;
            }
            if consumed == 0 && buf.len() == before_out {
                return Err(zlib_truncated(decompress, buf.len() - start));
            }
        }
        zlib_size_within_cap(start, buf.len())
    })
}

/// Inflate the rest of `input` into `buf[pos..limit]` - `buf` resized to
/// `limit` once, zeroing at most the budget - so no step can write past
/// `limit` whatever `buf`'s capacity. Returns the end of the decompressed
/// bytes and the outcome; the caller truncates `buf` to that end on every
/// outcome, so the zero fill never shows as content.
#[allow(clippy::cast_possible_truncation)] // the deltas are bounded by input.len() and limit - pos
fn zlib_inflate_into_slice(
    decompress: &mut flate2::Decompress,
    mut input: &[u8],
    buf: &mut Vec<u8>,
    mut pos: usize,
    limit: usize,
) -> (usize, Result<()>) {
    buf.resize(limit, 0);
    let result = loop {
        if pos >= limit {
            break Err(new_blob_error(BlobError::MessageTooBig {
                size: MAX_BLOB_MESSAGE_SIZE + 1,
            }));
        }
        let before_in = decompress.total_in();
        let before_out = decompress.total_out();
        let status =
            match decompress.decompress(input, &mut buf[pos..limit], flate2::FlushDecompress::None)
            {
                Ok(status) => status,
                Err(e) => break Err(Error::invalid_data_with("zlib decompress error", e)),
            };
        let consumed = (decompress.total_in() - before_in) as usize;
        let produced = (decompress.total_out() - before_out) as usize;
        input = &input[consumed..];
        pos += produced;
        if matches!(status, flate2::Status::StreamEnd) {
            // The size refusal is the caller's (`zlib_size_within_cap`): a
            // stream may end on the call that reached `limit`.
            break Ok(());
        }
        if consumed == 0 && produced == 0 {
            // `total_out` counts from the stream's reset, like the caller's
            // `buf.len() - start`.
            break Err(zlib_truncated(decompress, decompress.total_out() as usize));
        }
    };
    (pos, result)
}

/// The output passed the cap: inflation stopped at the detection point
/// rather than ran to completion, so the true decompressed size is unknown by
/// design; `size` reports the one-byte-past-the-cap boundary. For a payload
/// that is merely one byte over, that is the exact size - matching the Raw
/// and Zstd branches.
fn zlib_too_big(buf: &mut Vec<u8>, limit: usize) -> Error {
    buf.truncate(limit);
    new_blob_error(BlobError::MessageTooBig {
        size: MAX_BLOB_MESSAGE_SIZE + 1,
    })
}

/// No input consumed, no output produced, no stream end: the deflate stream
/// cannot be completed from the bytes we have.
fn zlib_truncated(decompress: &flate2::Decompress, decompressed: usize) -> Error {
    Error::io_kind(
        std::io::ErrorKind::UnexpectedEof,
        format!(
            "zlib stream ended before the final deflate block: \
             {} compressed bytes consumed, {decompressed} bytes decompressed",
            decompress.total_in(),
        ),
    )
}

/// Refuse a stream that ended past the cap.
fn zlib_size_within_cap(start: usize, end: usize) -> Result<()> {
    let size = (end - start) as u64;
    if size > MAX_BLOB_MESSAGE_SIZE {
        return Err(new_blob_error(BlobError::MessageTooBig { size }));
    }
    Ok(())
}

/// Decompress a parsed Blob protobuf into a caller-provided buffer.
#[allow(clippy::cast_sign_loss)]
pub(super) fn decompress_parsed_blob_into(blob: &WireBlob, buf: &mut Vec<u8>) -> Result<()> {
    decompress_parsed_blob_body(blob, buf)?;
    // A `raw_size` that disagrees with what actually came out is a corruption
    // signal, not a stale hint - see `check_raw_size`.
    super::blob_wire::check_raw_size(blob.raw_size, buf.len())
}

/// The raw arm accepts a payload at the limit, like the compressed codecs.
pub(super) fn check_raw_payload_limit(len: usize) -> Result<()> {
    let size = len as u64;
    if size > MAX_BLOB_MESSAGE_SIZE {
        return Err(new_blob_error(BlobError::MessageTooBig { size }));
    }
    Ok(())
}

#[allow(clippy::cast_sign_loss)]
fn decompress_parsed_blob_body(blob: &WireBlob, buf: &mut Vec<u8>) -> Result<()> {
    buf.clear();
    match &blob.data {
        Some(BlobData::Raw(bytes)) => {
            // Copied because the pooled block appends its tables to this
            // buffer; `DecodedPayload::into_scratch` records why keeping the
            // body instead was declined.
            check_raw_payload_limit(bytes.len())?;
            buf.reserve_exact(bytes.len());
            buf.extend_from_slice(bytes);
            Ok(())
        }
        Some(BlobData::Zlib(bytes)) => {
            let cap = blob.estimated_capacity();
            if cap > 0 {
                // `buf` was cleared above, so reserve the full hint to ensure
                // it can hold the decoded payload before inflation.
                buf.reserve_exact(cap);
            }
            zlib_decompress_into(bytes, buf)
        }
        Some(BlobData::Zstd(bytes)) => {
            let cap = blob.estimated_capacity();
            if cap > 0 {
                // `buf` was cleared above, so reserve the full hint to ensure
                // it can hold the decoded payload before inflation.
                buf.reserve_exact(cap);
            }
            zstd_decompress_into(bytes, buf)
        }
        None => Err(new_blob_error(BlobError::Empty)),
    }
}

/// A decoded payload backed by the input for raw blobs or by reusable
/// worker scratch for compressed blobs.
#[must_use]
pub(crate) struct DecodedPayload<'raw, 'scratch> {
    raw: Option<&'raw [u8]>,
    scratch: &'scratch mut Vec<u8>,
}

impl<'raw, 'scratch> DecodedPayload<'raw, 'scratch> {
    pub(crate) fn as_bytes(&self) -> &[u8] {
        self.raw.unwrap_or(self.scratch)
    }

    pub(crate) fn into_vec(self) -> Vec<u8> {
        std::mem::take(self.into_scratch())
    }

    /// The payload, still borrowed from the input when it was raw; a
    /// compressed payload's decoded `Vec` is taken out of the scratch. For a
    /// caller that may need to own the bytes later, but not on every branch.
    pub(crate) fn into_cow(self) -> std::borrow::Cow<'raw, [u8]> {
        match self.raw {
            Some(bytes) => std::borrow::Cow::Borrowed(bytes),
            None => std::borrow::Cow::Owned(std::mem::take(self.scratch)),
        }
    }

    /// Copy a raw payload into the scratch, for a caller that builds an
    /// owned block from it.
    ///
    /// # Why an owned block still copies a raw payload
    ///
    /// A block appends its offset tables to its payload buffer
    /// (`WireBlock::inline_tables`), so keeping the raw input instead would
    /// need the tables in a second per-block allocation and the input body
    /// (or a leased direct extent) pinned for the block's life. That was
    /// priced and declined: on uncompressed Denmark (bygg, `caed31f5`), a
    /// variant copying every raw payload twice ran level with HEAD on both
    /// owned-block shapes, the worker-local block of `cat --clean
    /// --compression none` (medians 491 vs 506 ms) and the cross-thread
    /// pooled block of `ElementReader::for_each_pipelined` (921-925 vs
    /// 921-927 ms), because the copy runs on decode workers off the critical
    /// path. A caller that only scans or validates the payload borrows it
    /// (`as_bytes`) instead; reference/pipeline.md "PrimitiveBlock
    /// ownership" states that rule.
    fn into_scratch(self) -> &'scratch mut Vec<u8> {
        if let Some(bytes) = self.raw {
            self.scratch.reserve_exact(bytes.len());
            self.scratch.extend_from_slice(bytes);
        }
        self.scratch
    }
}

/// Decode a serialized Blob without copying its raw payload or constructing
/// an intermediate `WireBlob`. Compressed payloads inflate into scratch.
#[cfg_attr(feature = "hotpath", hotpath::measure)]
pub(crate) fn decompress_blob_raw<'raw, 'scratch>(
    raw_blob: &'raw [u8],
    buf: &'scratch mut Vec<u8>,
) -> Result<DecodedPayload<'raw, 'scratch>> {
    buf.clear();
    let BlobEnvelope { payload, raw_size } = BlobEnvelope::parse(raw_blob)?;
    let Some((kind, slice)) = payload else {
        return Err(new_blob_error(BlobError::Empty));
    };
    if kind == PayloadKind::Raw {
        check_raw_payload_limit(slice.len())?;
        super::blob_wire::check_raw_size(raw_size, slice.len())?;
        return Ok(DecodedPayload {
            raw: Some(slice),
            scratch: buf,
        });
    }

    if let Some(rs) = raw_size
        && rs > 0
    {
        #[allow(clippy::cast_sign_loss)]
        buf.reserve_exact(clamp_capacity_hint(rs as usize));
    }
    if kind == PayloadKind::Zlib {
        zlib_decompress_into(slice, buf)?;
    } else {
        zstd_decompress_into(slice, buf)?;
    }
    super::blob_wire::check_raw_size(raw_size, buf.len())?;
    Ok(DecodedPayload {
        raw: None,
        scratch: buf,
    })
}

/// Decode into owned storage for callers that hand the bytes to a block.
pub(crate) fn decompress_blob_raw_into(raw_blob: &[u8], buf: &mut Vec<u8>) -> Result<()> {
    decompress_blob_raw(raw_blob, buf)?.into_scratch();
    Ok(())
}

/// The decode inputs of raw blob bytes (from pread), undecompressed, for a
/// blob equality test, or `None` when the envelope carries no payload.
///
/// The key is everything [`decompress_blob_raw`] reads from the envelope:
/// the compression kind, the declared `raw_size` and the payload bytes. Two
/// blobs with equal keys decode to the same bytes or fail the same way, so a
/// caller may treat them as one blob without decoding either. That is all
/// it promises: this is a comparison, not a validation. It shares
/// [`BlobEnvelope::parse`] with the decoder, so an envelope that does not
/// parse is refused here too, but nothing after the parse runs - not the
/// empty-envelope refusal, the raw payload size cap, decompression or the
/// `raw_size` cross-check. A corrupt blob compared equal to another is
/// believed (diff's byte-equality shortcut documents that). Borrowed, so a
/// failed comparison costs no copy.
pub(crate) fn raw_blob_payload(raw_blob: &[u8]) -> Result<Option<BlobDecodeKey<'_>>> {
    let BlobEnvelope { payload, raw_size } = BlobEnvelope::parse(raw_blob)?;
    Ok(payload.map(|(kind, bytes)| BlobDecodeKey {
        kind,
        raw_size,
        bytes,
    }))
}

/// What [`raw_blob_payload`] compares: every envelope input to the decoder.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct BlobDecodeKey<'a> {
    kind: PayloadKind,
    raw_size: Option<i32>,
    bytes: &'a [u8],
}

/// Decompress a parsed WireBlob into an owned `Bytes`.
pub(crate) fn decompress_blob(
    blob: &WireBlob,
    pool: Option<&Arc<DecompressPool>>,
) -> Result<Bytes> {
    let decoded = decompress_blob_body(blob, pool)?;
    super::blob_wire::check_raw_size(blob.raw_size, decoded.len())?;
    Ok(decoded)
}

fn decompress_blob_body(blob: &WireBlob, pool: Option<&Arc<DecompressPool>>) -> Result<Bytes> {
    match &blob.data {
        Some(BlobData::Raw(bytes)) => {
            let size = bytes.len() as u64;
            if size > MAX_BLOB_MESSAGE_SIZE {
                Err(new_blob_error(BlobError::MessageTooBig { size }))
            } else {
                Ok(bytes.clone())
            }
        }
        Some(BlobData::Zlib(bytes)) => {
            let est = blob.estimated_capacity();
            let capacity = if est > 0 {
                est
            } else {
                clamp_capacity_hint(bytes.len().saturating_mul(DECOMPRESS_EXPANSION_GUESS))
            };
            let mut decoded_bytes = pool_get(pool, capacity);
            zlib_decompress_into(bytes, &mut decoded_bytes)?;
            Ok(pool_wrap(decoded_bytes, pool))
        }
        Some(BlobData::Zstd(bytes)) => {
            let est = blob.estimated_capacity();
            let capacity = if est > 0 {
                est
            } else {
                clamp_capacity_hint(bytes.len().saturating_mul(DECOMPRESS_EXPANSION_GUESS))
            };
            let mut decoded_bytes = pool_get(pool, capacity);
            zstd_decompress_into(bytes, &mut decoded_bytes)?;
            Ok(pool_wrap(decoded_bytes, pool))
        }
        None => Err(new_blob_error(BlobError::Empty)),
    }
}

/// Decompress a WireBlob into a caller-owned buffer.
///
/// Avoids the Bytes->Vec round-trip of `decompress_blob()` + `.to_vec()`.
/// The buffer is cleared and refilled; its backing allocation is retained
/// across calls for sequential decode loops.
pub(crate) fn decompress_wire_blob_into(blob: &WireBlob, buf: &mut Vec<u8>) -> Result<()> {
    buf.clear();
    match &blob.data {
        Some(BlobData::Raw(bytes)) => {
            let size = bytes.len() as u64;
            if size > MAX_BLOB_MESSAGE_SIZE {
                return Err(new_blob_error(BlobError::MessageTooBig { size }));
            }
            buf.reserve_exact(bytes.len());
            buf.extend_from_slice(bytes);
        }
        Some(BlobData::Zlib(bytes)) => {
            let est = blob.estimated_capacity();
            if est > 0 {
                buf.reserve_exact(est);
            }
            zlib_decompress_into(bytes, buf)?;
        }
        Some(BlobData::Zstd(bytes)) => {
            let est = blob.estimated_capacity();
            if est > 0 {
                buf.reserve_exact(est);
            }
            zstd_decompress_into(bytes, buf)?;
        }
        None => return Err(new_blob_error(BlobError::Empty)),
    }
    super::blob_wire::check_raw_size(blob.raw_size, buf.len())
}

// Tests use `unwrap()` throughout because panicking is the correct failure mode
// for unit tests. See the note in `blob_wire.rs`'s test module for the rationale
// and the crate-wide `unwrap_used = "deny"` exemption.
#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::cast_possible_truncation)]
mod tests {
    use super::{
        BlobData, DecompressPool, MAX_BLOB_MESSAGE_SIZE, WireBlob, decompress_blob,
        decompress_parsed_blob_into, decompress_wire_blob_into, pool_get,
    };
    use crate::error::{BlobError, ErrorKind};
    use bytes::Bytes;

    /// Which `BlobData` variant a boundary case exercises.
    #[derive(Clone, Copy, Debug)]
    enum Kind {
        Raw,
        Zlib,
        Zstd,
    }

    fn zlib_compress(data: &[u8]) -> Vec<u8> {
        use flate2::Compression;
        use flate2::write::ZlibEncoder;
        use std::io::Write as _;
        let mut e = ZlibEncoder::new(Vec::new(), Compression::fast());
        e.write_all(data).unwrap();
        e.finish().unwrap()
    }

    fn zstd_compress(data: &[u8]) -> Vec<u8> {
        zstd::stream::encode_all(std::io::Cursor::new(data), 1).unwrap()
    }

    #[test]
    fn pooled_buffer_reserves_the_requested_capacity() {
        let pool = DecompressPool::new(&crate::host::Call::detached());
        let buffer = Vec::with_capacity(1024);
        let previous_capacity = buffer.capacity();
        pool.put(buffer);

        let requested_capacity = previous_capacity + 1;
        let buffer = pool_get(Some(&pool), requested_capacity);

        assert!(
            buffer.capacity() >= requested_capacity,
            "pooled buffer capacity {} is below requested hint {requested_capacity}",
            buffer.capacity()
        );
    }

    /// A pool counts its drops into the invocation it was built for and no
    /// other, so two invocations in one process keep their totals apart.
    #[test]
    fn pool_drops_count_into_their_own_invocation() {
        use crate::tunables::DECOMPRESS_POOL_MAX_RETAINED_CAPACITY;
        use std::sync::atomic::Ordering::Relaxed;
        let ours = crate::host::Call::detached();
        let other = crate::host::Call::detached();
        let pool = DecompressPool::new(&ours);
        let _other_pool = DecompressPool::new(&other);
        pool.put(Vec::with_capacity(
            DECOMPRESS_POOL_MAX_RETAINED_CAPACITY + 1,
        ));
        let ours = &ours.metrics().decompress;
        assert_eq!(ours.oversize_drops.load(Relaxed), 1);
        assert!(ours.oversize_drop_capacity_bytes.load(Relaxed) > 0);
        assert_eq!(other.metrics().decompress.oversize_drops.load(Relaxed), 0);
    }

    /// A worker-kept decode buffer follows the pool's per-buffer limit: one
    /// past it is freed and counted as the pool counts its own drops, one at
    /// the limit is kept.
    #[test]
    fn a_kept_decode_buffer_follows_the_pool_limit() {
        use crate::tunables::DECOMPRESS_POOL_MAX_RETAINED_CAPACITY;
        use std::sync::atomic::Ordering::Relaxed;
        let call = crate::host::Call::detached();

        let mut kept = Vec::with_capacity(DECOMPRESS_POOL_MAX_RETAINED_CAPACITY);
        let capacity = kept.capacity();
        kept.extend_from_slice(b"last blob");
        super::release_decode_outlier(&mut kept, &call);
        assert_eq!(kept.capacity(), capacity);

        let mut outlier: Vec<u8> = Vec::with_capacity(DECOMPRESS_POOL_MAX_RETAINED_CAPACITY + 1);
        super::release_decode_outlier(&mut outlier, &call);
        assert_eq!(outlier.capacity(), 0);

        let metrics = &call.metrics().decompress;
        assert_eq!(metrics.oversize_drops.load(Relaxed), 1);
        assert!(
            metrics.oversize_drop_capacity_bytes.load(Relaxed)
                > DECOMPRESS_POOL_MAX_RETAINED_CAPACITY as u64
        );
    }

    /// Build a `WireBlob` whose *decompressed* payload is exactly `payload`.
    /// The Raw variant stores it verbatim; Zlib/Zstd store the compressed form
    /// and declare `raw_size` so the helpers pre-size their output buffer.
    fn make_blob(kind: Kind, payload: &[u8]) -> WireBlob {
        let raw_size = Some(i32::try_from(payload.len()).unwrap());
        match kind {
            Kind::Raw => WireBlob {
                data: Some(BlobData::Raw(Bytes::copy_from_slice(payload))),
                raw_size,
            },
            Kind::Zlib => WireBlob {
                data: Some(BlobData::Zlib(Bytes::from(zlib_compress(payload)))),
                raw_size,
            },
            Kind::Zstd => WireBlob {
                data: Some(BlobData::Zstd(Bytes::from(zstd_compress(payload)))),
                raw_size,
            },
        }
    }

    #[allow(
        clippy::needless_pass_by_value,
        reason = "call sites pass fresh results; the error is only inspected"
    )]
    fn assert_too_big(result: crate::error::Result<()>, expected_size: u64) {
        match result.as_ref().map_err(crate::error::Error::kind) {
            Err(ErrorKind::Blob(BlobError::MessageTooBig { size })) => {
                assert_eq!(
                    *size, expected_size,
                    "surfaced size must be the payload size"
                );
            }
            other => panic!("expected MessageTooBig, got {other:?}"),
        }
    }

    /// A decompressed payload at exactly `MAX_BLOB_MESSAGE_SIZE` is accepted, and
    /// one byte over is rejected with `MessageTooBig`, for Raw, Zlib, and Zstd -
    /// across every helper that decodes a `WireBlob`. This pins the boundary the
    /// copy-removal refactor had to preserve: the sequential
    /// (`decompress_wire_blob_into`) and pipelined (`decompress_parsed_blob_into`)
    /// routes must agree with each other and with
    /// the `decompress_blob` Bytes route on the exact-cap decision. Before the
    /// fix, `decompress_parsed_blob_into` used a strict `<` for Raw and rejected an
    /// exact-cap Raw blob the other helpers accepted.
    #[test]
    fn decompress_helpers_agree_at_message_size_boundary() {
        let cap = MAX_BLOB_MESSAGE_SIZE as usize;

        for kind in [Kind::Raw, Kind::Zlib, Kind::Zstd] {
            // Exactly at the cap: every helper accepts and yields `cap` bytes.
            let at_cap = vec![0u8; cap];
            let blob = make_blob(kind, &at_cap);

            let mut into = Vec::new();
            decompress_wire_blob_into(&blob, &mut into)
                .unwrap_or_else(|e| panic!("{kind:?} wire_blob_into at cap: {e:?}"));
            assert_eq!(into.len(), cap, "{kind:?} wire_blob_into length at cap");

            let mut parsed = Vec::new();
            decompress_parsed_blob_into(&blob, &mut parsed)
                .unwrap_or_else(|e| panic!("{kind:?} parsed_blob_into at cap: {e:?}"));
            assert_eq!(parsed.len(), cap, "{kind:?} parsed_blob_into length at cap");

            let bytes = decompress_blob(&blob, None)
                .unwrap_or_else(|e| panic!("{kind:?} decompress_blob at cap: {e:?}"));
            assert_eq!(bytes.len(), cap, "{kind:?} decompress_blob length at cap");

            // One byte over the cap: every helper rejects with the same typed
            // error and surfaces the over-cap size verbatim.
            let over_len = cap + 1;
            let over = vec![0u8; over_len];
            let blob = make_blob(kind, &over);

            let mut into = Vec::new();
            assert_too_big(decompress_wire_blob_into(&blob, &mut into), over_len as u64);

            let mut parsed = Vec::new();
            assert_too_big(
                decompress_parsed_blob_into(&blob, &mut parsed),
                over_len as u64,
            );

            assert_too_big(decompress_blob(&blob, None).map(|_| ()), over_len as u64);
        }
    }

    /// A payload with a known content (frame records its size).
    fn zstd_sized(data: &[u8]) -> Vec<u8> {
        zstd::bulk::compress(data, 1).unwrap()
    }

    /// The one-shot decoder's input shapes: a size-recorded frame, a
    /// streaming frame (no content size) into an empty buffer, concatenated
    /// and skippable frames, each appended after an existing prefix.
    #[test]
    fn zstd_decodes_every_frame_shape_after_a_prefix() {
        let a: Vec<u8> = (0..200_000u32).map(|i| (i % 251) as u8).collect();
        let b = b"second frame".repeat(1000);
        let mut concatenated = zstd_compress(&a);
        // A skippable frame: magic 0x184D2A50, 4-byte length, payload.
        concatenated.extend_from_slice(&0x184D_2A50u32.to_le_bytes());
        concatenated.extend_from_slice(&3u32.to_le_bytes());
        concatenated.extend_from_slice(b"xyz");
        concatenated.extend_from_slice(&zstd_sized(&b));
        let mut both = a.clone();
        both.extend_from_slice(&b);
        for (input, expected) in [
            (zstd_sized(&a), &a),
            (zstd_compress(&a), &a),
            (concatenated, &both),
        ] {
            let mut buf = b"prefix".to_vec();
            super::zstd_decompress_into(&input, &mut buf).unwrap();
            assert_eq!(&buf[..6], b"prefix");
            assert_eq!(&buf[6..], &expected[..]);
        }
    }

    /// Corrupt input is refused, the buffer is rolled back to its prefix,
    /// and the thread's context decodes the next valid payload correctly.
    #[test]
    fn zstd_refusals_roll_back_and_leave_the_context_usable() {
        let data = b"payload bytes ".repeat(5000);
        let good = zstd_sized(&data);
        let truncated = good[..good.len() - 3].to_vec();
        let mut trailing = good.clone();
        trailing.extend_from_slice(b"junk");
        // A flipped byte is not in the list: without a frame checksum zstd
        // cannot see every corruption, and neither could the streaming
        // decoder this replaced.
        let empty_refusal = super::zstd_decompress_into(&[], &mut Vec::new());
        assert!(
            matches!(
                empty_refusal.as_ref().map_err(crate::error::Error::kind),
                Err(ErrorKind::Io(e)) if e.kind() == std::io::ErrorKind::UnexpectedEof
            ),
            "{empty_refusal:?}"
        );
        for bad in [Vec::new(), truncated, trailing, b"not zstd".to_vec()] {
            let mut buf = b"keep".to_vec();
            let refusal = super::zstd_decompress_into(&bad, &mut buf);
            let kind = refusal.as_ref().map_err(crate::error::Error::kind);
            assert!(
                matches!(kind, Err(ErrorKind::InvalidData { .. } | ErrorKind::Io(_))),
                "{refusal:?}"
            );
            assert_eq!(buf, b"keep");
            let mut next = Vec::new();
            super::zstd_decompress_into(&good, &mut next).unwrap();
            assert_eq!(next, data);
        }
    }

    /// A buffer carrying more spare capacity than the budget cannot widen
    /// the bound: a bomb still stops at one byte past the cap, and a normal
    /// payload still decodes on that buffer.
    #[test]
    fn a_prewarmed_buffer_cannot_widen_the_zstd_bound() {
        let cap = MAX_BLOB_MESSAGE_SIZE as usize;
        let bomb = zstd_compress(&vec![0u8; cap + 4096]);
        let mut buf: Vec<u8> = Vec::with_capacity(cap * 2);
        assert_too_big(
            super::zstd_decompress_into(&bomb, &mut buf),
            MAX_BLOB_MESSAGE_SIZE + 1,
        );
        assert!(buf.is_empty());
        let data = b"small".repeat(100);
        super::zstd_decompress_into(&zstd_sized(&data), &mut buf).unwrap();
        assert_eq!(buf, data);
    }

    /// Hand-encode a `Blob` protobuf from `(field, payload)` pairs, so a test
    /// can build the two-payload-field envelope no writer produces.
    fn encode_blob(fields: &[(u32, &[u8])]) -> Vec<u8> {
        let mut out = Vec::new();
        for (field, payload) in fields {
            out.push(u8::try_from((field << 3) | 2).unwrap());
            let mut len = payload.len() as u64;
            loop {
                let mut byte = (len & 0x7f) as u8;
                len >>= 7;
                if len != 0 {
                    byte |= 0x80;
                }
                out.push(byte);
                if len == 0 {
                    break;
                }
            }
            out.extend_from_slice(payload);
        }
        out
    }

    /// A `Blob` carrying two payload fields is rejected by both parsers.
    ///
    /// The three payload fields are three encodings of one payload, so a blob
    /// carrying two of them has no defined content. The two parsers used to
    /// disagree about it and neither rejected it: `WireBlob::parse` was
    /// last-field-wins, so `raw` + `zlib_data` decoded as the zlib content,
    /// while `decompress_blob_raw_into` returned on the first `raw` field it saw
    /// and decoded the same bytes as the raw content. One adversarial blob,
    /// two different blocks, decided by which read path reached it.
    ///
    /// The fixture puts distinguishable content in each field precisely so a
    /// regression that picks a winner instead of rejecting shows up as the
    /// wrong bytes rather than as a silent pass: `decompress_blob_raw_into` writes
    /// into `out`, so its content is asserted too.
    #[test]
    fn a_blob_with_two_payload_fields_is_rejected_by_both_parsers() {
        let zlib = zlib_compress(b"from-zlib");
        let blob = encode_blob(&[(1, b"from-raw"), (3, &zlib)]);

        let mut out = Vec::new();
        let err = super::decompress_blob_raw_into(&blob, &mut out)
            .expect_err("decompress_blob_raw_into must reject a two-payload blob");
        assert!(
            matches!(err.kind(), ErrorKind::WireFormat { msg } if msg.contains("more than one of the mutually exclusive payload fields")),
            "a multi-payload Blob must be a wire-format error"
        );
        assert!(
            out.is_empty(),
            "no payload may be produced for an ambiguous blob, got {out:?}"
        );

        crate::test_support::assert_err_kind!(
            WireBlob::parse_slice(&blob),
            crate::ErrorKind::WireFormat { msg } if msg.contains("more than one of the mutually exclusive payload fields"),
            "WireBlob::parse must reject a two-payload blob too"
        );

        // Field order reversed: the defect was order-dependent, so both orders
        // have to be covered or the test only pins half the fix.
        let reversed = encode_blob(&[(3, &zlib), (1, b"from-raw")]);
        let mut out = Vec::new();
        crate::test_support::assert_err_kind!(
            super::decompress_blob_raw_into(&reversed, &mut out),
            crate::ErrorKind::WireFormat { msg } if msg.contains("more than one of the mutually exclusive payload fields"),
            "decompress_blob_raw_into must reject either field order"
        );
        crate::test_support::assert_err_kind!(
            WireBlob::parse_slice(&reversed),
            crate::ErrorKind::WireFormat { msg } if msg.contains("more than one of the mutually exclusive payload fields"),
            "WireBlob::parse must reject either field order"
        );

        // A single payload field with the same content still decodes, so the
        // rejection costs a conforming blob nothing.
        let single = encode_blob(&[(1, b"from-raw")]);
        let mut out = Vec::new();
        let payload = super::decompress_blob_raw(&single, &mut out)
            .expect("a single-payload blob still decodes");
        assert_eq!(payload.as_bytes(), b"from-raw");
        assert_eq!(payload.as_bytes().as_ptr(), single[2..].as_ptr());
        assert!(out.is_empty());
    }

    /// Run a serialized Blob through every envelope route: direct
    /// decompression, the payload comparison helper and the owned parser.
    /// Returns the direct route's output, or `None` when both decoding routes
    /// refuse. The comparison must accept whatever decode accepts; it may
    /// accept what decode refuses, since it validates nothing past the parse.
    fn every_route(blob: &[u8]) -> Option<Vec<u8>> {
        let mut out = Vec::new();
        let direct = super::decompress_blob_raw_into(blob, &mut out);
        let compared = super::raw_blob_payload(blob);
        let owned = WireBlob::parse_slice(blob).and_then(|b| super::decompress_blob(&b, None));
        match (&direct, &owned) {
            (Ok(()), Ok(bytes)) => {
                assert_eq!(&out[..], &bytes[..], "routes decoded different bytes");
                assert!(compared.is_ok(), "comparison refused what decode accepts");
                Some(out)
            }
            (Err(_), Err(_)) => None,
            _ => panic!("routes disagree: direct {direct:?}, owned {owned:?}"),
        }
    }

    #[test]
    fn known_blob_fields_with_another_wire_type_are_unknown_fields() {
        // Field 1 with reserved wire type 6 (tag 0x0e): used to be read as a
        // raw payload. Now refused by every route, the comparison included.
        let mut reserved = encode_blob(&[(1, b"from-raw")]);
        reserved[0] = 0x0e;
        assert!(every_route(&reserved).is_none());
        crate::test_support::assert_err_kind!(
            super::raw_blob_payload(&reserved),
            crate::ErrorKind::WireFormat {
                msg: "unknown wire type"
            }
        );

        // Field 1 as a varint is not a payload: the envelope is empty.
        let varint_raw = [0x08, 0x05];
        let mut out = Vec::new();
        let err = super::decompress_blob_raw_into(&varint_raw, &mut out).expect_err("no payload");
        assert!(
            matches!(err.kind(), ErrorKind::Blob(BlobError::Empty)),
            "{err:?}"
        );
        assert!(matches!(super::raw_blob_payload(&varint_raw), Ok(None)));

        // ... and beside a real payload it is skipped, not a second payload.
        let mut beside = vec![0x08, 0x05];
        beside.extend(encode_blob(&[(1, b"from-raw")]));
        assert_eq!(every_route(&beside).as_deref(), Some(&b"from-raw"[..]));

        // A length-delimited field 2 is not a raw_size: skipped, so a value
        // that would have been a lying size no longer refuses the blob.
        let mut ld_size = encode_blob(&[(1, b"from-raw")]);
        ld_size.extend(encode_blob(&[(2, &[0x7f])]));
        assert_eq!(every_route(&ld_size).as_deref(), Some(&b"from-raw"[..]));

        // A varint on the lz4 number is unknown too, not an unsupported payload.
        let mut varint_lz4 = encode_blob(&[(1, b"from-raw")]);
        varint_lz4.extend([0x30, 0x01]);
        assert_eq!(every_route(&varint_lz4).as_deref(), Some(&b"from-raw"[..]));
    }

    #[test]
    fn every_payload_alternative_of_the_oneof_counts_as_a_payload() {
        for (field, codec) in [
            (4_u32, "lzma_data"),
            (5, "OBSOLETE_bzip2_data"),
            (6, "lz4_data"),
        ] {
            // A lone unsupported codec is refused as a wire error, not Empty.
            let unsupported = format!("Blob payload is {codec}, an unsupported compression");
            let lone = encode_blob(&[(field, b"x")]);
            let mut out = Vec::new();
            let err = super::decompress_blob_raw_into(&lone, &mut out).expect_err("unsupported");
            assert!(
                matches!(err.kind(), ErrorKind::WireFormat { msg } if msg.starts_with(&unsupported)),
                "{err:?}"
            );
            assert!(every_route(&lone).is_none());
            crate::test_support::assert_err_kind!(
                super::raw_blob_payload(&lone),
                crate::ErrorKind::WireFormat { msg } if msg.starts_with(&unsupported)
            );

            // Beside raw, in either order and even when empty, it is a
            // second payload, never silently dropped in favour of raw.
            for blob in [
                encode_blob(&[(1, b"from-raw"), (field, b"")]),
                encode_blob(&[(field, b""), (1, b"from-raw")]),
            ] {
                let mut out = Vec::new();
                let err =
                    super::decompress_blob_raw_into(&blob, &mut out).expect_err("two payloads");
                let ErrorKind::WireFormat { msg } = err.kind() else {
                    panic!("{err:?}");
                };
                assert!(msg.contains("more than one"), "{msg}");
                assert!(every_route(&blob).is_none());
            }
        }
    }

    /// Pin int32 bounds in both envelope parsers, in either field order.
    #[test]
    #[allow(clippy::cast_possible_wrap, clippy::cast_sign_loss)]
    fn raw_size_is_validated_before_narrowing() {
        let payload = b"size";
        let honest = payload.len() as u64;
        for declared in [
            honest,
            0,
            i32::MAX as u64,
            i32::MAX as u64 + 1,
            (1_u64 << 32) + honest,
            (1_u64 << 32) + i32::MAX as u64,
            u64::MAX, // Sign-extended -1 is a legal int32, but a wrong size.
            i32::MIN as i64 as u64,
        ] {
            let in_range = i32::try_from(declared as i64).is_ok();
            let mut size_field = vec![0x10];
            let mut value = declared;
            loop {
                let byte = (value & 0x7f) as u8;
                value >>= 7;
                size_field.push(byte | if value == 0 { 0 } else { 0x80 });
                if value == 0 {
                    break;
                }
            }
            for size_first in [false, true] {
                let mut encoded = encode_blob(&[(1, payload)]);
                if size_first {
                    encoded.splice(0..0, size_field.iter().copied());
                } else {
                    encoded.extend_from_slice(&size_field);
                }
                let parsed = WireBlob::parse_slice(&encoded);
                if in_range {
                    assert_eq!(parsed.unwrap().raw_size, Some(declared as i32));
                } else {
                    assert!(
                        parsed
                            .unwrap_err()
                            .to_string()
                            .contains("Blob.raw_size exceeds int32")
                    );
                }
                let mut out = Vec::new();
                let decoded = super::decompress_blob_raw_into(&encoded, &mut out);
                if declared == honest {
                    decoded.unwrap();
                    assert_eq!(out, payload);
                    continue;
                }
                let expected = if in_range {
                    "raw_size disagrees"
                } else {
                    "Blob.raw_size exceeds int32"
                };
                assert!(decoded.unwrap_err().to_string().contains(expected));
                if !in_range {
                    assert!(out.is_empty());
                }
            }
        }
    }

    /// A `raw_size` that disagrees with the payload actually produced is
    /// corruption, and is rejected rather than silently ignored as a stale
    /// capacity hint. libosmium cross-checks the same field.
    #[test]
    fn the_comparison_key_carries_raw_size_and_validates_nothing() {
        // A raw payload (field 1), then raw_size (field 2, a one-byte varint).
        let payload = b"exactly-fifteen";
        let blob = |raw_size: Option<u8>| {
            let mut b = encode_blob(&[(1, payload)]);
            if let Some(size) = raw_size {
                b.extend_from_slice(&[0x10, size]);
            }
            b
        };
        let honest = u8::try_from(payload.len()).unwrap();
        let honest_blob = blob(Some(honest));
        let lying_blob = blob(Some(honest + 1));
        assert!(super::decompress_blob_raw_into(&honest_blob, &mut Vec::new()).is_ok());
        fn key(b: &[u8]) -> super::BlobDecodeKey<'_> {
            super::raw_blob_payload(b).unwrap().unwrap()
        }
        // A lying raw_size is refused by decode but accepted by the
        // comparison, which promises no validation ...
        crate::test_support::assert_err_kind!(
            super::decompress_blob_raw_into(&lying_blob, &mut Vec::new()),
            crate::ErrorKind::WireFormat { msg } if msg.contains("raw_size disagrees")
        );
        assert_eq!(key(&lying_blob), key(&lying_blob));
        // ... yet it never compares equal to the honest blob, so a pair
        // differing only there is decoded and the refusal surfaces.
        assert_ne!(key(&honest_blob), key(&lying_blob));
        assert_ne!(key(&honest_blob), key(&blob(None)));
    }

    #[test]
    fn a_lying_raw_size_is_rejected() {
        let payload = b"exactly-fifteen";
        let honest = i32::try_from(payload.len()).unwrap();

        for kind in [Kind::Raw, Kind::Zlib, Kind::Zstd] {
            let mut blob = make_blob(kind, payload);
            assert_eq!(blob.raw_size, Some(honest));

            // Honest: accepted, and yields the payload.
            let mut out = Vec::new();
            decompress_wire_blob_into(&blob, &mut out).expect("an honest raw_size decodes");
            assert_eq!(out, payload);

            // Off by one in each direction. Both must be rejected: a
            // one-sided check would pass a truncating writer.
            for lie in [honest - 1, honest + 1] {
                blob.raw_size = Some(lie);
                let mut out = Vec::new();
                assert!(
                    matches!(
                        decompress_wire_blob_into(&blob, &mut out)
                            .as_ref()
                            .map_err(crate::error::Error::kind),
                        Err(ErrorKind::WireFormat { msg }) if msg.contains("raw_size disagrees")
                    ),
                    "{kind:?}: raw_size {lie} against {honest} bytes must be rejected"
                );
                let mut out = Vec::new();
                crate::test_support::assert_err_kind!(
                    decompress_parsed_blob_into(&blob, &mut out),
                    crate::ErrorKind::WireFormat { msg } if msg.contains("raw_size disagrees"),
                    "{kind:?}: the pipelined helper must agree with the sequential one"
                );
                crate::test_support::assert_err_kind!(
                    decompress_blob(&blob, None),
                    crate::ErrorKind::WireFormat { msg } if msg.contains("raw_size disagrees"),
                    "{kind:?}: the Bytes helper must agree too"
                );
            }
        }

        // An absent raw_size stays legal - our own writer omits it on
        // uncompressed blobs, so requiring it would reject our own output.
        let blob = WireBlob {
            data: Some(BlobData::Raw(Bytes::from_static(b"no declared size"))),
            raw_size: None,
        };
        let mut out = Vec::new();
        decompress_wire_blob_into(&blob, &mut out).expect("an absent raw_size is legal");
        assert_eq!(out, b"no declared size");
    }

    /// A deflate stream that ends before its final block must terminate with a
    /// typed error.
    ///
    /// `Decompress::decompress_vec` reports this as `Ok(Status::BufError)`, not
    /// `Err`: the input is exhausted, nothing is consumed, nothing is produced,
    /// and `StreamEnd` never arrives. The inflate loop used to spin on that
    /// forever at 100 % CPU with no output and no diagnostic - and every read
    /// path in the crate funnels through it, so on a rayon decode worker the
    /// spin presents as a deadlock.
    ///
    /// The hang bound is the point of the test: the decompression runs on the
    /// test thread under a `HangBound`, so a regression ends the test binary
    /// with a named report instead of spinning until the runner's watchdog
    /// kills it unnamed. A hung thread cannot be joined, which is why the
    /// work is not moved onto one - a correct implementation answers in
    /// microseconds.
    #[test]
    fn truncated_zlib_stream_errors_instead_of_hanging() {
        let _bound = pbfhogg_test_scratch::HangBound::arm(
            crate::tunables::TEST_HANG_BOUND,
            crate::tunables::TEST_HANG_REPORT_GRACE,
            "zlib decompression of a truncated stream did not terminate - \
             the no-progress guard is gone",
        );
        // Compressible payload, then cut the deflate stream in half: the
        // prefix is byte-valid deflate, it just never reaches a final block.
        let payload: Vec<u8> = (0..200_000u32).map(|i| (i % 251) as u8).collect();
        let full = zlib_compress(&payload);
        assert!(full.len() > 64, "need a stream long enough to bisect");
        let blob = WireBlob {
            data: Some(BlobData::Zlib(Bytes::copy_from_slice(
                &full[..full.len() / 2],
            ))),
            raw_size: Some(200_000),
        };
        let mut out = Vec::new();
        crate::test_support::assert_err_kind!(
            decompress_wire_blob_into(&blob, &mut out),
            crate::ErrorKind::Io(e) if e.kind() == std::io::ErrorKind::UnexpectedEof,
            "a truncated deflate stream must be an error, not a short read"
        );
    }

    /// The decompressed-size cap is enforced *during* inflation, not after.
    ///
    /// A blob whose declared `datasize` sits under the 32 MiB pre-read cap can
    /// inflate to orders of magnitude more (zlib reaches ~1000x on zeroes;
    /// zstd reaches ~10^5), so a post-hoc `buf.len() > MAX` check fires only
    /// once the process has already allocated the bomb. The surfaced size is
    /// the assertion that bites: it is exactly one byte past the cap, which is
    /// only possible if inflation stopped there. Before the fix the same call
    /// inflated the whole payload and reported its full size.
    #[test]
    fn decompression_bomb_is_bounded_during_inflation() {
        let cap = MAX_BLOB_MESSAGE_SIZE as usize;
        // Four times the cap, all zeroes: compresses to a few hundred KB of
        // zlib and a few hundred bytes of zstd.
        let bomb = vec![0u8; cap * 2];

        for (kind, compressed) in [
            (Kind::Zlib, zlib_compress(&bomb)),
            (Kind::Zstd, zstd_compress(&bomb)),
        ] {
            assert!(
                compressed.len() < cap,
                "{kind:?} bomb must be small enough to pass the datasize guard"
            );
            let blob = WireBlob {
                data: Some(match kind {
                    Kind::Zlib => BlobData::Zlib(Bytes::from(compressed)),
                    _ => BlobData::Zstd(Bytes::from(compressed)),
                }),
                // A lying raw_size: 2 GiB, the largest an int32 can declare.
                // The capacity hint must be clamped or this alone allocates it.
                raw_size: Some(i32::MAX),
            };

            let mut out = Vec::new();
            assert_too_big(
                decompress_wire_blob_into(&blob, &mut out),
                MAX_BLOB_MESSAGE_SIZE + 1,
            );
            assert!(
                out.len() <= cap + 1,
                "{kind:?} inflated {} bytes past the cap before erroring",
                out.len() - cap
            );

            let mut parsed = Vec::new();
            assert_too_big(
                decompress_parsed_blob_into(&blob, &mut parsed),
                MAX_BLOB_MESSAGE_SIZE + 1,
            );

            assert_too_big(
                decompress_blob(&blob, None).map(|_| ()),
                MAX_BLOB_MESSAGE_SIZE + 1,
            );
        }
    }

    /// A `raw_size` hint above the decompressed-content cap is a lie no
    /// legitimate writer tells, and it is read straight off the wire with no
    /// validation - so it must not reach `Vec::reserve` unclamped. Pins the
    /// clamp independently of the inflation bound above, which would otherwise
    /// be the only thing standing between a 5-byte field and a 2 GiB
    /// allocation.
    #[test]
    fn raw_size_capacity_hint_is_clamped_to_the_cap() {
        let blob = WireBlob {
            data: Some(BlobData::Zlib(Bytes::from(zlib_compress(b"tiny")))),
            raw_size: Some(i32::MAX),
        };
        assert_eq!(
            blob.estimated_capacity(),
            MAX_BLOB_MESSAGE_SIZE as usize,
            "an over-cap raw_size must clamp to the cap, not pass through"
        );

        // The blob still inflates - the clamp governs the `reserve`, not the
        // decode - but a `raw_size` this far from the four bytes actually
        // produced is now rejected as corruption by `check_raw_size`. The
        // capacity assertion below is the one under test here and is unaffected
        // by that rejection: it reads the buffer the clamped hint sized.
        let mut out = Vec::new();
        let err = decompress_wire_blob_into(&blob, &mut out)
            .expect_err("a raw_size of i32::MAX over a 4-byte payload is a lie");
        assert!(
            matches!(err.kind(), ErrorKind::WireFormat { msg } if msg.contains("raw_size disagrees")),
            "a raw_size mismatch must be a wire-format error"
        );
        assert_eq!(out, b"tiny");
        assert!(
            out.capacity() <= MAX_BLOB_MESSAGE_SIZE as usize,
            "buffer capacity followed the unclamped hint: {}",
            out.capacity()
        );
    }

    /// The inflation bound must not depend on the destination buffer's
    /// allocation history.
    ///
    /// Every zlib caller in this module hands in a reusable, caller-owned
    /// buffer, and `Decompress::decompress_vec` fills the destination to its
    /// *capacity* - so a buffer an earlier large blob already grew past the cap
    /// let a bomb inflate to that whole capacity in one call, before any loop
    /// check ran again. The cap was computed correctly and then not enforced.
    ///
    /// The pre-sized buffer is the entire point: the same bomb through a fresh
    /// `Vec` (asserted above) stays bounded even with the bug present, which is
    /// why the passing suite did not catch this. Both assertions bite - with
    /// the bound defeated the surfaced size is the bomb's full 64 MiB rather
    /// than the one-byte-past-the-cap boundary, and `reused` holds all of it.
    #[test]
    fn a_prewarmed_buffer_cannot_widen_the_inflation_bound() {
        let cap = MAX_BLOB_MESSAGE_SIZE as usize;
        let bomb = vec![0u8; cap * 2];
        let blob = WireBlob {
            data: Some(BlobData::Zlib(Bytes::from(zlib_compress(&bomb)))),
            raw_size: Some(i32::MAX),
        };

        // A pooled buffer that a previous blob grew well past the cap. Cleared
        // for reuse, so `len` is 0 and only the capacity carries over - exactly
        // the state `DecompressPool` recycles buffers in.
        let mut reused = Vec::with_capacity(cap * 2 + 4096);
        reused.push(0u8);
        reused.clear();
        assert!(
            reused.capacity() > cap + 1,
            "fixture must start with more spare capacity than the cap permits"
        );

        assert_too_big(
            decompress_wire_blob_into(&blob, &mut reused),
            MAX_BLOB_MESSAGE_SIZE + 1,
        );
        assert!(
            reused.len() <= cap + 1,
            "the bomb inflated to {} bytes - the caller's spare capacity, not the cap, bounded it",
            reused.len()
        );
    }

    /// The bounded-slice path, which a buffer whose capacity reaches past the
    /// budget takes, must give the hot path's answers at the cap boundary and
    /// on broken streams, keep the bytes before `buf.len()`, and never leave
    /// its zero fill behind as content.
    #[test]
    fn the_bounded_slice_path_keeps_the_hot_path_verdicts() {
        let cap = MAX_BLOB_MESSAGE_SIZE as usize;
        let oversized = || {
            let mut buf = Vec::with_capacity(cap * 2 + 4096);
            buf.extend_from_slice(b"prefix");
            buf
        };
        // Exactly at the cap: accepted whole.
        let mut buf = oversized();
        super::zlib_decompress_into(&zlib_compress(&vec![7u8; cap]), &mut buf)
            .expect("an exact-cap stream decodes");
        assert_eq!(buf.len(), 6 + cap);
        assert_eq!(&buf[..6], b"prefix");
        assert!(buf[6..].iter().all(|&b| b == 7));
        // One byte over: refused at the cap boundary, truncated to it.
        let mut buf = oversized();
        assert_too_big(
            super::zlib_decompress_into(&zlib_compress(&vec![7u8; cap + 1]), &mut buf),
            MAX_BLOB_MESSAGE_SIZE + 1,
        );
        assert!(buf.len() <= 6 + cap + 1);
        // Truncated: an error, and nothing past what was decompressed.
        let payload: Vec<u8> = (0..100_000u32).map(|i| (i % 251) as u8).collect();
        let compressed = zlib_compress(&payload);
        let mut buf = oversized();
        crate::test_support::assert_err_kind!(
            super::zlib_decompress_into(&compressed[..compressed.len() / 2], &mut buf),
            crate::ErrorKind::Io(e) if e.kind() == std::io::ErrorKind::UnexpectedEof,
            "a truncated stream is refused"
        );
        assert!(buf.len() < 6 + payload.len());
        assert_eq!(
            &buf[6..],
            &payload[..buf.len() - 6],
            "only decompressed bytes remain"
        );
        // Malformed: an error, the zero fill gone.
        let mut garbage = compressed.clone();
        for b in &mut garbage[2..40] {
            *b ^= 0x5A;
        }
        let mut buf = oversized();
        crate::test_support::assert_err_kind!(
            super::zlib_decompress_into(&garbage, &mut buf),
            crate::ErrorKind::InvalidData { msg, .. } if msg.contains("zlib decompress error"),
        );
        assert!(
            buf.len() < 6 + cap,
            "the zero fill must not stay as content"
        );
    }

    /// The bounded-destination path must still decode a legitimate blob
    /// correctly, not just refuse bombs.
    ///
    /// A pre-sized buffer routes through a different branch of
    /// `zlib_decompress_into` than the hot path does, and that branch inflates
    /// into a bounded slice of the buffer. Appending is the part that can go
    /// wrong: `zlib_decompress_into` appends at `buf.len()`, and the rare
    /// branch has to start its slice there. Getting it wrong would corrupt
    /// output rather than fail loudly.
    ///
    /// Both levels are checked. Every public entry point clears its
    /// destination, so the append contract is only observable by calling
    /// `zlib_decompress_into` directly - which is also the only way to reach
    /// the branch with a non-empty buffer at all.
    #[test]
    fn a_prewarmed_buffer_still_decodes_and_appends_correctly() {
        let cap = MAX_BLOB_MESSAGE_SIZE as usize;
        let payload: Vec<u8> = (0..100_000u32).map(|i| (i % 251) as u8).collect();
        let compressed = zlib_compress(&payload);

        // Append contract, straight at the helper.
        let mut appended = Vec::with_capacity(cap * 2 + 4096);
        appended.extend_from_slice(b"prefix");
        assert!(
            appended.capacity() - appended.len() > cap + 1,
            "fixture must take the bounded-destination branch"
        );
        super::zlib_decompress_into(&compressed, &mut appended).expect("a legitimate blob decodes");
        assert_eq!(&appended[..6], b"prefix", "existing content must survive");
        assert_eq!(
            &appended[6..],
            &payload[..],
            "the decoded payload must be appended intact"
        );

        // And through a public entry point, whose `clear()` leaves the
        // oversized capacity in place so the branch is still taken.
        let blob = WireBlob {
            data: Some(BlobData::Zlib(Bytes::from(compressed))),
            raw_size: Some(i32::try_from(payload.len()).unwrap()),
        };
        let mut reused = Vec::with_capacity(cap * 2 + 4096);
        reused.push(0u8);
        reused.clear();
        decompress_wire_blob_into(&blob, &mut reused).expect("a legitimate blob still decodes");
        assert_eq!(reused, payload, "the decoded payload must be intact");
    }
}
