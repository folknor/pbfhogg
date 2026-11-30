//! Stage 1 appends complete request records to a file private to each
//! producer. The in-memory directory frames the bytes by bucket, in append
//! order. Stage 2 opens the files once and uses positional reads.

use std::io::Write;
use std::os::unix::fs::FileExt as _;
use std::sync::atomic::Ordering::Relaxed;

use super::request_frame::{Frame, HEADER_BYTES, LITERAL_BYTES};
use super::{IdRecord, Result, ShardCodec, stage1::PassACounters};
use crate::counters::Stopwatch;
use crate::error::Error;
use crate::host::Recorder;
use crate::scratch::{RunScratch, ScratchFile, ScratchPath};
use crate::tunables::{ALTW_REQUEST_EXTENT_BYTES, NUM_BUCKETS};

#[derive(Clone, Copy)]
struct Extent {
    offset: u64,
    len: usize,
}

pub(super) struct RequestWriter {
    file: ScratchFile,
    directory: RequestFile,
    buffers: memmap2::MmapMut,
    buffered: [usize; NUM_BUCKETS],
    frames: Vec<Frame>,
    repeats: u64,
    end: u64,
}

impl RequestWriter {
    pub(super) fn new(scratch: &RunScratch, worker: usize, framed: bool) -> Result<Self> {
        let path = scratch.file(&format!("id-W{worker}"))?;
        let file = crate::scratch::create_file(&path)?;
        // The buffer bank lives exactly as long as this producer. Small
        // heap allocations left hundreds of MiB in glibc's arenas after
        // Pass A, behind unrelated allocations from the way decoder.
        let buffers =
            memmap2::MmapMut::map_anon(NUM_BUCKETS * ALTW_REQUEST_EXTENT_BYTES).map_err(|e| {
                Error::from(e).context(format!("map request buffers for worker {worker}"))
            })?;
        Ok(Self {
            file,
            directory: RequestFile {
                path,
                buckets: vec![Vec::new(); NUM_BUCKETS],
            },
            buffers,
            buffered: [0; NUM_BUCKETS],
            frames: vec![Frame::EMPTY; if framed { NUM_BUCKETS } else { 0 }],
            repeats: 0,
            end: 0,
        })
    }

    #[inline]
    pub(super) fn push_framed(
        &mut self,
        bucket: usize,
        record: IdRecord,
        counters: &PassACounters,
    ) -> Result<()> {
        let mut len = self.buffered[bucket];
        let start = bucket * ALTW_REQUEST_EXTENT_BYTES;
        if len + LITERAL_BYTES > ALTW_REQUEST_EXTENT_BYTES || !self.frames[bucket].continues(record)
        {
            if len + HEADER_BYTES + LITERAL_BYTES > ALTW_REQUEST_EXTENT_BYTES {
                self.drain(bucket, counters)?;
                len = 0;
            }
            let buffer = &mut self.buffers[start..start + ALTW_REQUEST_EXTENT_BYTES];
            self.frames[bucket].finish(buffer, len);
            len = self.frames[bucket].start(buffer, len, record);
        }
        let dst = &mut self.buffers[start + len..start + len + LITERAL_BYTES];
        let bytes = self.frames[bucket].push(dst, record);
        self.buffered[bucket] = len + bytes;
        self.repeats += u64::from(bytes != LITERAL_BYTES);
        Ok(())
    }

    #[inline]
    pub(super) fn push(
        &mut self,
        bucket: usize,
        record: &[u8],
        counters: &PassACounters,
    ) -> Result<()> {
        let mut len = self.buffered[bucket];
        if len + record.len() > ALTW_REQUEST_EXTENT_BYTES {
            self.drain(bucket, counters)?;
            len = 0;
        }
        let start = bucket * ALTW_REQUEST_EXTENT_BYTES + len;
        self.buffers[start..start + record.len()].copy_from_slice(record);
        self.buffered[bucket] = len + record.len();
        Ok(())
    }

    #[cold]
    fn drain(&mut self, bucket: usize, counters: &PassACounters) -> Result<()> {
        let start = bucket * ALTW_REQUEST_EXTENT_BYTES;
        if let Some(frame) = self.frames.get_mut(bucket) {
            frame.finish(
                &mut self.buffers[start..start + self.buffered[bucket]],
                self.buffered[bucket],
            );
        }
        let buffer = &self.buffers[start..start + self.buffered[bucket]];
        let t = Stopwatch::start();
        let extent = append_extent(&mut self.file, &mut self.end, buffer)
            .map_err(|e| self.directory.error("write", bucket, self.end, e))?;
        // Publish the extent only after the entire transfer, including any
        // short writes, has succeeded.
        self.directory.buckets[bucket].push(extent);
        t.record_ns(&counters.id_shard_write_ns);
        counters.id_shard_write_calls.fetch_add(1, Relaxed);
        counters
            .id_shard_bytes_written
            .fetch_add(extent.len as u64, Relaxed);
        self.buffered[bucket] = 0;
        Ok(())
    }

    pub(super) fn finish(
        mut self,
        counters: &PassACounters,
        invocation: &Recorder,
    ) -> Result<RequestFile> {
        for bucket in 0..NUM_BUCKETS {
            invocation.check()?;
            if self.buffered[bucket] != 0 {
                self.drain(bucket, counters)?;
            }
        }
        counters
            .id_records_repeated
            .fetch_add(self.repeats, Relaxed);
        // All bytes reached the unbuffered file through checked writes.
        // Closing it releases the producer descriptor. This run-local
        // stream has no durability requirement.
        Ok(self.directory)
    }
}

fn append_extent(mut file: impl Write, end: &mut u64, bytes: &[u8]) -> Result<Extent> {
    let offset = *end;
    let len = bytes.len();
    let next = offset
        .checked_add(len as u64)
        .ok_or_else(|| Error::internal("request file offset overflow"))?;
    file.write_all(bytes)?;
    *end = next;
    Ok(Extent { offset, len })
}

/// Published after the producer has drained every bucket successfully.
/// Every non-tail extent holds at least the buffer size minus a header and record.
/// Each producer has at most one smaller tail per bucket.
pub(super) struct RequestFile {
    path: ScratchPath,
    buckets: Vec<Vec<Extent>>,
}

impl RequestFile {
    pub(super) fn open(&self) -> Result<RequestReader<'_>> {
        Ok(RequestReader {
            file: crate::scratch::open_file(&self.path)?,
            directory: self,
        })
    }

    pub(super) fn remove(self, scratch: &RunScratch) {
        scratch.remove(&self.path);
    }

    fn error(&self, action: &str, bucket: usize, offset: u64, error: impl Into<Error>) -> Error {
        error.into().context(format!(
            "failed to {action} ID requests in {} at offset {offset} for bucket {bucket}",
            self.path.display(),
        ))
    }
}

pub(super) struct RequestReader<'a> {
    file: ScratchFile,
    directory: &'a RequestFile,
}

#[derive(Default)]
pub(super) struct ReadStats {
    pub(super) reads: u64,
    pub(super) pread_ns: u64,
    pub(super) evict_ns: u64,
    pub(super) bytes: u64,
    pub(super) evictions: u64,
    pub(super) evicted_bytes: u64,
}

impl RequestReader<'_> {
    #[allow(clippy::too_many_arguments)]
    pub(super) fn visit<C: ShardCodec>(
        &self,
        bucket: usize,
        data: &mut Vec<u8>,
        codec: C,
        evict: bool,
        invocation: &Recorder,
        stats: &mut ReadStats,
        mut visit: impl FnMut(C::Record) -> Result<()>,
    ) -> Result<()> {
        for &Extent { offset, len } in &self.directory.buckets[bucket] {
            invocation.check()?;
            if data.capacity() < len {
                data.reserve_exact(ALTW_REQUEST_EXTENT_BYTES - data.len());
            }
            if len > data.len() {
                data.resize(len, 0);
            }
            let bytes = &mut data[..len];
            let t_pread = Stopwatch::start();
            self.file
                .read_exact_at(bytes, offset)
                .map_err(|e| self.directory.error("read", bucket, offset, e))?;
            stats.pread_ns += t_pread.elapsed_ns();
            stats.reads += 1;
            stats.bytes += len as u64;
            codec
                .visit_records(bytes, &mut visit)
                .map_err(|e| self.directory.error("decode", bucket, offset, e))?;
            // Some table buckets are scanned repeatedly. Advise away only
            // this range, once the bucket's final scan has consumed it.
            if evict {
                let t_evict = Stopwatch::start();
                if crate::fadvise::evict_scratch_range(&self.file, offset, len as u64, invocation) {
                    stats.evictions += 1;
                    stats.evicted_bytes += len as u64;
                }
                stats.evict_ns += t_evict.elapsed_ns();
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::commands::altw::external::{ID_WORD_SIZE, IdCodec, ShardRecord, UnframedCodec};
    use crate::host::Host;
    use crate::test_support::assert_err_kind;

    #[test]
    fn request_frames_preserve_occurrences_across_extents_and_slot_gaps() {
        use super::super::request_frame::FrameCodec;

        let temp = crate::path_guard::tests::scratch();
        let host = Host::for_tests();
        let call = host.entered();
        let scratch = RunScratch::create(temp.path(), &call).expect("scratch");
        let counters = PassACounters::new();
        let mut writer = RequestWriter::new(&scratch, 0, true).expect("writer");
        let mut expected = Vec::new();
        for (blob, slots) in [(u32::MAX, 0u32..40_000), (0, 99_999..100_001)] {
            for slot in slots.chain([200_000]) {
                let record = IdRecord {
                    local_node_id: if slot.is_multiple_of(3) { 7 } else { 6 },
                    blob_idx: blob,
                    blob_local_slot: slot,
                };
                writer.push_framed(1, record, &counters).expect("request");
                expected.push(record);
            }
        }
        let file = writer.finish(&counters, &call.invocation).expect("finish");
        assert!(file.buckets[1].len() > 1);
        let reader = file.open().expect("open");
        let mut stats = ReadStats::default();
        let mut records = Vec::new();
        reader
            .visit(
                1,
                &mut Vec::new(),
                FrameCodec,
                false,
                &call.invocation,
                &mut stats,
                |record| {
                    records.push(record);
                    Ok(())
                },
            )
            .expect("read");
        assert_eq!(records, expected);
        assert!(counters.id_records_repeated.load(Relaxed) > 39_000);
        assert_eq!(stats.bytes, counters.id_shard_bytes_written.load(Relaxed));
        assert!(stats.bytes < expected.len() as u64 * 5);
    }

    #[test]
    fn request_extents_preserve_interleaved_bucket_order_and_escaped_records() {
        let temp = crate::path_guard::tests::scratch();
        let host = Host::for_tests();
        let call = host.entered();
        let scratch = RunScratch::create(temp.path(), &call).expect("scratch");
        let counters = PassACounters::new();
        let mut writer = RequestWriter::new(&scratch, 0, false).expect("writer");
        let codec = IdCodec::new((1 << 31) - 1, 1 << 31).expect("packed codec");
        let mut word = [0; 2 * ID_WORD_SIZE];
        let len = codec.encode(7, false, 0, 0, &mut word).expect("one word");
        assert_eq!(len, ID_WORD_SIZE);
        let full = ALTW_REQUEST_EXTENT_BYTES / len;
        for _ in 0..full - 1 {
            writer.push(0, &word[..len], &counters).expect("bucket 0");
        }
        for _ in 0..=full {
            writer.push(1, &word[..len], &counters).expect("bucket 1");
        }
        let len = codec.encode(9, true, 0, 15, &mut word).expect("escape");
        assert_eq!(len, 2 * ID_WORD_SIZE);
        writer.push(0, &word[..len], &counters).expect("escape");

        let file = writer.finish(&counters, &call.invocation).expect("finish");
        let bucket = &file.buckets[0];
        assert_eq!(bucket.len(), 2);
        assert_eq!(bucket[0].offset, ALTW_REQUEST_EXTENT_BYTES as u64);
        assert_eq!(bucket[0].len, ALTW_REQUEST_EXTENT_BYTES - ID_WORD_SIZE);
        assert_eq!(bucket[1].len, 2 * ID_WORD_SIZE);
        assert_eq!(file.buckets[1][0].offset, 0);

        let reader = file.open().expect("open");
        let mut stats = ReadStats::default();
        let mut locals = Vec::new();
        reader
            .visit(
                0,
                &mut Vec::new(),
                codec,
                false,
                &call.invocation,
                &mut stats,
                |record| {
                    locals.push((record.local(), record.closure()));
                    Ok(())
                },
            )
            .expect("read");
        assert_eq!(locals.len(), full);
        assert!(
            locals[..full - 1]
                .iter()
                .all(|&record| record == (7, false))
        );
        assert_eq!(locals[full - 1], (9, true));
        assert_eq!(stats.reads, 2);
        assert_eq!(stats.evictions, 0);
    }

    #[test]
    fn request_extent_short_write_leaves_tail_uncommitted() {
        let mut bytes = [0u8; 4];
        let mut end = 24;
        assert_err_kind!(
            append_extent(&mut bytes[..], &mut end, b"incomplete"),
            crate::ErrorKind::Io(e) if e.kind() == std::io::ErrorKind::WriteZero,
        );
        assert_eq!(&bytes, b"inco");
        assert_eq!(end, 24);
    }

    #[test]
    fn request_extent_short_pread_is_reported_with_its_path_and_bucket() {
        let temp = crate::path_guard::tests::scratch();
        let host = Host::for_tests();
        let call = host.entered();
        let scratch = RunScratch::create(temp.path(), &call).expect("scratch");
        let counters = PassACounters::new();
        let mut writer = RequestWriter::new(&scratch, 0, false).expect("writer");
        writer.push(2, &[0; 16], &counters).expect("record");
        let file = writer.finish(&counters, &call.invocation).expect("finish");
        let mut short = crate::scratch::create_file(&file.path).expect("truncate");
        short.write_all(&[0; 8]).expect("short file");
        let reader = file.open().expect("open");
        let error = reader
            .visit(
                2,
                &mut Vec::new(),
                super::super::WideCodec,
                true,
                &call.invocation,
                &mut ReadStats::default(),
                |_| panic!("short extent reached the decoder"),
            )
            .expect_err("short extent");
        assert!(matches!(
            error.kind(),
            crate::ErrorKind::Io(e) if e.kind() == std::io::ErrorKind::UnexpectedEof
        ));
        let message = error.to_string();
        assert!(
            message.contains("id-W0") && message.contains("offset 0 for bucket 2"),
            "{message}"
        );
    }

    #[test]
    fn cancelled_request_writer_publishes_no_directory() {
        let temp = crate::path_guard::tests::scratch();
        let host = Host::for_tests();
        let call = host.entered();
        let scratch = RunScratch::create(temp.path(), &call).expect("scratch");
        let counters = PassACounters::new();
        let mut writer = RequestWriter::new(&scratch, 0, false).expect("writer");
        writer.push(0, &[0; 8], &counters).expect("record");
        host.invocation.cancel();
        assert_err_kind!(
            writer.finish(&counters, &call.invocation),
            crate::ErrorKind::Cancelled,
        );
        assert_eq!(counters.id_shard_write_calls.load(Relaxed), 0);
    }
}
