//! High level reader interface

use super::blob::{Blob, BlobDecode, BlobReader, BlobType, DecompressPool, Step, UnknownFrames};
use super::block::{HeaderBlock, PrimitiveBlock};
use super::elements::Element;
use super::file_reader::FileReader;
use super::pipeline::PipelineConfig;
use crate::blob_meta::BlobFilter;
use crate::error::{Error, Result, new_missing_header_in};
use crate::tunables::{
    BLOCK_QUEUE, PAR_BATCH_MAX_BLOBS, PAR_BATCH_MAX_BYTES, PAR_INFLIGHT_BUDGET,
    PAR_READER_WORKERS_FALLBACK, PAR_READER_WORKERS_MIN, PAR_READER_WORKERS_RESERVED,
};
use std::collections::VecDeque;
use std::io::Read;
use std::path::Path;
use std::sync::mpsc::{Receiver, sync_channel};
use std::sync::{Arc, Condvar, Mutex, PoisonError};
use std::thread::JoinHandle;

/// A reader for PBF files that gives access to the stored elements: nodes, ways and relations.
///
/// The PBF header is parsed eagerly at construction time and is accessible via [`header()`](Self::header).
// wontfix(type-generic-bounds): bounds on struct match osmpbf API and document intent
#[derive(Clone, Debug)]
pub struct ElementReader<R: Read + Send> {
    blob_iter: BlobReader<R>,
    resources: Option<crate::host::ResourcesHandle>,
    header: HeaderBlock,
    decode_threads: Option<usize>,
    pipeline_config: PipelineConfig,
    blob_filter: Option<BlobFilter>,
    diagnostics: crate::host::Diagnostics,
}

impl<R: Read + Send> ElementReader<R> {
    /// Creates a new `ElementReader`.
    ///
    /// Reads and parses the PBF header from the first blob. Returns an error if the
    /// first blob is not an `OsmHeader` blob.
    ///
    /// # Example
    /// ```
    /// use pbfhogg::*;
    ///
    /// # fn foo() -> Result<()> {
    /// let f = std::fs::File::open("tests/test.osm.pbf")?;
    /// let buf_reader = std::io::BufReader::new(f);
    ///
    /// let reader = ElementReader::new(buf_reader)?;
    ///
    /// # Ok(())
    /// # }
    /// # foo().unwrap();
    /// ```
    pub fn new(reader: R) -> Result<ElementReader<R>> {
        let mut blob_iter = BlobReader::new(reader);
        let header = read_header_blob(&mut blob_iter)?;
        Ok(ElementReader {
            blob_iter,
            header,
            resources: None,
            decode_threads: None,
            pipeline_config: PipelineConfig::default(),
            blob_filter: None,
            diagnostics: crate::host::Diagnostics::discard(),
        })
    }

    /// Supplies the resources used to choose parallel reader worker counts.
    ///
    /// Without this setting, readers opened with a host use that host's
    /// resources, and other readers probe the current machine. An explicit
    /// [`decode_threads`](Self::decode_threads) count takes precedence for
    /// both pipelined iteration and [`par_map_reduce`](Self::par_map_reduce).
    /// This setter does not probe resources or change the reader's invocation,
    /// diagnostics, executor, or page-cache policy.
    #[must_use]
    pub fn resources(mut self, resources: Arc<dyn crate::host::Resources>) -> Self {
        self.resources = Some(crate::host::ResourcesHandle(resources));
        self
    }

    /// Inline reader fixtures always supply the same resources, including
    /// tests of default worker selection rather than an explicit count.
    #[cfg(test)]
    pub(crate) fn for_tests(reader: R) -> Result<Self> {
        Self::new(reader).map(|reader| reader.resources(crate::host::Host::for_tests().resources))
    }

    /// Attach per-run diagnostics to this reader.
    #[must_use]
    pub fn diagnostics(mut self, diagnostics: crate::host::Diagnostics) -> Self {
        self.blob_iter = self.blob_iter.diagnostics(diagnostics.clone());
        self.diagnostics = diagnostics;
        self
    }

    /// Run this reader under `invocation` ([`BlobReader::invocation`]):
    /// every iteration method returns `ErrorKind::Cancelled` at its next blob
    /// once the token is tripped, and every counter the iteration records
    /// counts into it. The header blob was read at construction, under the
    /// reader's own token; [`ElementReader::open_with`] binds the invocation
    /// from the open.
    #[must_use]
    pub fn invocation(mut self, invocation: crate::host::Invocation) -> Self {
        self.blob_iter = self.blob_iter.invocation(invocation);
        self
    }

    /// Sets a header-based filter for the pipelined reader. The filter uses
    /// readable indexdata and tagdata when present; a data blob without
    /// readable indexdata passes a kind or bbox filter and is decoded, though
    /// readable tagdata can still reject it under a tag filter.
    ///
    /// A reader opened from a regular file by a file constructor
    /// ([`from_path`](Self::from_path), [`open`](Self::open),
    /// [`open_with`](Self::open_with) and their kin) reads by position: it
    /// issues no dedicated read for the payload of a filtered-out data blob.
    /// Those bytes can still be touched incidentally (the header read at
    /// construction, a 4 KiB header probe spanning small payloads,
    /// `O_DIRECT` alignment, bounded searches that warm the page cache ahead
    /// of the header walk). Its framing and declared extent are still
    /// checked, so a truncated file still fails, but a malformed or
    /// unreadable Blob envelope inside a filtered-out payload is not
    /// reported. The file's bytes must not change during the read. Any other reader (one built by [`new`](Self::new) over any
    /// `Read`, a `File` included) streams, validating the framing and Blob
    /// envelope of a filtered-out data blob and skipping its payload without
    /// decompressing it.
    /// This optimization is consumed by the pipelined iteration methods only;
    /// the sequential [`for_each`](Self::for_each) and parallel
    /// [`par_map_reduce`](Self::par_map_reduce) methods process every element.
    pub fn with_blob_filter(mut self, filter: BlobFilter) -> Self {
        self.blob_filter = Some(filter);
        self
    }

    /// Makes the pipelined iteration methods refuse a decoded data block
    /// holding an element of a kind other than its blob's indexdata kind
    /// claim (`ErrorKind::IndexdataMismatch` carrying a `KindContradiction`).
    /// For a run that believes the claim, typically through a kind
    /// [`BlobFilter`]: the check is one compare per decoded block and decodes
    /// nothing it would not. Sequential iteration is unaffected. The
    /// pipelined adoption seam of `crate::scan::classify::KindClaims`.
    #[must_use]
    pub(crate) fn refusing_kind_claims(mut self) -> Self {
        self.pipeline_config
            .set_kind_claims(crate::scan::classify::KindClaims::Refuse);
        self
    }

    /// Sets the number of decode threads used by
    /// [`for_each_pipelined`](Self::for_each_pipelined),
    /// [`for_each_block_pipelined`](Self::for_each_block_pipelined),
    /// [`into_blocks_pipelined`](Self::into_blocks_pipelined) and
    /// [`par_map_reduce`](Self::par_map_reduce).
    ///
    /// When not set, the count comes from the reader's host resources (the
    /// machine probe without a host), reserving threads for the I/O reader
    /// and the consumer. A count below 1 or above 1024 is clamped to it. The
    /// threads are dedicated to the read, not the host's `Executor`.
    pub fn decode_threads(mut self, n: usize) -> Self {
        self.decode_threads = Some(n.clamp(1, crate::tunables::MAX_WORKER_THREADS));
        self
    }

    /// Sets Stage 1 pipeline read-ahead depth (raw blobs buffered between I/O and decode).
    ///
    /// Defaults to 16. Values <1 are clamped to 1.
    pub fn read_ahead(mut self, n: usize) -> Self {
        self.pipeline_config.set_read_ahead(n);
        self
    }

    /// Sets Stage 2 pipeline decode-ahead depth.
    ///
    /// Controls decode admission as well as the channel capacity between the
    /// decode pool and the reorder buffer. At most this many decode tasks are
    /// admitted but not yet delivered from the reorder buffer. Lower values
    /// reduce memory usage; higher values absorb decode-time variance.
    ///
    /// Defaults to 32. Values <1 are clamped to 1.
    pub fn decode_ahead(mut self, n: usize) -> Self {
        self.pipeline_config.set_decode_ahead(n);
        self
    }

    /// Returns the PBF file header.
    ///
    /// Contains metadata including bounding box, required/optional features,
    /// writing program, and replication information. Use [`HeaderBlock::is_sorted()`]
    /// to check whether elements are sorted by type then ID.
    pub fn header(&self) -> &HeaderBlock {
        &self.header
    }

    /// Parse each blob header's `pbfhogg.WayMembers-v1` payload (field 5),
    /// so [`crate::blob::Blob::way_members`] answers for the blobs this
    /// reader delivers. Off by default: the payload is authoritative only in
    /// a file whose header declares it, which a caller decides from
    /// [`Self::header`] before switching it on.
    pub(crate) fn parsing_way_members(mut self, enable: bool) -> Self {
        self.blob_iter.set_parse_waymembers(enable);
        self
    }

    /// Refuse a frame of unknown type at its header, its body never
    /// demanded, instead of passing it by its extent as every element reader
    /// does by default ([`UnknownFrames`]). For a read whose answer must be a
    /// function of element content (`digest`).
    #[must_use]
    pub(crate) fn refusing_unknown_frames(mut self) -> Self {
        self.blob_iter.set_unknown_frames(UnknownFrames::Refuse);
        self
    }

    /// Decodes the PBF structure sequentially on the calling thread - no background I/O,
    /// no rayon, no channels. Elements are delivered in file order, which is canonical
    /// OSM ID order when [`header().is_sorted()`](HeaderBlock::is_sorted) is `true` and
    /// the file keeps that claim: the reader does not check it, and a caller whose
    /// result depends on the order checks the elements it receives. History files may
    /// repeat an ID for multiple versions. File order is blob, group and element order,
    /// except inside a group carrying several element fields, which is read in the order
    /// of [`PrimitiveBlock::elements`], not its field order.
    ///
    /// This decodes on the calling thread, so on large files it is much slower than
    /// [`for_each_pipelined`](Self::for_each_pipelined). Prefer `for_each_pipelined` for production workloads - it has the same
    /// `FnMut` signature and file-order guarantee but overlaps I/O with parallel
    /// decompression. Use this method when you need simplicity (no `'static` bound on
    /// the reader) or as a correctness baseline for testing.
    ///
    /// # Errors
    /// Returns the first Error encountered while parsing the PBF structure.
    ///
    /// # Example
    /// ```
    /// use pbfhogg::*;
    ///
    /// # fn foo() -> Result<()> {
    /// let reader = ElementReader::from_path("tests/test.osm.pbf")?;
    /// let mut ways = 0_u64;
    ///
    /// // Increment the counter by one for each way.
    /// reader.for_each(|element| {
    ///     if let Element::Way(_) = element {
    ///         ways += 1;
    ///     }
    /// })?;
    ///
    /// println!("Number of ways: {ways}");
    ///
    /// # Ok(())
    /// # }
    /// # foo().unwrap();
    /// ```
    #[cfg_attr(feature = "hotpath", hotpath::measure)]
    pub fn for_each<F>(self, f: F) -> Result<()>
    where
        F: for<'a> FnMut(Element<'a>),
    {
        // Admitted first, and the consumed reader and callback moved into
        // locals declared after the admission, so the caller's `Read` and
        // closure are destroyed inside it, unwinding included.
        let _call = self.blob_iter.cancel_token().call()?;
        let mut f = f;
        let this = self;
        // `with_blob_filter` configures only the pipelined iteration methods.
        // This sequential API decodes every OsmData blob and does not apply
        // BlobFilter. It is a blob-level omission based on optional indexdata,
        // not a post-decode element predicate shared by every reader engine.
        let Self { mut blob_iter, .. } = this;

        // Loop-local decode scratch. `decompress_into` fills `buf` straight from
        // the compressed payload; `std::mem::take` then MOVES that allocation
        // into the block, leaving `buf` empty so the next iteration allocates a
        // fresh buffer. So `buf` is NOT reused across blobs - its allocation
        // becomes the block's backing store each time (one allocation per block,
        // freed when the block drops). What this route eliminates is the SECOND
        // whole-buffer copy the old `decode()` -> `PrimitiveBlock::new` path paid
        // via `to_vec()` - hundreds of GB of pure memcpy on a planet pass.
        //
        // The genuinely reused buffer is the block-parse scratch, which
        // eliminates the per-block `Vec<(u32, u32)>` allocation up to the
        // retention line; the block owns copies of both tables, so an
        // outlier list is released as the block is built, before the
        // caller's closure runs. `buf` deliberately is not pooled here
        // because the block takes ownership of it.
        let mut buf: Vec<u8> = Vec::new();
        let mut parse = super::parse_scratch::ParseScratch::default();
        let source = blob_iter.source().cloned();

        while let Some(blob) = blob_iter.next_blob() {
            let blob = blob?;
            // Only OsmData carries elements. The reader passes frames of
            // unknown type by their extent, so none arrives here unless a
            // caller asked to see them. BlobReader rejects non-leading
            // OSMHeader frames before either path sees them, so later
            // feature claims cannot be discarded.
            if blob.get_type() != BlobType::OsmData {
                continue;
            }
            blob.decompress_into(&mut buf)
                .map_err(|e| blob.locate_error(source.as_ref(), e))?;
            let block = parse
                .block(std::mem::take(&mut buf), None, None)
                .map_err(|e| blob.locate_error(source.as_ref(), e))?;
            block.for_each_element(&mut f);
        }

        Ok(())
    }

    /// Decodes the PBF structure using a pipelined approach and calls the given closure on each
    /// element, preserving file order. Overlaps I/O with parallel decompression and protobuf
    /// parsing while delivering elements to an `FnMut` closure on the calling thread.
    ///
    /// Elements are delivered in file order, which is canonical OSM ID order when
    /// [`header().is_sorted()`](HeaderBlock::is_sorted) is `true` and the file keeps that
    /// claim: the reader does not check it. History files may repeat an ID for multiple
    /// versions. File order is blob, group and element order, except inside a group
    /// carrying several element fields, which is read in the order of
    /// [`PrimitiveBlock::elements`], not its field order.
    #[cfg_attr(feature = "hotpath", hotpath::measure)]
    pub fn for_each_pipelined<F>(self, f: F) -> Result<()>
    where
        F: for<'a> FnMut(Element<'a>),
    {
        // Only elements reach the caller, borrowed from a block that never
        // leaves this method, so no block is issued and none takes a ticket.
        // The reader and callback are destroyed inside the admission.
        let call = self.blob_iter.cancel_token().call()?;
        let mut f = f;
        let this = self;
        super::pipeline::run_pipeline(
            this.blob_iter,
            &call,
            this.decode_threads,
            this.pipeline_config,
            None,
            this.blob_filter,
            this.resources,
            this.diagnostics,
            super::pipeline::Blocks,
            |block: PrimitiveBlock| {
                block.for_each_element(&mut f);
                Ok(())
            },
        )
    }

    /// Block-level pipelined iteration. Like [`for_each_pipelined`](Self::for_each_pipelined)
    /// but delivers entire [`PrimitiveBlock`]s (owned) instead of individual elements.
    ///
    /// Blocks arrive in file order. The consumer receives ownership and can send blocks
    /// to other threads for parallel processing, enabling overlapped I/O + decode +
    /// consumer parallelism without blocking the pipeline.
    ///
    /// Callers that rely on [`Sort.Type_then_ID`](HeaderBlock::is_sorted) must verify
    /// element ordering in their consumer closure.
    ///
    /// # Errors
    /// Returns the first error encountered while parsing the PBF structure.
    pub fn for_each_block_pipelined<F>(self, f: F) -> Result<()>
    where
        F: FnMut(PrimitiveBlock) -> Result<()>,
    {
        // The reader and callback are destroyed inside the admission.
        let call = self.blob_iter.cancel_token().call()?;
        let mut f = f;
        let this = self;
        super::pipeline::run_pipeline(
            this.blob_iter,
            &call,
            this.decode_threads,
            this.pipeline_config,
            None,
            this.blob_filter,
            this.resources,
            this.diagnostics,
            super::pipeline::Blocks,
            // Each block is issued to the caller's closure, which can keep it.
            |block: PrimitiveBlock| f(block.issued(&call)),
        )
    }

    /// Ordered pipelined read with a per-block transform executed on the
    /// decode workers. The consumer remains serialized on the calling thread.
    ///
    pub(crate) fn for_each_fused_block<T, X, F>(self, transform: X, consume: F) -> Result<()>
    where
        T: Send,
        X: Fn(PrimitiveBlock) -> Result<T> + Sync,
        F: FnMut(T) -> Result<()>,
    {
        self.for_each_fused_blob(super::pipeline::BlockOnly(transform), consume)
    }

    /// [`Self::for_each_fused_block`] with a transform that sees every blob
    /// the reader yields after the leading header, not only the decoded data
    /// blocks: its kind, indexdata and provenance, for a consumer that checks
    /// the envelope in the same pass that decodes it. Frames of unknown type
    /// reach it only from a reader that yields them
    /// ([`Self::yielding_unknown_frames`]). See
    /// [`DecodeTransform`](super::pipeline::DecodeTransform).
    pub(crate) fn for_each_fused_blob<X, F>(self, transform: X, consume: F) -> Result<()>
    where
        X: super::pipeline::DecodeTransform,
        F: FnMut(X::Out) -> Result<()>,
    {
        // A nested entry: the command calling it holds its own.
        let call = self.blob_iter.cancel_token().call()?;
        super::pipeline::run_pipeline(
            self.blob_iter,
            &call,
            self.decode_threads,
            self.pipeline_config,
            None,
            self.blob_filter,
            self.resources,
            self.diagnostics,
            transform,
            consume,
        )
    }

    /// Returns an iterator of decoded [`PrimitiveBlock`]s from the pipelined reader.
    ///
    /// The 3-stage pipeline (I/O → decode → reorder) runs in a background thread.
    /// Blocks arrive in file order via a bounded channel. The consumer controls
    /// the iteration pace; backpressure propagates naturally when the channel fills.
    /// Dropping the iterator closes its output channel and joins the
    /// background pipeline thread, so the pipeline normally stops instead of
    /// reading the rest of the file, and its decode workers have finished when
    /// the drop returns. Shutdown relies on the caller-supplied `Read` letting
    /// the reader make progress: it does not interrupt an ongoing read, and a
    /// read that never returns keeps the drop from returning. Dropping the
    /// iterator does not cancel the reader's invocation, and cancelling the
    /// invocation does not interrupt an ongoing read either.
    ///
    /// Cancellation is decided at the caller's position, not the pipeline's:
    /// a `next` that begins with the invocation cancelled returns
    /// [`ErrorKind::Cancelled`](crate::ErrorKind::Cancelled) without waiting,
    /// whatever the pipeline has already queued (a failure included), and the
    /// iteration ends. A `next` already waiting when the cancel lands returns
    /// `Cancelled` instead of the block it receives, which waits on the
    /// pipeline's next event, so on the caller's `Read`. Any error item ends
    /// the iteration.
    ///
    /// This is the iterator equivalent of [`for_each_block_pipelined`](Self::for_each_block_pipelined).
    /// Use it when you need loop control (early exit, zipping two files, interleaving work).
    ///
    /// Callers that rely on [`Sort.Type_then_ID`](HeaderBlock::is_sorted) must verify
    /// element ordering in their consumer code.
    ///
    /// Requires `R: 'static` because the pipeline runs in a background thread.
    /// [`ElementReader<FileReader>`] satisfies this (the common case).
    ///
    /// # Errors
    /// [`ErrorKind::Sealed`](crate::ErrorKind::Sealed) when the reader's
    /// invocation has been sealed; nothing is started.
    /// [`ErrorKind::Io`](crate::ErrorKind::Io) when the OS refuses the
    /// background thread; nothing is started.
    pub fn into_blocks_pipelined(self) -> Result<PipelinedBlocks>
    where
        R: 'static,
    {
        let (tx, rx) = sync_channel(BLOCK_QUEUE);
        // Set by the pipeline thread as its last act. A dropped sender with
        // this still false means the thread unwound rather than finished, and
        // the consumer must not read that as end-of-file.
        let completed = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let thread_completed = std::sync::Arc::clone(&completed);
        // The pipeline's stop flag, set by the iterator's drop: stage 1 sees
        // it between frames, so a run of frames that deliver nothing (passed
        // or rejected) cannot keep the drop's join waiting.
        let stop = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let thread_stop = std::sync::Arc::clone(&stop);
        let blob_iter = self.blob_iter;
        let decode_threads = self.decode_threads;
        let pipeline_config = self.pipeline_config;
        let blob_filter = self.blob_filter;
        let resources = self.resources;
        let diagnostics = self.diagnostics;
        let call = blob_iter.cancel_token().call()?;
        // The background thread records outside any call, through its own
        // teardown, so it runs under a permit it holds to its last act. The
        // session itself only receives and joins, and records nothing.
        let permit = call.permit();
        let invocation = call.handle().clone();
        let ticket = call.ticket(crate::host::Kind::Session);

        #[allow(
            clippy::disallowed_methods,
            reason = "a session thread: the iterator keeps its handle and joins it in teardown"
        )]
        let spawned = std::thread::Builder::new().spawn(move || {
            let permit = permit;
            let deliver = |block: PrimitiveBlock| {
                tx.send(Ok(block))
                    .map_err(|_| Error::internal("pipeline consumer dropped"))
            };
            let result = super::pipeline::run_pipeline(
                blob_iter,
                &permit,
                decode_threads,
                pipeline_config,
                Some(&thread_stop),
                blob_filter,
                resources,
                diagnostics,
                super::pipeline::Blocks,
                deliver,
            );
            if let Err(e) = result {
                // Deliver the error as the last iterator item.
                // Ignore send failure - consumer may have already dropped.
                drop(tx.send(Err(e)));
            }
            thread_completed.store(true, std::sync::atomic::Ordering::Release);
            drop(permit);
        });
        // A refusal drops the closure, and with it the permit and the sender:
        // nothing was started, and the error is returned before an iterator
        // exists.
        let handle = spawned
            .map_err(|e| Error::from(e).context("spawn the pipelined block iterator thread"))?;

        Ok(PipelinedBlocks {
            rx: Some(rx),
            handle: Some(handle),
            completed,
            stop,
            invocation,
            _ticket: ticket,
        })
    }

    /// Parallel map/reduce. Decodes the PBF structure in parallel, calls the closure `map_op` on
    /// each element and then reduces the number of results to one item with the closure
    /// `reduce_op`. Similarly to the `init` argument in the `fold` method on iterators, the
    /// `identity` closure should produce an identity value that is inserted into `reduce_op` when
    /// necessary. The number of times that this identity value is inserted should not alter the
    /// result.
    ///
    /// **Note:** Elements are delivered in arbitrary order across worker threads.
    /// The [`Sort.Type_then_ID`](HeaderBlock::is_sorted) ordering guarantee does **not**
    /// apply to this method. Use [`for_each`](Self::for_each) or
    /// [`for_each_pipelined`](Self::for_each_pipelined) if you need sorted element order.
    ///
    /// # Memory
    ///
    /// One pass, with in-flight serialized Blob bodies limited to 256 MiB:
    /// the calling thread pumps compressed blobs
    /// from the file into count- and byte-bounded batches, admitting each blob
    /// against a fixed 256 MiB in-flight byte budget before reading further.
    /// Long-lived decode/map workers each fold into a
    /// single worker-local `T`; the caller then reduces at most one partial per
    /// worker. For a given worker count, the reader's own buffering does not
    /// grow with file size, because nothing accumulates the whole file. This
    /// is the key difference from a collect-everything-then-decode design,
    /// which pinned ~1x the file size in compressed blobs and OOM-killed at
    /// planet scale.
    ///
    /// There is no global byte ceiling. The 256 MiB budget counts admitted
    /// serialized Blob bodies only, and the decompression pool caps the idle
    /// buffers it keeps. On top of that each worker holds one decoded block
    /// at a time: its decompressed payload with the string-table and group
    /// offset tables appended, the codec's working state, and two
    /// offset-table scratch lists. These scale with the block, not the file:
    /// a legal 32 MiB block of empty strings needs 8 bytes of table per 2
    /// wire bytes, so one worker decoding one can reach several hundred MiB,
    /// and blocks like it decoding at once multiply that by the worker count
    /// (`decode_threads`, else one fewer than the available cores). Once a
    /// block is built, and before the callbacks see its elements, the worker
    /// releases a scratch list grown past 4 MiB, so between blocks a worker
    /// keeps at most that much per list rather than its largest block's.
    /// Memory held by `T`, the closures or the underlying reader is the
    /// caller's and is not bounded here.
    ///
    /// # Errors
    /// Returns the first Error encountered while parsing the PBF structure.
    ///
    /// # Example
    /// ```
    /// use pbfhogg::*;
    ///
    /// # fn foo() -> Result<()> {
    /// let reader = ElementReader::from_path("tests/test.osm.pbf")?;
    ///
    /// // Count the ways
    /// let ways = reader.par_map_reduce(
    ///     |element| {
    ///         match element {
    ///             Element::Way(_) => 1,
    ///             _ => 0,
    ///         }
    ///     },
    ///     || 0_u64,      // Zero is the identity value for addition
    ///     |a, b| a + b   // Sum the partial results
    /// )?;
    ///
    /// println!("Number of ways: {ways}");
    /// # Ok(())
    /// # }
    /// # foo().unwrap();
    /// ```
    pub fn par_map_reduce<MP, RD, ID, T>(self, map_op: MP, identity: ID, reduce_op: RD) -> Result<T>
    where
        MP: for<'a> Fn(Element<'a>) -> T + Sync + Send,
        RD: Fn(T, T) -> T + Sync + Send,
        ID: Fn() -> T + Sync + Send,
        T: Send,
    {
        // The reader and closures are destroyed inside the admission,
        // unwinding included.
        let _call = self.blob_iter.cancel_token().call()?;
        let closures = (map_op, identity, reduce_op);
        let mut this = self;
        // `with_blob_filter` configures only the pipelined iteration methods.
        // par_map_reduce maps every decoded element and intentionally disables
        // indexdata parsing; using the optional metadata filter here would make
        // results depend on indexdata presence and correctness.
        // par_map_reduce never inspects blob.index(); skip the per-blob
        // indexdata copy in the frame pump. On a reader armed against a
        // partially indexed input the guard still parses it per frame
        // (see `BlobReader::set_parse_indexdata`).
        this.blob_iter.set_parse_indexdata(false);

        // Reserve one thread for the frame pump (this thread); the rest decode.
        let worker_count = this.decode_threads.unwrap_or_else(|| {
            crate::host::sized_workers(
                this.resources.as_ref().map_or(
                    &crate::host::MachineProbe as &dyn crate::host::Resources,
                    |r| &*r.0,
                ),
                PAR_READER_WORKERS_RESERVED,
                PAR_READER_WORKERS_MIN,
                PAR_READER_WORKERS_FALLBACK,
            )
        });

        par_fold_blobs(
            this.blob_iter,
            worker_count,
            PAR_INFLIGHT_BUDGET,
            PAR_BATCH_MAX_BLOBS,
            PAR_BATCH_MAX_BYTES,
            closures.0,
            closures.1,
            closures.2,
        )
    }
}

/// Worker-resident parallel fold shared by [`ElementReader::par_map_reduce`] and
/// its failure-path tests. The frame pump runs on the calling thread under a
/// fixed in-flight byte budget; scoped workers fold each into one partial `T`;
/// the caller reduces at most one partial per worker on complete success.
///
/// Cancellation and panic safety are handled by RAII guards installed before any
/// worker spawns, so no unwind - from a panicking `map_op`/`reduce_op`/`identity`,
/// a panicking `Read`, or a spawn failure - can leave the pump or a sibling
/// worker blocked forever:
///
/// - [`CancelGuard`] on the calling thread closes the queue and shuts the budget
///   down if the calling thread unwinds inside the scope before the pump returns
///   normally (finding: spawn/`Read` panic deadlocks scoped cleanup).
/// - a per-worker [`CancelGuard`] does the same if a worker unwinds, so a lone
///   `decode_threads(1)` worker cannot strand the pump in `ByteBudget::acquire`.
/// - every [`Batch`] carries the [`Charge`] for its bytes and releases it when
///   it drops - pump-held, queued and never popped, or worker-held at normal
///   end, decode error or mid-fold panic - after freeing the compressed
///   storage, so budget capacity never leaks and never frees before the bytes
///   it accounts for actually drop.
///
/// No combination of `budget_cap`, `batch_max_blobs` and `batch_max_bytes`
/// can deadlock the pump on its own batch: it dispatches its partial batch
/// before it ever waits for capacity (see [`pump_blobs`]), so the three are
/// tuning only.
#[allow(clippy::too_many_arguments)]
fn par_fold_blobs<R, MP, RD, ID, T>(
    blob_iter: BlobReader<R>,
    worker_count: usize,
    budget_cap: u64,
    batch_max_blobs: usize,
    batch_max_bytes: u64,
    map_op: MP,
    identity: ID,
    reduce_op: RD,
) -> Result<T>
where
    R: Read + Send,
    MP: for<'a> Fn(Element<'a>) -> T + Sync + Send,
    RD: Fn(T, T) -> T + Sync + Send,
    ID: Fn() -> T + Sync + Send,
    T: Send,
{
    // The budget outlives the queue: queued batches hold charges against it.
    let budget = ByteBudget::new(budget_cap);
    let queue = BatchQueue::new();
    // Nested under the caller's admission, so never refused there.
    let call = blob_iter.cancel_token().call()?;
    let pool = DecompressPool::new(&call);
    drop(call);
    let invocation = blob_iter.cancel_token().clone();
    // Captured once; every worker borrows it to locate decode failures.
    let source = blob_iter.source().cloned();
    let source = source.as_ref();

    // Borrow the caller closures by shared reference so every worker shares
    // one instance. Their `Sync + Send` bounds make the shared references
    // safe to move into the scoped worker threads.
    let map_op = &map_op;
    let identity = &identity;
    let reduce_op = &reduce_op;

    crate::threads::scope(&invocation, |scope| -> Result<T> {
        // Installed before the first worker spawns: if the calling thread
        // leaves this scope before the pump has returned - a refused spawn,
        // or a panicking `R::read` inside the pump - this closes the queue and
        // shuts the budget down so every already-spawned worker wakes and
        // scope-join can finish instead of blocking forever on a queue that
        // would never be closed. A born worker runs no caller code before its
        // first batch (see `run_par_worker`), so nothing it does can wait on
        // the pump that a refusal keeps from starting. Disarmed once the pump
        // returns normally and teardown moves to the join loop below.
        let mut cancel = CancelGuard::new(&queue, &budget);

        let mut handles = Vec::with_capacity(worker_count);
        for worker in 0..worker_count {
            let (queue, budget) = (&queue, &budget);
            let pool = Arc::clone(&pool);
            let spawned = scope.spawn(move || -> Result<T> {
                run_par_worker(queue, budget, &pool, source, map_op, identity, reduce_op)
            });
            match spawned {
                Ok(handle) => handles.push(handle),
                Err(e) => {
                    return Err(crate::error::Error::from(e)
                        .context(format!("spawn par_map_reduce worker {worker}")));
                }
            }
        }

        // Frame pump runs on the calling thread: sequential file I/O with
        // kernel readahead preserved, feeding bounded batches to workers.
        let pump_result = pump_blobs(blob_iter, &queue, &budget, batch_max_blobs, batch_max_bytes);
        // On a read error, wake and stop workers promptly; on success let them
        // drain the queue to completion (never shut the budget down, which would
        // make workers skip queued batches).
        if pump_result.is_err() {
            budget.shutdown();
        }
        queue.close();
        // The pump returned normally (Ok or Err, not a panic); teardown is now
        // the join loop's job, so defuse the calling-thread guard.
        cancel.disarm();

        // Join every worker, collecting at most one partial each. Do NOT reduce
        // yet: a panic in `identity`/`reduce_op` must not mask an already-known
        // parse error, and read/framing errors must win over decode errors.
        // Worker panics propagate deterministically here (mirroring rayon).
        let mut partials: Vec<T> = Vec::with_capacity(worker_count);
        let mut worker_err: Option<crate::error::Error> = None;
        for handle in handles {
            match handle.join() {
                Ok(Ok(partial)) => partials.push(partial),
                Ok(Err(e)) => {
                    if worker_err.is_none() {
                        worker_err = Some(e);
                    }
                }
                Err(panic) => std::panic::resume_unwind(panic),
            }
        }

        // Read/framing errors take precedence, matching the prior collect-first
        // behavior where a bad blob aborted before any decode ran. Then worker
        // decode errors. Both are decided before any user-closure reduction, so
        // a panic in the final fold cannot replace a real parsing error.
        pump_result?;
        if let Some(e) = worker_err {
            return Err(e);
        }

        // Complete success: only now fold the per-worker partials.
        let mut acc = identity();
        for partial in partials {
            acc = reduce_op(acc, partial);
        }
        Ok(acc)
    })
}

/// A count- and byte-bounded run of compressed OsmData blobs handed to a
/// worker, with the [`Charge`] admitted for them.
///
/// `blobs` is declared before `charge`, so on *any* drop - the pump's
/// partial batch, a queued batch nobody pops, a worker's batch at normal
/// end, decode error or a panic in `map_op`/`reduce_op` mid fold - the
/// compressed storage is freed *before* the accounted bytes return to the
/// [`ByteBudget`]. Releasing first would let the pump admit replacement bytes
/// while the old allocations are still resident, transiently exceeding the
/// in-flight cap.
struct Batch<'b> {
    blobs: Vec<Blob>,
    charge: Charge<'b>,
}

impl<'b> Batch<'b> {
    fn new(budget: &'b ByteBudget) -> Self {
        Self {
            blobs: Vec::new(),
            charge: budget.empty_charge(),
        }
    }

    /// The retained bytes admitted for the batch's blobs.
    fn bytes(&self) -> u64 {
        self.charge.bytes
    }

    /// Add `blob` with the charge admitted for it. Everything that can panic
    /// is checked before the blob is stored, so the charge is never released
    /// while its blob stays behind in the batch: after the checks the blob is
    /// pushed and the charge's bytes move over, the incoming charge left
    /// empty so its drop releases nothing.
    fn add(&mut self, blob: Blob, mut charge: Charge<'b>) {
        assert!(
            std::ptr::eq(self.charge.budget, charge.budget),
            "a blob's charge was admitted by another budget"
        );
        let Some(total) = self.charge.bytes.checked_add(charge.bytes) else {
            panic!("batch byte accounting overflows u64");
        };
        self.blobs.push(blob);
        charge.bytes = 0;
        self.charge.bytes = total;
    }
}

/// What a non-blocking admission found.
enum TryAcquire<'b> {
    Admitted(Charge<'b>),
    /// The bytes do not fit until something releases.
    WouldBlock,
    /// The run is being cancelled.
    Shutdown,
}

/// Bytes admitted by one [`ByteBudget`], returned to it when the charge
/// drops. Made only by the budget's own acquisitions (and an empty one per
/// batch), moved into a [`Batch`] and never copied, so the budget's `used`
/// is exactly the bytes its live charges hold and a release can never take
/// back more than was admitted.
pub(super) struct Charge<'b> {
    budget: &'b ByteBudget,
    bytes: u64,
}

impl Drop for Charge<'_> {
    fn drop(&mut self) {
        if self.bytes > 0 {
            self.budget.release(self.bytes);
        }
    }
}

/// Cancellation guard for the calling thread and each worker. On an armed drop -
/// i.e. an unwind that never reached a matching [`disarm`](Self::disarm) - it
/// closes the queue and shuts the budget down, waking the pump and every blocked
/// worker so scoped-thread join can complete instead of deadlocking on a queue
/// that would otherwise never be closed. A clean exit disarms it first.
struct CancelGuard<'a, 'b> {
    queue: &'a BatchQueue<'b>,
    budget: &'a ByteBudget,
    armed: bool,
}

impl<'a, 'b> CancelGuard<'a, 'b> {
    fn new(queue: &'a BatchQueue<'b>, budget: &'a ByteBudget) -> Self {
        Self {
            queue,
            budget,
            armed: true,
        }
    }

    fn disarm(&mut self) {
        self.armed = false;
    }
}

impl Drop for CancelGuard<'_, '_> {
    fn drop(&mut self) {
        if self.armed {
            self.budget.shutdown();
            self.queue.close();
        }
    }
}

/// Sequential frame pump: reads compressed blobs on the calling thread,
/// preserving single-stream file I/O and kernel readahead, and feeds bounded
/// batches to the worker queue. Acquires in-flight byte capacity before
/// admitting each blob so the queued working set stays bounded. Stops promptly
/// if a worker signals shutdown; propagates the first read error.
///
/// A read/framing error is inspected *before* the shutdown check, so a read
/// error the pump has already obtained is never discarded because a worker
/// happened to signal shutdown in the same window - read errors win over decode
/// errors deterministically.
///
/// The pump never waits for capacity while it holds an undispatched batch.
/// Admission is tried without blocking first; only when the blob does not
/// fit does the pump push its partial batch to the workers and then block.
/// Every admitted byte is then in a batch a worker can finish, so once they
/// all release, `used` reaches zero and the blocking acquire admits the
/// blob whatever its weight. Without that, a budget smaller than a partial
/// batch plus one more blob would leave the pump waiting on bytes only it
/// could release. Under contention batches can leave smaller than the caps;
/// that changes their shape, not what is decoded.
fn pump_blobs<'b, R: Read + Send>(
    mut blob_iter: BlobReader<R>,
    queue: &BatchQueue<'b>,
    budget: &'b ByteBudget,
    batch_max_blobs: usize,
    batch_max_bytes: u64,
) -> Result<()> {
    let mut batch = Batch::new(budget);
    // Under the method's call; no admission per blob. One frame per turn, a
    // skipped one included, so shutdown is seen between skipped frames too.
    while let Some(step) = blob_iter.step(|_| false, &mut []) {
        // Resolve the read result before consulting shutdown: an obtained
        // read/framing error must propagate and win over any worker decode
        // error, even if a worker signaled shutdown while this blob was read.
        let step = step?;
        if budget.is_shutdown() {
            break;
        }
        let Step::Blob(blob) = step else {
            continue;
        };
        if blob.get_type() != BlobType::OsmData {
            continue; // non-OsmData blobs carry no elements
        }
        let weight = blob.retained_len();
        let charge = match budget.try_acquire(weight) {
            TryAcquire::Admitted(charge) => charge,
            TryAcquire::Shutdown => break,
            TryAcquire::WouldBlock => {
                if !batch.blobs.is_empty() {
                    queue.push(std::mem::replace(&mut batch, Batch::new(budget)));
                }
                match budget.acquire(weight) {
                    Some(charge) => charge,
                    None => break, // a worker errored while we waited for capacity
                }
            }
        };
        // Byte cap is a hard cap: flush the current batch before a blob would
        // carry it past the target. A lone blob heavier than the whole target
        // still forms its own one-element batch (never split).
        if !batch.blobs.is_empty() && batch.bytes().saturating_add(weight) > batch_max_bytes {
            queue.push(std::mem::replace(&mut batch, Batch::new(budget)));
        }
        batch.add(blob, charge);
        // Count cap is exact: appended then flushed at the limit, never past it.
        if batch.blobs.len() >= batch_max_blobs {
            queue.push(std::mem::replace(&mut batch, Batch::new(budget)));
        }
    }
    if !batch.blobs.is_empty() {
        queue.push(batch);
    }
    Ok(())
}

/// Long-lived decode/map worker: pulls bounded batches, reuses worker-local
/// decompression scratch, folds every element into one worker-local `T`, and
/// returns byte capacity as each batch completes. Returns the single partial
/// (or the first decode error, after signaling shutdown so the pump stops).
///
/// A [`CancelGuard`] armed for the whole worker turns any unwind - through
/// `identity`, `map_op`, or `reduce_op` - into a queue close plus budget
/// shutdown, so a panicking worker (even the only one) cannot strand the pump
/// blocked in `ByteBudget::acquire`. Held batch budget is released by the
/// batch's [`Charge`] regardless of how the batch exits.
fn run_par_worker<MP, RD, ID, T>(
    queue: &BatchQueue<'_>,
    budget: &ByteBudget,
    pool: &Arc<DecompressPool>,
    source: Option<&Arc<std::path::Path>>,
    map_op: &MP,
    identity: &ID,
    reduce_op: &RD,
) -> Result<T>
where
    MP: for<'a> Fn(Element<'a>) -> T,
    RD: Fn(T, T) -> T,
    ID: Fn() -> T,
{
    // Armed before `identity()` so even a panic there cancels cleanly.
    let mut cancel = CancelGuard::new(queue, budget);
    // Decoded storage (payload, appended tables, this scratch) is not charged
    // to the budget, which counts compressed bodies only. Admission after
    // decompression or scan would come after the allocations it means to
    // prevent, and sharing the body budget would make a worker wait on bytes
    // only workers release; the per-worker decode peak is documented on
    // `par_map_reduce` instead. The scratch follows the retention rule after
    // every block, which bounds what an idle worker keeps, not the peak of
    // workers decoding outlier blocks at once.
    let mut parse = super::parse_scratch::ParseScratch::default();
    // `identity` runs once per worker, but only once the worker holds a batch
    // or the queue has closed: never while the pump may not have started. A
    // refused peer spawn returns before the pump runs, so caller code that
    // waits on input progress must not be running on a born worker then.
    let mut acc: Option<T> = None;
    while let Some(batch) = queue.pop() {
        if budget.is_shutdown() {
            // Free storage then release; shutdown is already signaled.
            drop(batch);
            break;
        }
        let mut folded = acc.take().unwrap_or_else(identity);
        // The batch owns its charge: on normal end, decode error, or a mid-fold
        // panic it frees the compressed storage before returning capacity.
        let mut decode_err: Option<crate::error::Error> = None;
        for blob in &batch.blobs {
            // The block owns copies of both tables, so an outlier list is
            // released as it is built, held only while its block decodes.
            match blob.to_primitiveblock_inline_with_scratch(pool, &mut parse) {
                Ok(block) => {
                    for element in block.elements() {
                        folded = reduce_op(folded, map_op(element));
                    }
                }
                Err(e) => {
                    decode_err = Some(blob.locate_error(source, e));
                    break;
                }
            }
        }
        if let Some(e) = decode_err {
            // Signal shutdown/close BEFORE dropping the batch (whose charge
            // releases its bytes) so a blocked pump cannot slip one extra blob
            // through the freed capacity on the way out.
            budget.shutdown();
            queue.close();
            cancel.disarm(); // cancellation performed explicitly above
            drop(batch); // frees storage, then releases budget
            return Err(e);
        }
        acc = Some(folded);
        // Normal end of batch: it drops here (frees storage, then releases).
    }
    // Clean drain: leave siblings to finish; do not shut the budget down.
    // A worker that never held a batch makes its identity only now, with the
    // queue closed. Still armed, so a panic in it cancels as one above would.
    let acc = acc.unwrap_or_else(identity);
    cancel.disarm();
    Ok(acc)
}

/// Closable multi-consumer queue of [`Batch`]es between the single frame pump
/// and the decode workers. Memory is bounded by the [`ByteBudget`] the pump
/// acquires before pushing, so the queue itself is unbounded in slot count.
struct BatchQueue<'b> {
    inner: Mutex<BatchQueueState<'b>>,
    cond: Condvar,
    #[cfg(test)]
    observer: Condvar,
}

struct BatchQueueState<'b> {
    batches: VecDeque<Batch<'b>>,
    closed: bool,
    #[cfg(test)]
    parked: crate::test_support::Parked,
}

impl<'b> BatchQueue<'b> {
    fn new() -> Self {
        Self {
            inner: Mutex::new(BatchQueueState {
                batches: VecDeque::new(),
                closed: false,
                #[cfg(test)]
                parked: crate::test_support::Parked::default(),
            }),
            cond: Condvar::new(),
            #[cfg(test)]
            observer: Condvar::new(),
        }
    }

    fn push(&self, batch: Batch<'b>) {
        let mut state = self.inner.lock().unwrap_or_else(PoisonError::into_inner);
        state.batches.push_back(batch);
        drop(state);
        self.cond.notify_one();
    }

    /// Marks the queue closed and wakes every blocked consumer. After close,
    /// `pop` drains remaining batches then returns `None`.
    fn close(&self) {
        let mut state = self.inner.lock().unwrap_or_else(PoisonError::into_inner);
        state.closed = true;
        drop(state);
        self.cond.notify_all();
    }

    /// Blocks until a batch is available or the queue is closed and drained.
    /// The condvar wait releases the lock, so a blocked consumer never stalls
    /// its peers.
    fn pop(&self) -> Option<Batch<'b>> {
        let mut state = self.inner.lock().unwrap_or_else(PoisonError::into_inner);
        loop {
            if let Some(batch) = state.batches.pop_front() {
                return Some(batch);
            }
            if state.closed {
                return None;
            }
            #[cfg(test)]
            state.parked.enter(&self.observer);
            state = self
                .cond
                .wait(state)
                .unwrap_or_else(PoisonError::into_inner);
            #[cfg(test)]
            state.parked.leave();
        }
    }
}

/// Fixed budget for compressed bytes in flight (queued plus under decode).
///
/// The frame pump is the sole acquirer; workers release as batches finish. A
/// blob is admitted whenever it fits under the cap, or unconditionally when the
/// budget is empty so a single legal blob larger than the cap cannot deadlock.
/// This is the only case where `used` may exceed `cap`; while that blob is
/// charged, every later acquire waits for its release.
/// `shutdown` wakes a blocked pump so worker errors cancel the read promptly.
///
/// Admitted bytes leave as a [`Charge`] and come back only when it drops, so
/// `used` is the bytes live charges hold and `release` cannot underflow.
pub(super) struct ByteBudget {
    state: Mutex<ByteBudgetState>,
    cond: Condvar,
    cap: u64,
    #[cfg(test)]
    observer: Condvar,
}

struct ByteBudgetState {
    used: u64,
    shutdown: bool,
    #[cfg(test)]
    parked: crate::test_support::Parked,
}

impl ByteBudget {
    pub(super) fn new(cap: u64) -> Self {
        Self {
            state: Mutex::new(ByteBudgetState {
                used: 0,
                shutdown: false,
                #[cfg(test)]
                parked: crate::test_support::Parked::default(),
            }),
            cond: Condvar::new(),
            cap: cap.max(1),
            #[cfg(test)]
            observer: Condvar::new(),
        }
    }

    /// Whether `n` more bytes are admitted beside `used`: anything into an
    /// empty budget, otherwise what fits under the cap (written so neither
    /// side can overflow).
    fn fits(&self, used: u64, n: u64) -> bool {
        used == 0 || (used <= self.cap && n <= self.cap - used)
    }

    /// A charge of nothing against this budget, for an empty batch.
    fn empty_charge(&self) -> Charge<'_> {
        Charge {
            budget: self,
            bytes: 0,
        }
    }

    /// Admits `n` bytes if they fit now, without waiting.
    fn try_acquire(&self, n: u64) -> TryAcquire<'_> {
        let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        if state.shutdown {
            return TryAcquire::Shutdown;
        }
        if !self.fits(state.used, n) {
            return TryAcquire::WouldBlock;
        }
        state.used += n;
        TryAcquire::Admitted(Charge {
            budget: self,
            bytes: n,
        })
    }

    /// Acquires `n` bytes of capacity, blocking until it fits. Returns `None`
    /// if shutdown was signaled instead of admitting the bytes. Shutdown and
    /// capacity are both rechecked under the lock on every wake, so a release
    /// between a failed [`try_acquire`](Self::try_acquire) and this call is
    /// never missed.
    pub(super) fn acquire(&self, n: u64) -> Option<Charge<'_>> {
        let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        loop {
            if state.shutdown {
                return None;
            }
            if self.fits(state.used, n) {
                state.used += n;
                return Some(Charge {
                    budget: self,
                    bytes: n,
                });
            }
            #[cfg(test)]
            state.parked.enter(&self.observer);
            state = self
                .cond
                .wait(state)
                .unwrap_or_else(PoisonError::into_inner);
            #[cfg(test)]
            state.parked.leave();
        }
    }

    /// Returns a dropped charge's bytes. Only [`Charge`]'s drop calls it, with
    /// bytes this budget admitted and nothing has released yet.
    fn release(&self, n: u64) {
        let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        state.used -= n;
        drop(state);
        self.cond.notify_one();
    }

    pub(super) fn shutdown(&self) {
        let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        state.shutdown = true;
        drop(state);
        self.cond.notify_all();
    }

    pub(super) fn is_shutdown(&self) -> bool {
        self.state
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .shutdown
    }

    #[cfg(test)]
    pub(super) fn bytes_while_parked(&self, waiters: usize) -> u64 {
        crate::test_support::wait_parked(&self.state, &self.observer, |s| &s.parked, waiters).used
    }
}

impl ElementReader<FileReader> {
    /// The metadata of the file this reader opened, such as its size.
    ///
    /// It is asked of the open file as it is now, not of the path, so it
    /// describes the file that [`header`](Self::header) came from even if
    /// another one has taken its name.
    ///
    /// # Errors
    ///
    /// The system's, if it cannot tell.
    pub fn file_metadata(&self) -> std::io::Result<std::fs::Metadata> {
        self.blob_iter.file_metadata()
    }

    /// Tries to open the file at the given path and constructs an `ElementReader` from this.
    ///
    /// Reads and parses the PBF header from the first blob. Returns an error if the file
    /// cannot be opened or the first blob is not an `OsmHeader` blob.
    ///
    /// # Example
    /// ```
    /// use pbfhogg::*;
    ///
    /// # fn foo() -> Result<()> {
    /// let reader = ElementReader::from_path("tests/test.osm.pbf")?;
    /// # Ok(())
    /// # }
    /// # foo().unwrap();
    /// ```
    pub fn from_path<P: AsRef<Path>>(path: P) -> Result<Self> {
        let mut blob_iter = BlobReader::from_path(path)?;
        let header = read_header_blob(&mut blob_iter)?;
        Ok(ElementReader {
            blob_iter,
            header,
            resources: None,
            decode_threads: None,
            pipeline_config: PipelineConfig::default(),
            blob_filter: None,
            diagnostics: crate::host::Diagnostics::discard(),
        })
    }

    /// Open a file for reading with O_DIRECT (bypasses page cache).
    #[cfg(feature = "linux-direct-io")]
    pub fn from_path_direct<P: AsRef<Path>>(path: P) -> Result<Self> {
        let mut blob_iter = BlobReader::from_path_direct(path)?;
        let header = read_file_header(&mut blob_iter)?;
        Ok(ElementReader {
            blob_iter,
            header,
            resources: None,
            decode_threads: None,
            pipeline_config: PipelineConfig::default(),
            blob_filter: None,
            diagnostics: crate::host::Diagnostics::discard(),
        })
    }

    /// Open a file, choosing page-cache eviction up front.
    ///
    /// Forwards to [`BlobReader::evict_page_cache`]; see that method for what
    /// eviction does and when you might want it. Eviction is off by default
    /// for the file constructors.
    ///
    /// This is the constructor to use when eviction should cover the *whole*
    /// file. [`ElementReader::from_path`] reads and decodes the header blob
    /// before it returns, and the eviction decision has to be made before that
    /// read - see [`ElementReader::evict_page_cache`].
    ///
    /// ```
    /// # fn foo() -> pbfhogg::Result<()> {
    /// // A one-pass read of a file larger than RAM, header included.
    /// let reader = pbfhogg::ElementReader::from_path_with_eviction("tests/test.osm.pbf", true)?;
    /// # Ok(())
    /// # }
    /// # foo().unwrap();
    /// ```
    pub fn from_path_with_eviction<P: AsRef<Path>>(path: P, enabled: bool) -> Result<Self> {
        let mut blob_iter = BlobReader::from_path(path)?.evict_page_cache(enabled);
        let header = read_header_blob(&mut blob_iter)?;
        Ok(ElementReader {
            blob_iter,
            header,
            resources: None,
            decode_threads: None,
            pipeline_config: PipelineConfig::default(),
            blob_filter: None,
            diagnostics: crate::host::Diagnostics::discard(),
        })
    }

    /// Enable or disable page-cache eviction behind the read head, from the
    /// *next* blob onwards.
    ///
    /// Forwards to [`BlobReader::evict_page_cache`]. Note the "from the next
    /// blob onwards": every `ElementReader` file constructor reads and decodes
    /// the header blob before returning, so by the time this method can be
    /// called the header has already been read under the constructor's choice
    /// (no eviction, for the public constructors). Passing `true` here
    /// therefore evicts behind the element blobs, and on a stream the header's
    /// pages go with the first of them, because the advised range is the whole
    /// consumed prefix. Use [`ElementReader::from_path_with_eviction`] to fix the choice
    /// before the header is read.
    #[must_use]
    pub fn evict_page_cache(mut self, enabled: bool) -> Self {
        self.blob_iter = self.blob_iter.evict_page_cache(enabled);
        self
    }

    /// Open a file under `host`: buffered or O_DIRECT per `direct`, with the
    /// host's diagnostics, resources, page-cache policy and invocation, all
    /// applied before the header blob is read. Like the other public
    /// constructors it reads any file, partially indexed or not.
    pub fn open_with<'a>(
        source: impl Into<crate::read::input::InputSource<'a>>,
        direct: bool,
        host: &crate::host::Host,
    ) -> Result<Self> {
        let host = &host.enter()?;
        Self::with_blobs(BlobReader::open_with(source, direct, host)?, host)
    }

    /// Open a file for a command run under `host` ([`Self::open_with`]). As a
    /// command input it refuses a partially indexed file in every iteration
    /// mode, whatever blob filter is set ([`BlobReader::open_in`]).
    pub(crate) fn open_in<'a>(
        source: impl Into<crate::read::input::InputSource<'a>>,
        direct: bool,
        host: &crate::host::Entered<'_>,
    ) -> Result<Self> {
        Self::with_blobs(BlobReader::open_in(source, direct, host)?, host)
    }

    /// An element reader over `blob_iter`, opened under `host`: reads the
    /// header blob.
    pub(crate) fn with_blobs(
        mut blob_iter: BlobReader<FileReader>,
        host: &crate::host::Entered<'_>,
    ) -> Result<Self> {
        let header = read_file_header(&mut blob_iter)?;
        Ok(Self {
            blob_iter,
            header,
            resources: Some(crate::host::ResourcesHandle(std::sync::Arc::clone(
                &host.resources,
            ))),
            decode_threads: None,
            pipeline_config: PipelineConfig::default(),
            blob_filter: None,
            diagnostics: host.diagnostics.clone(),
        })
    }

    /// Open a file, selecting buffered or O_DIRECT based on the `direct` flag.
    /// The page cache is left alone; see [`ElementReader::evict_page_cache`].
    pub fn open<P: AsRef<Path>>(path: P, direct: bool) -> Result<Self> {
        let mut blob_iter = BlobReader::open(path, direct)?;
        let header = read_file_header(&mut blob_iter)?;
        Ok(ElementReader {
            blob_iter,
            header,
            resources: None,
            decode_threads: None,
            pipeline_config: PipelineConfig::default(),
            blob_filter: None,
            diagnostics: crate::host::Diagnostics::discard(),
        })
    }
}

/// [`read_header_blob`] for a file reader, with a direct stream's read-ahead
/// held back: the header is read before the threads its caller requires
/// exist. [`ElementReader::new`] over a direct `FileReader` cannot do this;
/// there a header frame of more than `DIRECT_STREAM_READ_AHEAD_AFTER` bytes
/// can start read-ahead early.
fn read_file_header(blob_iter: &mut BlobReader<FileReader>) -> Result<HeaderBlock> {
    blob_iter.hold_read_ahead(true);
    let header = read_header_blob(blob_iter);
    blob_iter.hold_read_ahead(false);
    header
}

/// Read and parse the header blob from a `BlobReader`.
///
/// Consumes the first blob from the reader. Returns an error if there are no blobs
/// or the first blob is not an `OsmHeader`.
fn read_header_blob<R: Read + Send>(blob_iter: &mut BlobReader<R>) -> Result<HeaderBlock> {
    // `leading_header` judges the first frame's type before parsing its
    // body, so a file opening with a data blob is header-less even when
    // that blob is corrupt.
    let blob = blob_iter.leading_header()?;
    // Only data frames carry elements, so an element reader passes every
    // later frame of unknown type by its extent, unparsed. Judged after the
    // leading header, which must be the OSMHeader whatever else is skipped.
    blob_iter.set_unknown_frames(UnknownFrames::Pass);
    match blob
        .decode()
        .map_err(|e| blob.locate_error(blob_iter.source(), e))?
    {
        BlobDecode::OsmHeader(header) => Ok(*header),
        _ => Err(new_missing_header_in(blob_iter.source())),
    }
}

// ---------------------------------------------------------------------------
// PipelinedBlocks iterator
// ---------------------------------------------------------------------------

/// Iterator over decoded [`PrimitiveBlock`]s from a pipelined PBF reader.
///
/// Created by [`ElementReader::into_blocks_pipelined`]. The 3-stage pipeline
/// runs in a background thread; blocks are delivered in file order via a bounded
/// channel. Dropping this iterator signals the pipeline to shut down promptly,
/// and waits for it: a pipeline blocked in a `Read` the caller supplied is
/// waited for until that read returns, which is the caller's to ensure.
pub struct PipelinedBlocks {
    rx: Option<Receiver<Result<PrimitiveBlock>>>,
    handle: Option<JoinHandle<()>>,
    /// Set by the pipeline thread immediately before it returns. Distinguishes
    /// "the sender was dropped because the work finished" from "the sender was
    /// dropped because the thread unwound".
    completed: std::sync::Arc<std::sync::atomic::AtomicBool>,
    /// The pipeline's stop flag, set on drop before the channel closes.
    stop: std::sync::Arc<std::sync::atomic::AtomicBool>,
    /// The invocation the pipeline runs under: the handle that admits each
    /// `next` and issues each block it returns.
    invocation: crate::host::Invocation,
    /// This session's census ticket. It retires with the session; the
    /// background thread holds the pipeline's permit itself.
    _ticket: crate::host::Ticket,
}

impl Iterator for PipelinedBlocks {
    type Item = Result<PrimitiveBlock>;

    fn next(&mut self) -> Option<Self::Item> {
        self.rx.as_ref()?;
        // Refused only once the invocation sealed, which its pipeline's
        // permit rules out until the pipeline has finished: what it left
        // queued is then given up, once, and the iterator ends.
        let call = match self.invocation.call() {
            Ok(call) => call,
            Err(sealed) => {
                self.rx = None;
                return Some(Err(sealed));
            }
        };
        // The queue is read-ahead the caller has not reached: a call that
        // begins with the token tripped stops here, whatever is queued (a
        // failure included), as a sequential read of the next blob would,
        // and never waits on the producer. Ending the session drops the
        // queue, which also releases a producer parked in its send.
        if let Err(cancelled) = self.invocation.check() {
            self.rx = None;
            return Some(Err(cancelled));
        }
        let received = self.rx.as_ref()?.recv();
        // Tripped while waiting: the block is not delivered. A failure that
        // arrived is passed through below (the cancel raced it; either
        // answer is truthful), and a clean end decides at this checkpoint.
        if !matches!(received, Ok(Err(_)))
            && let Err(cancelled) = self.invocation.check()
        {
            self.rx = None;
            return Some(Err(cancelled));
        }
        match received {
            Ok(Ok(block)) => Some(Ok(block.issued(&call))),
            Ok(Err(e)) => {
                // Terminal: the producer sends nothing after it, and its
                // normal exit must not read as a second outcome.
                self.rx = None;
                Some(Err(e))
            }
            Err(_) => {
                // The channel closed. On the normal path the pipeline thread
                // has already sent every block (and any error) and set
                // `completed` before dropping its sender, so this is
                // end-of-iteration. On a panic it dropped the sender while
                // unwinding with `completed` still false - and `Drop` below
                // cannot return an error, so returning `None` here
                // would report a crashed pipeline as a cleanly ended file.
                self.rx = None;
                if self.completed.load(std::sync::atomic::Ordering::Acquire) {
                    None
                } else {
                    // A panic is `Panicked`; a thread that ended unpanicked
                    // without completing is a broken invariant.
                    Some(Err(match self.handle.take().map(JoinHandle::join) {
                        Some(Err(payload)) => crate::error::panic_error("pipeline thread", payload),
                        _ => Error::internal("pipeline thread terminated without completing"),
                    }))
                }
            }
        }
    }
}

impl Drop for PipelinedBlocks {
    fn drop(&mut self) {
        // Stop the walk between frames, then close the channel, which wakes
        // a stage blocked on delivering to it.
        self.stop.store(true, std::sync::atomic::Ordering::Relaxed);
        drop(self.rx.take());
        // Join the background thread (waits for pipeline cleanup). An early
        // iterator drop has no error return channel. Do not resume its panic:
        // this may already be cleanup during another unwind. Exhausting the
        // iterator reports the payload through `next` instead. Nor is the
        // payload dropped: its destructor is caller code (a caller `Read`
        // can panic with any payload) and could panic again during that
        // unwind, which aborts; `discard_join` forgets an opaque one.
        if let Some(h) = self.handle.take() {
            crate::error::discard_join(h.join());
        }
    }
}

// Tests use `unwrap()` freely: a panic is the correct failure mode for a unit
// test - it fails immediately with a backtrace at the exact call site. The
// crate-wide `unwrap_used = "deny"` lint targets production code.
#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::{
        Batch, BatchQueue, ByteBudget, ElementReader, PipelinedBlocks, TryAcquire, par_fold_blobs,
    };
    use crate::error::{BlobError, ErrorKind};
    use std::io::{Cursor, Read};
    use std::sync::Arc;

    #[test]
    fn injected_resources_are_lazy_and_explicit_workers_take_precedence() {
        use std::num::NonZeroUsize;
        use std::sync::atomic::{AtomicUsize, Ordering};

        struct CountProbes(Arc<AtomicUsize>);
        impl crate::host::Resources for CountProbes {
            fn parallelism(&self) -> Option<NonZeroUsize> {
                self.0.fetch_add(1, Ordering::Relaxed);
                NonZeroUsize::new(4)
            }

            fn memory_available(&self) -> Option<u64> {
                panic!("reader worker sizing must not probe memory");
            }
        }

        for pipelined in [false, true] {
            for explicit in [false, true] {
                let probes = Arc::new(AtomicUsize::new(0));
                let mut reader = ElementReader::for_tests(Cursor::new(build_pbf(1)))
                    .expect("fixture header")
                    .resources(Arc::new(CountProbes(Arc::clone(&probes))));
                assert_eq!(probes.load(Ordering::Relaxed), 0, "setter is lazy");
                if explicit {
                    reader = reader.decode_threads(1);
                }
                let count = if pipelined {
                    let mut count = 0;
                    reader
                        .for_each_pipelined(|_| count += 1)
                        .expect("pipelined fixture");
                    count
                } else {
                    reader
                        .par_map_reduce(|_| 1_usize, || 0, |a, b| a + b)
                        .expect("parallel fixture")
                };
                assert_eq!(count, 4);
                assert_eq!(probes.load(Ordering::Relaxed), usize::from(!explicit));
            }
        }
    }

    /// Public file readers keep the page cache unless asked, and an eviction
    /// request has to be supplied before the header blob is read to cover it.
    ///
    /// The distinction this test draws is "the header was read without
    /// eviction" versus "the header was evicted". A reader in either state can
    /// carry an armed `evict_prefix` callback afterwards, so the callback
    /// cannot tell them apart;
    /// the fadvise call count can, and it is what the kernel actually saw.
    ///
    /// These public constructors stay usable from tests on purpose: they
    /// exercise page-cache behaviour through sequential reads, which is what
    /// this test pins. Parallel fixtures must inject fixed resources instead
    /// of reaching the host through them, but that is a rule about the
    /// parallel fixtures, so no ban on these constructors is applied.
    #[test]
    #[cfg(target_os = "linux")]
    fn public_readers_keep_the_page_cache_unless_asked() {
        let dir = crate::path_guard::tests::scratch();
        let fixture = dir.child("input.osm.pbf");
        crate::test_support::multi_blob_pbf(&fixture);
        let path = fixture.as_path();

        // The default keeps: the header blob is read and nothing is advised.
        let default_keep = ElementReader::from_path(path).unwrap();
        assert_eq!(
            default_keep.blob_iter.evict_call_count(),
            0,
            "a public reader must not evict by default"
        );

        // Post-hoc opt-in: the header blob was already read under the default,
        // so no fadvise has been issued for it yet.
        let late = ElementReader::from_path(path)
            .unwrap()
            .evict_page_cache(true);
        assert_eq!(
            late.blob_iter.evict_call_count(),
            0,
            "from_path reads the header eagerly, so a post-hoc opt-in cannot \
             have advised the header blob - if this is 1 the constructor stopped \
             honouring the default and the doc comment on evict_page_cache is stale"
        );

        // Up-front opt-in: the header blob itself is advised away.
        let early = ElementReader::from_path_with_eviction(path, true).unwrap();
        assert_eq!(
            early.blob_iter.evict_call_count(),
            1,
            "from_path_with_eviction(true) must evict from the header blob on"
        );

        // And the element stream is the same either way.
        let count = |reader: ElementReader<crate::read::file_reader::FileReader>| {
            let mut n = 0usize;
            reader.for_each(|_| n += 1).unwrap();
            n
        };
        let kept = count(ElementReader::from_path(path).unwrap());
        let evicted = count(ElementReader::from_path_with_eviction(path, true).unwrap());
        assert_eq!(kept, evicted, "eviction must not change what is delivered");
        assert!(kept > 0, "the fixture must contain elements");
    }

    #[test]
    fn sorted_history_allows_repeated_node_ids_in_both_iteration_paths() {
        use crate::block_builder::{BlockBuilder, Metadata};
        use crate::write::HeaderBuilder;
        use crate::writer::{Compression, PbfWriter};

        let mut pbf = Vec::new();
        {
            let mut writer = PbfWriter::new(&mut pbf, Compression::None);
            let header = HeaderBuilder::new().sorted().historical().build().unwrap();
            writer.write_header(&header).unwrap();

            let first = Metadata {
                version: 1,
                timestamp: 1,
                changeset: 1,
                uid: 1,
                user: "history",
                visible: true,
            };
            let second = Metadata {
                version: 2,
                timestamp: 2,
                changeset: 2,
                uid: 1,
                user: "history",
                visible: true,
            };
            let mut block = BlockBuilder::new();
            block.add_node(1, 0, 0, std::iter::empty::<(&str, &str)>(), Some(&first));
            block.add_node(1, 0, 0, std::iter::empty::<(&str, &str)>(), Some(&second));
            writer
                .write_primitive_block(block.take().unwrap().unwrap())
                .unwrap();
            writer.flush().unwrap();
        }

        let mut sequential_count = 0;
        ElementReader::for_tests(Cursor::new(pbf.clone()))
            .unwrap()
            .for_each(|_| sequential_count += 1)
            .unwrap();
        assert_eq!(sequential_count, 2);

        let mut pipelined_count = 0;
        ElementReader::for_tests(Cursor::new(pbf))
            .unwrap()
            .decode_threads(1)
            .for_each_pipelined(|_| pipelined_count += 1)
            .unwrap();
        assert_eq!(pipelined_count, 2);
    }

    /// A thread count no machine has is a request for as many as there may
    /// be.
    #[test]
    fn decode_threads_is_clamped_at_both_ends() {
        let max = crate::tunables::MAX_WORKER_THREADS;
        for (asked, set) in [(0, 1), (3, 3), (max, max), (usize::MAX, max)] {
            let reader = ElementReader::for_tests(Cursor::new(build_pbf(1))).unwrap();
            assert_eq!(reader.decode_threads(asked).decode_threads, Some(set));
        }
    }

    /// Such a count gets as far as starting a thread, which is refused here so
    /// that the test needs none: it panicked on the room for the handles.
    #[cfg(pbfhogg_test_hooks)]
    #[test]
    fn par_map_reduce_survives_an_absurd_thread_count() {
        let invocation = crate::host::Invocation::new();
        invocation
            .faults()
            .scoped_spawn_refuse_at
            .store(0, std::sync::atomic::Ordering::SeqCst);
        let refused = ElementReader::for_tests(Cursor::new(build_pbf(2)))
            .unwrap()
            .invocation(invocation)
            .decode_threads(usize::MAX)
            .par_map_reduce(|_| 1_u64, || 0, |a, b| a + b)
            .unwrap_err();
        assert!(
            refused
                .report()
                .contains(crate::test_hooks::INJECTED_SCOPED_SPAWN_REFUSAL),
            "{refused:?}"
        );
    }

    // The `par_map_reduce` frame pump admits blobs against `ByteBudget` before
    // reading further; these pin that bounded-admission contract deterministically
    // (no I/O, no threads-of-decode) so the reader working set stays bounded.

    /// Waits until `n` acquirers are parked in `budget`'s wait.
    fn budget_parked(budget: &ByteBudget, n: usize) {
        budget.bytes_while_parked(n);
    }

    #[test]
    fn byte_budget_blocks_at_cap_until_release() {
        let budget = Arc::new(ByteBudget::new(10));
        let held = budget.acquire(6).unwrap();
        let (admitted, ()) = crate::test_support::with_parked_thread(
            "the acquirer was not admitted after release",
            // 6 + 5 > 10 and the budget is non-empty, so this blocks.
            || budget.acquire(5).is_some(),
            // An unwind drops `held`, which is the release.
            || {},
            || {
                // The acquirer found no room and parked: it blocked.
                budget_parked(&budget, 1);
                drop(held);
            },
        );
        assert!(admitted, "acquire must succeed once capacity frees up");
    }

    #[test]
    fn byte_budget_admits_oversized_when_empty() {
        // A single legal blob larger than the whole cap must not deadlock: it is
        // admitted unconditionally when nothing else is in flight.
        let budget = ByteBudget::new(10);
        assert!(budget.acquire(100).is_some());
    }

    /// A non-blocking admission tells capacity it lacks from a cancelled run,
    /// a batch's charge accounts exactly what its blobs were admitted with,
    /// and dropping the batch returns all of it.
    #[test]
    fn try_acquire_and_batch_charges_account_exactly() {
        let budget = ByteBudget::new(10);
        let TryAcquire::Admitted(first) = budget.try_acquire(6) else {
            panic!("6 bytes fit an empty budget of 10");
        };
        assert!(matches!(budget.try_acquire(5), TryAcquire::WouldBlock));
        let TryAcquire::Admitted(second) = budget.try_acquire(4) else {
            panic!("6 + 4 fits a budget of 10");
        };
        let buf = build_pbf(2);
        let ElementReader { mut blob_iter, .. } =
            ElementReader::for_tests(Cursor::new(buf)).unwrap();
        let mut batch = Batch::new(&budget);
        batch.add(blob_iter.next_blob().unwrap().unwrap(), first);
        batch.add(blob_iter.next_blob().unwrap().unwrap(), second);
        assert_eq!(batch.bytes(), 10);
        assert!(matches!(budget.try_acquire(1), TryAcquire::WouldBlock));
        drop(batch);
        assert!(matches!(budget.try_acquire(10), TryAcquire::Admitted(_)));
        budget.shutdown();
        assert!(matches!(budget.try_acquire(1), TryAcquire::Shutdown));
    }

    /// A budget smaller than any two blobs, with batches of many blobs: the
    /// pump holds its partial batch when the next blob does not fit, so it
    /// must dispatch that batch before waiting, or it waits forever on bytes
    /// only it could release.
    #[test]
    fn a_budget_below_a_partial_batch_still_completes() {
        let buf = build_pbf(6);
        let result = assert_completes("tiny budget", move || {
            let ElementReader { blob_iter, .. } =
                ElementReader::for_tests(Cursor::new(buf)).unwrap();
            par_fold_blobs(
                blob_iter,
                2,
                1, // every second blob would wait
                64,
                super::PAR_BATCH_MAX_BYTES,
                |_e| 1_u64,
                || 0_u64,
                |a, b| a + b,
            )
        })
        .expect("orchestration must not panic");
        assert_eq!(result.unwrap(), 24, "6 blobs x 4 dense nodes");
    }

    #[test]
    fn byte_budget_shutdown_unblocks_acquirer() {
        let budget = Arc::new(ByteBudget::new(10));
        let _held = budget.acquire(10).unwrap();
        let (admitted, ()) = crate::test_support::with_parked_thread(
            "shutdown did not wake the acquirer",
            || budget.acquire(5).is_some(),
            || budget.shutdown(),
            || {
                budget_parked(&budget, 1);
                budget.shutdown();
            },
        );
        assert!(
            !admitted,
            "shutdown must wake a blocked acquirer and return false"
        );
    }

    #[test]
    fn batch_queue_drains_then_closes() {
        // pop() blocks on an empty open queue, so only pop after pushing/closing.
        let budget = ByteBudget::new(1);
        let queue = BatchQueue::new();
        queue.push(Batch::new(&budget));
        queue.close();
        assert!(queue.pop().is_some(), "queued batch drains after close");
        assert!(queue.pop().is_none(), "closed empty queue returns None");
    }

    #[test]
    fn batch_queue_close_wakes_blocked_consumer() {
        let queue = BatchQueue::new();
        let (closed, ()) = crate::test_support::with_parked_thread(
            "close did not wake the consumer",
            || queue.pop().is_none(),
            || queue.close(),
            || {
                // The consumer is parked on the empty, open queue, so the
                // close below is a wakeup, not a closed queue found on entry.
                drop(crate::test_support::wait_parked(
                    &queue.inner,
                    &queue.observer,
                    |s| &s.parked,
                    1,
                ));
                queue.close();
            },
        );
        assert!(closed, "close must wake a blocked consumer with None");
    }

    // ---- par_map_reduce orchestration failure paths --------------------------
    //
    // These drive the whole worker-resident fold end to end - the queue/budget
    // unit tests above cannot expose the pump/worker deadlocks. Each risky path
    // runs under a watchdog: if a missing cancellation guard reintroduces a
    // deadlock, the watchdog panics with a clear message instead of hanging the
    // whole suite.

    /// Build an in-memory PBF: one header blob plus `data_blobs` OsmData blobs,
    /// four dense nodes each. Enough distinct blobs to exercise batching,
    /// budget backpressure, and mid-stream failures.
    fn build_pbf(data_blobs: usize) -> Vec<u8> {
        use crate::block_builder::BlockBuilder;
        use crate::write::HeaderBuilder;
        use crate::writer::{Compression, PbfWriter};

        let mut buf = Vec::new();
        {
            let mut writer = PbfWriter::new(&mut buf, Compression::default());
            let header = HeaderBuilder::new().build().unwrap();
            writer.write_header(&header).unwrap();
            for _ in 0..data_blobs {
                let mut bb = BlockBuilder::new();
                // Dense-node ids must ascend within a block; each block builder
                // starts fresh, so a local 1..=4 range per block is fine. Blob
                // content need not differ - only the blob count matters here.
                for i in 1..=4_i32 {
                    bb.add_node(
                        i64::from(i),
                        500_000_000 + i,
                        100_000_000 + i,
                        std::iter::empty::<(&str, &str)>(),
                        None,
                    );
                }
                let block = bb.take().unwrap().unwrap();
                writer.write_primitive_block(block).unwrap();
            }
            writer.flush().unwrap();
        }
        buf
    }

    /// Byte offset where the first OsmData blob begins - i.e. the point the
    /// frame pump starts reading after the header blob was consumed in
    /// `ElementReader::new`.
    fn first_data_blob_offset(buf: &[u8]) -> usize {
        use crate::read::blob::BlobReader;
        let mut r = BlobReader::new_seekable(Cursor::new(buf.to_vec())).unwrap();
        let _header = r.next().unwrap().unwrap();
        let first_data = r.next().unwrap().unwrap();
        usize::try_from(first_data.offset().unwrap().0).unwrap()
    }

    /// Run `f` under a fail-stop hang bound: a deadlock ends the test binary
    /// with `label` and the test's name instead of detaching a hung thread.
    /// Returns the caught result so callers can assert an expected panic.
    fn assert_completes<T>(label: &str, f: impl FnOnce() -> T) -> std::thread::Result<T> {
        let _bound = pbfhogg_test_scratch::HangBound::arm(
            crate::tunables::TEST_HANG_BOUND,
            crate::tunables::TEST_HANG_REPORT_GRACE,
            label,
        );
        std::panic::catch_unwind(std::panic::AssertUnwindSafe(f))
    }

    /// A `Read` that serves `data[..panic_at]` then panics on any further read,
    /// simulating an I/O source that faults mid-stream inside the frame pump.
    struct PanicAfterRead {
        data: Vec<u8>,
        pos: usize,
        panic_at: usize,
    }

    impl Read for PanicAfterRead {
        fn read(&mut self, out: &mut [u8]) -> std::io::Result<usize> {
            assert!(
                self.pos <= self.panic_at,
                "reader served past its panic threshold"
            );
            if self.pos >= self.panic_at {
                panic!("boom in Read during pump");
            }
            let end = (self.pos + out.len()).min(self.panic_at);
            let n = end - self.pos;
            out[..n].copy_from_slice(&self.data[self.pos..end]);
            self.pos += n;
            Ok(n)
        }
    }

    #[test]
    fn par_map_reduce_accepts_borrowed_non_static_reader() {
        // The whole reason par_map_reduce uses scoped threads: it must accept a
        // reader borrowing local data (no `R: 'static`). `Cursor<&[u8]>` borrows
        // `buf`, so this only compiles if the bound really is absent - and the
        // count proves the borrowed path decodes correctly.
        let buf = build_pbf(3);
        let reader = ElementReader::for_tests(Cursor::new(buf.as_slice())).unwrap();
        let count = reader
            .par_map_reduce(|_e| 1_u64, || 0_u64, |a, b| a + b)
            .unwrap();
        assert_eq!(count, 12, "3 blobs x 4 dense nodes");
    }

    #[test]
    fn worker_panic_one_worker_over_budget_does_not_deadlock() {
        // decode_threads(1) + a 1-byte budget: the pump admits blob 0 then
        // blocks in `acquire`, and the single worker panics folding blob 0.
        // Without the worker cancel guard (release + shutdown), the pump would
        // block in `acquire` forever and never reach the join loop.
        let buf = build_pbf(4);
        let result = assert_completes("worker panic", move || {
            let ElementReader { blob_iter, .. } =
                ElementReader::for_tests(Cursor::new(buf)).unwrap();
            par_fold_blobs(
                blob_iter,
                1, // one worker
                1, // tiny budget: pump blocks after blob 0
                1, // one blob per batch: deliver eagerly
                super::PAR_BATCH_MAX_BYTES,
                |_e| -> u64 { panic!("boom in map_op") },
                || 0_u64,
                |a, b| a + b,
            )
        });
        let payload =
            result.expect_err("a worker panic must propagate as a panic, not be swallowed");
        assert_eq!(
            crate::test_support::panic_text(&*payload).as_deref(),
            Some("boom in map_op")
        );
    }

    #[test]
    fn panicking_read_during_pump_does_not_deadlock() {
        // A Read that faults on the pump's first data-blob read. The calling
        // thread unwinds inside the scope with workers blocked on the open
        // queue; the calling-thread cancel guard must close the queue so
        // scope-join completes and the panic propagates.
        let buf = build_pbf(3);
        let panic_at = first_data_blob_offset(&buf);
        let result = assert_completes("panicking read", move || {
            let reader = ElementReader::for_tests(PanicAfterRead {
                data: buf,
                pos: 0,
                panic_at,
            })
            .unwrap();
            reader.par_map_reduce(|_e| 1_u64, || 0_u64, |a, b| a + b)
        });
        let payload =
            result.expect_err("a panicking Read must propagate, not deadlock scope cleanup");
        assert_eq!(
            crate::test_support::panic_text(&*payload).as_deref(),
            Some("boom in Read during pump")
        );
    }

    /// A frame of an unknown type declaring `len` bytes of payload, which
    /// follow it as zeros: no `Blob` message.
    fn unknown_frame(len: usize) -> Vec<u8> {
        use crate::read::wire_schema::blob_header;
        use protohoggr::{encode_bytes_field, encode_int32_field};

        let mut header = Vec::new();
        encode_bytes_field(&mut header, blob_header::TYPE, b"x-vendor");
        encode_int32_field(
            &mut header,
            blob_header::DATASIZE,
            i32::try_from(len).unwrap(),
        );
        let mut frame = u32::try_from(header.len()).unwrap().to_be_bytes().to_vec();
        frame.extend_from_slice(&header);
        frame.resize(frame.len() + len, 0);
        frame
    }

    /// Trips the pump's shutdown once a read lands inside `trip`, and
    /// records whether any read started at or past `end`.
    struct TripInside {
        inner: Cursor<Vec<u8>>,
        trip: std::ops::Range<u64>,
        end: u64,
        budget: std::sync::Arc<ByteBudget>,
        read_past: std::sync::Arc<std::sync::atomic::AtomicBool>,
    }

    impl Read for TripInside {
        fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
            let at = self.inner.position();
            if at >= self.end {
                self.read_past
                    .store(true, std::sync::atomic::Ordering::Relaxed);
            }
            let n = self.inner.read(buf)?;
            if n > 0 && self.trip.contains(&at) {
                self.budget.shutdown();
            }
            Ok(n)
        }
    }

    /// The pump sees a worker's shutdown between frames, a skipped frame of
    /// unknown type included: tripped while it passes such a frame, it reads
    /// no further header, though a data blob follows.
    #[test]
    fn the_pump_stops_after_a_skipped_frame_on_shutdown() {
        let header = build_pbf(0);
        let whole = build_pbf(1);
        let frame = unknown_frame(64 * 1024);
        let start = header.len() as u64;
        let end = start + frame.len() as u64;
        let mut bytes = header;
        bytes.extend_from_slice(&frame);
        bytes.extend_from_slice(&whole[bytes.len() - frame.len()..]);

        let budget = std::sync::Arc::new(ByteBudget::new(super::PAR_INFLIGHT_BUDGET));
        let read_past = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let source = TripInside {
            inner: Cursor::new(bytes),
            trip: start..end,
            end,
            budget: std::sync::Arc::clone(&budget),
            read_past: std::sync::Arc::clone(&read_past),
        };
        let ElementReader { blob_iter, .. } = ElementReader::for_tests(source).unwrap();
        let queue = BatchQueue::new();
        super::pump_blobs(blob_iter, &queue, &budget, 1, super::PAR_BATCH_MAX_BYTES).unwrap();
        assert!(budget.is_shutdown());
        assert!(
            !read_past.load(std::sync::atomic::Ordering::Relaxed),
            "the pump read past the skipped frame after shutdown"
        );
    }

    /// A source that, after a header, supplies frames of unknown type
    /// without end.
    struct EndlessUnknown {
        head: Cursor<Vec<u8>>,
        frame: Vec<u8>,
        at: usize,
    }

    impl Read for EndlessUnknown {
        fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
            let n = self.head.read(buf)?;
            if n > 0 {
                return Ok(n);
            }
            let n = buf.len().min(self.frame.len() - self.at);
            buf[..n].copy_from_slice(&self.frame[self.at..self.at + n]);
            self.at = (self.at + n) % self.frame.len();
            Ok(n)
        }
    }

    /// Dropping the block iterator stops the walk between frames: a stream
    /// of skipped frames, which never delivers a block, does not keep the
    /// drop waiting.
    #[test]
    fn dropping_the_block_iterator_stops_a_walk_of_skipped_frames() {
        let source = EndlessUnknown {
            head: Cursor::new(build_pbf(0)),
            frame: unknown_frame(4096),
            at: 0,
        };
        let blocks = ElementReader::for_tests(source)
            .unwrap()
            .into_blocks_pipelined()
            .unwrap();
        assert_completes("drop over endless skipped frames", move || drop(blocks))
            .expect("the drop does not panic");
    }

    #[test]
    fn read_error_wins_over_simultaneous_decode_error() {
        // Corrupt the sole data blob's zlib trailer (a decode error once a
        // worker touches it) and append a framing (read) error right after it.
        // The pump reads the bad frame; with batch_max_blobs = 1 the corrupt
        // blob is already in flight to a worker, so both errors race. The
        // framing error must win deterministically.
        let mut buf = build_pbf(1);
        let n = buf.len();
        // The zlib stream's 4-byte adler32 trailer ends the file; flipping it
        // guarantees an inflate failure while leaving all framing/lengths intact.
        for b in &mut buf[n - 4..n] {
            *b ^= 0xFF;
        }
        // A length prefix declaring a BlobHeader >= MAX_BLOB_HEADER_SIZE makes
        // the pump's next read a hard HeaderTooBig framing error.
        buf.extend_from_slice(&[0x00, 0x01, 0x00, 0x00]); // 65536 == MAX

        let result = assert_completes("read vs decode", move || {
            let ElementReader { blob_iter, .. } =
                ElementReader::for_tests(Cursor::new(buf)).unwrap();
            par_fold_blobs(
                blob_iter,
                2,
                super::PAR_INFLIGHT_BUDGET,
                1, // deliver the corrupt blob to a worker before the bad frame
                super::PAR_BATCH_MAX_BYTES,
                |_e| 1_u64,
                || 0_u64,
                |a, b| a + b,
            )
        })
        .expect("orchestration must not panic");
        let err = result.expect_err("must surface an error");
        assert!(
            matches!(err.kind(), ErrorKind::Blob(BlobError::HeaderTooBig { .. })),
            "framing/read error must win over the decode error, got {err:?}"
        );
    }

    /// A pipeline thread that dies without finishing must surface as an error,
    /// not as a clean end of file.
    ///
    /// `PipelinedBlocks::next` receives from a channel whose only sender lives
    /// on the pipeline thread, so a panic there closes the channel exactly as
    /// normal completion does. Mapping the receive failure straight to `None`
    /// therefore reported a crashed pipeline as "the file ended", which is
    /// silent data loss with a zero exit code. The `completed` flag is what
    /// tells the two apart.
    ///
    /// Both halves are asserted: a thread that completes normally must still
    /// end iteration with `None`, or this test would pass against an iterator
    /// that always reports an error.
    #[test]
    fn a_panicking_pipeline_thread_is_not_reported_as_end_of_file() {
        use std::sync::atomic::{AtomicBool, Ordering};

        let build = |panics: bool| {
            let (tx, rx) = std::sync::mpsc::sync_channel(1);
            let completed = Arc::new(AtomicBool::new(false));
            let thread_completed = Arc::clone(&completed);
            // Never parks (it panics or sets a flag and returns), and the
            // PipelinedBlocks under test owns the handle and joins it on
            // drop, so no test release or bound is owed here.
            let handle = std::thread::spawn(move || {
                let _tx = tx;
                if panics {
                    // Emulate an unwind on the pipeline thread: the sender is
                    // dropped without `completed` ever being set.
                    panic!("pipeline thread died");
                }
                thread_completed.store(true, Ordering::Release);
            });
            let call = crate::host::Call::detached();
            PipelinedBlocks {
                rx: Some(rx),
                handle: Some(handle),
                completed,
                stop: std::sync::Arc::default(),
                _ticket: call.ticket(crate::host::Kind::Session),
                invocation: call.handle().clone(),
            }
        };

        // Leave the process panic hook alone: other tests share this binary.
        let mut crashed = build(true);
        let item = crashed.next();

        let err = item
            .expect("a dead pipeline must yield an item, not end-of-iteration")
            .expect_err("and that item must be an error");
        assert!(
            matches!(
                err.kind(),
                crate::ErrorKind::Panicked { who, payload }
                    if who == "pipeline thread" && payload.contains("pipeline thread died")
            ),
            "expected the pipeline-death panic, got: {err}"
        );
        assert!(
            crashed.next().is_none(),
            "the error must be reported once, then iteration ends"
        );

        let mut clean = build(false);
        assert!(
            clean.next().is_none(),
            "a pipeline that completed must end iteration cleanly"
        );

        // The two halves above exercise the iterator against a hand-built
        // channel. This one pins the wiring: the real pipeline thread must
        // actually set the flag, or every pipelined read in the crate would end
        // with the spurious error asserted above.
        let dir = crate::path_guard::tests::scratch();
        let fixture = dir.child("input.osm.pbf");
        crate::test_support::multi_blob_pbf(&fixture);
        let real = ElementReader::from_path(&fixture)
            .unwrap()
            .resources(crate::host::Host::for_tests().resources)
            .into_blocks_pipelined()
            .unwrap();
        let mut blocks = 0;
        for block in real {
            block.expect("a well-formed file must not yield a pipeline error");
            blocks += 1;
        }
        assert!(
            blocks > 0,
            "the fixture must deliver at least one block, or the loop above \
             asserts nothing"
        );

        // Early termination must stay clean too: dropping the iterator part-way
        // is a supported use (zipping, `take`), and must not turn into an error
        // on the next call.
        let mut partial = ElementReader::from_path(&fixture)
            .unwrap()
            .resources(crate::host::Host::for_tests().resources)
            .into_blocks_pipelined()
            .unwrap();
        partial
            .next()
            .expect("at least one block")
            .expect("first block must decode");
        drop(partial);
    }

    /// A cancel is reported at the caller's position: whatever the pipeline
    /// read ahead (blocks still queued, or a pipeline that already finished)
    /// is given up, the next call returns `Cancelled` once, and the
    /// iteration ends.
    #[test]
    fn a_cancelled_block_iterator_gives_up_what_it_read_ahead() {
        let dir = crate::path_guard::tests::scratch();
        let fixture = dir.child("input.osm.pbf");
        crate::test_support::multi_blob_pbf(&fixture);
        let open = |invocation: &crate::host::Invocation| {
            ElementReader::from_path(&fixture)
                .unwrap()
                .resources(crate::host::Host::for_tests().resources)
                .invocation(invocation.clone())
                .into_blocks_pipelined()
                .unwrap()
        };
        let is_cancelled = |item: Option<crate::Result<crate::PrimitiveBlock>>| match item {
            Some(Err(e)) => matches!(e.kind(), crate::ErrorKind::Cancelled),
            _ => false,
        };

        // Mid-file: blocks after the first may be queued or not; either way
        // none is delivered.
        let invocation = crate::host::Invocation::new();
        let mut blocks = open(&invocation);
        blocks.next().expect("a first block").expect("it decodes");
        let _outcome = invocation.cancel();
        assert!(
            is_cancelled(blocks.next()),
            "a cancel must stop the next call"
        );
        assert!(blocks.next().is_none(), "then the iteration ends");

        // Every block delivered, the pipeline finished: a cancel before the
        // closing call still decides it, as a read-only command's last
        // checkpoint does.
        let invocation = crate::host::Invocation::new();
        let mut blocks = open(&invocation);
        for _ in 0..3 {
            blocks.next().expect("a block").expect("it decodes");
        }
        let _outcome = invocation.cancel();
        assert!(
            is_cancelled(blocks.next()),
            "the closing call reports the cancel"
        );
        assert!(blocks.next().is_none());
    }

    /// A failure the pipeline queued ahead of the caller loses to a cancel
    /// that precedes the call; a failure received is terminal.
    #[test]
    fn a_queued_failure_loses_to_a_cancel_and_a_received_one_ends_iteration() {
        use std::sync::atomic::AtomicBool;
        let build = |invocation: &crate::host::Invocation| {
            let (tx, rx) = std::sync::mpsc::sync_channel(1);
            tx.send(Err(crate::Error::internal("queued failure")))
                .unwrap();
            drop(tx);
            let call = invocation.call().unwrap();
            PipelinedBlocks {
                rx: Some(rx),
                handle: None,
                completed: Arc::new(AtomicBool::new(true)),
                stop: Arc::default(),
                _ticket: call.ticket(crate::host::Kind::Session),
                invocation: invocation.clone(),
            }
        };

        let invocation = crate::host::Invocation::new();
        let mut blocks = build(&invocation);
        let _outcome = invocation.cancel();
        let err = blocks.next().expect("an item").map(drop).unwrap_err();
        assert!(
            matches!(err.kind(), crate::ErrorKind::Cancelled),
            "got: {err}"
        );
        assert!(blocks.next().is_none());

        let invocation = crate::host::Invocation::new();
        let mut blocks = build(&invocation);
        let err = blocks.next().expect("an item").map(drop).unwrap_err();
        assert!(err.to_string().contains("queued failure"), "got: {err}");
        let _outcome = invocation.cancel();
        assert!(
            blocks.next().is_none(),
            "a received failure is the one outcome: no later Cancelled"
        );
    }

    /// A pipeline thread that panicked with a payload whose destructor also
    /// panics is reported and torn down without that destructor running:
    /// `next` returns its `Panicked` error, and a drop during another unwind
    /// does not abort the process.
    #[test]
    fn a_hostile_panic_payload_is_never_dropped() {
        use std::sync::atomic::AtomicBool;
        struct Bomb;
        impl Drop for Bomb {
            fn drop(&mut self) {
                panic!("payload destructor ran");
            }
        }
        let build = || {
            let (tx, rx) = std::sync::mpsc::sync_channel::<crate::Result<crate::PrimitiveBlock>>(1);
            // Never parks; the iterator owns and joins the handle.
            let handle = std::thread::spawn(move || {
                let _tx = tx;
                std::panic::panic_any(Bomb);
            });
            let call = crate::host::Call::detached();
            PipelinedBlocks {
                rx: Some(rx),
                handle: Some(handle),
                completed: Arc::new(AtomicBool::new(false)),
                stop: Arc::default(),
                _ticket: call.ticket(crate::host::Kind::Session),
                invocation: call.handle().clone(),
            }
        };

        let mut reported = build();
        let err = reported.next().expect("an item").map(drop).unwrap_err();
        assert!(
            matches!(err.kind(), crate::ErrorKind::Panicked { who, .. } if who == "pipeline thread"),
            "got: {err}"
        );
        drop(reported);

        // Dropped unexhausted while another panic unwinds: dropping the
        // payload there would be a double panic, an abort.
        let torn_down = build();
        let unwound = std::panic::catch_unwind(std::panic::AssertUnwindSafe(move || {
            let _held = torn_down;
            panic!("caller unwinds");
        }));
        let payload = unwound.expect_err("the caller's panic unwinds");
        assert_eq!(
            crate::test_support::panic_text(&*payload).as_deref(),
            Some("caller unwinds")
        );
    }
}
