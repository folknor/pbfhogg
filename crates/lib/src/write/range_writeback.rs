//! In-run writeback of complete ranges of staged buffered output.

use std::fs::File;
use std::panic::AssertUnwindSafe;
use std::sync::atomic::Ordering;
use std::sync::mpsc::{Receiver, SyncSender, TrySendError, sync_channel};

use crate::error::{Error, Result};
use crate::host::Recorder;
use crate::threads::{Handle, Scope};
use crate::tunables::WRITEBACK_RANGE_BYTES;

use super::Finish;
use super::metrics::WriterMetrics;
use super::pool_failure::FirstFailure;

pub(super) fn enabled(finish: Finish) -> bool {
    cfg!(all(target_os = "linux", target_pointer_width = "64")) && finish == Finish::Deferred
}

pub(super) struct RangeWriteback<'a> {
    tx: SyncSender<u64>,
    failure: &'a FirstFailure,
    metrics: &'a WriterMetrics,
    next_probe: u64,
    submitted: u64,
}

impl<'a> RangeWriteback<'a> {
    pub(super) fn spawn<'w, 'scope, 'env>(
        scope: &'w Scope<'w, 'scope, 'env>,
        file: &'a File,
        failure: &'a FirstFailure,
        cancel: &'a Recorder,
    ) -> Result<(Self, Handle<'w, 'scope, 'env, ()>)>
    where
        'a: 'scope,
    {
        // One pending range and one syscall in progress. A busy helper must
        // never hold up the writer.
        let (tx, rx) = sync_channel(1);
        let handle = scope
            .spawn(move || writeback_worker(rx, file, failure, cancel))
            .map_err(|e| Error::from(e).context("spawn staged output writeback helper"))?;
        Ok((Self::new(tx, failure, &cancel.metrics().writer), handle))
    }

    pub(super) fn new(
        tx: SyncSender<u64>,
        failure: &'a FirstFailure,
        metrics: &'a WriterMetrics,
    ) -> Self {
        Self {
            tx,
            failure,
            metrics,
            next_probe: WRITEBACK_RANGE_BYTES,
            submitted: 0,
        }
    }

    /// At each output checkpoint, ask the backend whether the next full
    /// range is in the contiguous prefix accepted by the kernel. A full
    /// queue leaves that range for the next checkpoint. Return false if
    /// the helper exited because the syscall was refused or we cancelled.
    pub(super) fn advance(
        &mut self,
        offset: u64,
        is_complete: impl FnOnce(u64) -> bool,
    ) -> Result<bool> {
        if offset < self.next_probe {
            return Ok(true);
        }
        self.next_probe = (offset / WRITEBACK_RANGE_BYTES + 1) * WRITEBACK_RANGE_BYTES;
        let end = self.submitted + WRITEBACK_RANGE_BYTES;
        if !is_complete(end) {
            return Ok(true);
        }
        match self.tx.try_send(self.submitted) {
            Ok(()) => {
                self.submitted = end;
                Ok(true)
            }
            Err(TrySendError::Full(_)) => {
                self.metrics
                    .writeback_queue_full
                    .fetch_add(1, Ordering::Relaxed);
                Ok(true)
            }
            Err(TrySendError::Disconnected(_)) => match self.failure.restate() {
                Some(error) => Err(error.into()),
                None => Ok(false),
            },
        }
    }
}

fn writeback_worker(
    rx: Receiver<u64>,
    file: &File,
    failure: &FirstFailure,
    cancel: &crate::host::Recorder,
) {
    let result = std::panic::catch_unwind(AssertUnwindSafe(|| {
        let metrics = &cancel.metrics().writer;
        while let Ok(start) = rx.recv() {
            if failure.stopped() || cancel.is_cancelled() {
                break;
            }
            let started = crate::counters::Stopwatch::start();
            let result = start_range_writeback(file, start);
            started.record_ns(&metrics.writeback_submit_ns);
            metrics
                .writeback_submit_calls
                .fetch_add(1, Ordering::Relaxed);
            match result {
                Ok(()) => {
                    metrics
                        .writeback_submit_bytes
                        .fetch_add(WRITEBACK_RANGE_BYTES, Ordering::Relaxed);
                }
                Err(e) if e.kind() == std::io::ErrorKind::Interrupted => {}
                Err(e)
                    if matches!(
                        e.raw_os_error(),
                        Some(libc::EINVAL | libc::ENOSYS | libc::EOPNOTSUPP | libc::EPERM)
                    ) =>
                {
                    break;
                }
                Err(e) => {
                    failure.record(Error::from(e).context("start staged output writeback"));
                    break;
                }
            }
        }
    }));
    if let Err(payload) = result {
        failure.record_panic("staged output writeback", payload);
    }
    drop(rx);
}

#[cfg(all(target_os = "linux", target_pointer_width = "64"))]
fn start_range_writeback(file: &File, start: u64) -> std::io::Result<()> {
    use std::os::fd::AsRawFd as _;
    let start = i64::try_from(start).map_err(|_| std::io::ErrorKind::InvalidInput)?;
    #[allow(clippy::cast_possible_wrap)]
    let len = WRITEBACK_RANGE_BYTES as i64;
    // SAFETY: the borrowed file keeps its fd live. The range is in the
    // completed prefix, with a positive fixed length. WRITE starts data
    // writeback without requesting a wait or a metadata sync.
    if unsafe { libc::sync_file_range(file.as_raw_fd(), start, len, libc::SYNC_FILE_RANGE_WRITE) }
        == 0
    {
        Ok(())
    } else {
        Err(std::io::Error::last_os_error())
    }
}

#[cfg(not(all(target_os = "linux", target_pointer_width = "64")))]
fn start_range_writeback(_file: &File, _start: u64) -> std::io::Result<()> {
    Err(std::io::ErrorKind::Unsupported.into())
}
