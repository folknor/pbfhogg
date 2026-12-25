//! Exclusive owners for pass 0 references outside the atomic reservation.

use std::collections::VecDeque;
use std::mem::{size_of, take};
use std::sync::atomic::Ordering::Relaxed;
use std::sync::{Condvar, Mutex, PoisonError};

use crate::counters::{Stopwatch, record_max};
use crate::host::Entered;
use crate::idset::IdSet;
use crate::tunables::{
    ALTW_PASS0_SPILL_BATCH_REFS, ALTW_PASS0_SPILL_OWNERS, ALTW_PASS0_SPILL_QUEUE_DEPTH,
};
use crate::{Error, Result};

type Sets = (IdSet, Option<IdSet>);

crate::counters::counter_set! {
    struct Metrics {
        queue_bytes,
        queue_peak_bytes => "altw_pass0_spill_queue_peak_bytes",
        queue_send_wait_ns => "altw_pass0_spill_queue_send_wait_ns",
        owner_insert_ns => "altw_pass0_spill_owner_insert_ms" / 1_000_000,
    }
}

#[derive(Default)]
struct Queue {
    state: Mutex<QueueState>,
    has_items: Condvar,
    has_room: Condvar,
}

#[derive(Default)]
struct QueueState {
    batches: VecDeque<Vec<i64>>,
    closed: bool,
}

impl Queue {
    fn push(&self, batch: Vec<i64>, metrics: &Metrics) -> Result<()> {
        let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        let full =
            |s: &mut QueueState| !s.closed && s.batches.len() == ALTW_PASS0_SPILL_QUEUE_DEPTH;
        if full(&mut state) {
            let wait = Stopwatch::start();
            state = self
                .has_room
                .wait_while(state, full)
                .unwrap_or_else(PoisonError::into_inner);
            metrics
                .queue_send_wait_ns
                .fetch_add(wait.elapsed_ns(), Relaxed);
        }
        if state.closed {
            return Err(Error::internal("sparse ALTW spill owner stopped receiving"));
        }
        let bytes = batch_bytes(&batch);
        state.batches.push_back(batch);
        let queued = metrics.queue_bytes.fetch_add(bytes, Relaxed) + bytes;
        record_max(&metrics.queue_peak_bytes, queued);
        drop(state);
        self.has_items.notify_one();
        Ok(())
    }

    fn pop(&self, metrics: &Metrics) -> Option<Vec<i64>> {
        let state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        let mut state = self
            .has_items
            .wait_while(state, |s| !s.closed && s.batches.is_empty())
            .unwrap_or_else(PoisonError::into_inner);
        let batch = state.batches.pop_front()?;
        metrics.queue_bytes.fetch_sub(batch_bytes(&batch), Relaxed);
        drop(state);
        self.has_room.notify_one();
        Some(batch)
    }

    fn close(&self) {
        self.state
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .closed = true;
        self.has_items.notify_all();
        self.has_room.notify_all();
    }
}

fn batch_bytes(batch: &Vec<i64>) -> u64 {
    (batch.capacity() * size_of::<i64>()) as u64
}

// Close the producer side before the scope joins, including on a scan or
// spawn refusal. An unwinding owner also closes its queue to wake senders.
struct CloseQueues<'a>(&'a [Queue]);

impl Drop for CloseQueues<'_> {
    fn drop(&mut self) {
        for queue in self.0 {
            queue.close();
        }
    }
}

pub(super) struct Owners {
    queues: Vec<Queue>,
    metrics: Metrics,
}

impl Owners {
    pub(super) fn collect(
        inject_prepass: bool,
        host: &Entered<'_>,
        scan: impl FnOnce(&Self) -> Result<()>,
    ) -> Result<Vec<Sets>> {
        let cores = crate::host::sized_workers(&*host.resources, 0, 1, 1);
        let count = cores.clamp(1, ALTW_PASS0_SPILL_OWNERS).next_power_of_two();
        let owners = Self {
            queues: (0..count).map(|_| Queue::default()).collect(),
            metrics: Metrics::new(),
        };
        let sets = crate::threads::scope(&host.invocation, |scope| {
            let close = CloseQueues(&owners.queues);
            let mut workers = Vec::with_capacity(count);
            for queue in &owners.queues {
                let metrics = &owners.metrics;
                let worker = scope
                    .spawn(move || run_owner(queue, metrics, inject_prepass, host))
                    .map_err(|e| Error::from(e).context("spawn sparse ALTW spill owner"))?;
                workers.push(worker);
            }
            scan(&owners)?;
            drop(close);
            let sets = workers
                .into_iter()
                .map(|worker| {
                    worker
                        .join()
                        .unwrap_or_else(|panic| std::panic::resume_unwind(panic))
                })
                .collect();
            host.invocation.check()?;
            Ok(sets)
        });
        owners.metrics.emit_all(&host.invocation);
        sets
    }

    pub(super) fn route(&self, refs: &[i64], batches: &mut Vec<Vec<i64>>) -> Result<()> {
        if refs.is_empty() {
            return Ok(());
        }
        batches.resize_with(self.queues.len(), Vec::new);
        for &id in refs {
            let chunk = IdSet::signed_chunk(id).cast_unsigned();
            // Mix higher chunk bits before masking, so a stride in IDs
            // does not send all work to the same owner.
            let hash = chunk.wrapping_mul(0x9e37_79b9_7f4a_7c15) >> 32;
            let owner = (hash as usize) & (self.queues.len() - 1);
            let batch = &mut batches[owner];
            batch.push(id);
            if batch.len() == ALTW_PASS0_SPILL_BATCH_REFS {
                self.queues[owner].push(take(batch), &self.metrics)?;
            }
        }
        for (batch, queue) in batches.iter_mut().zip(&self.queues) {
            if !batch.is_empty() {
                queue.push(take(batch), &self.metrics)?;
            }
        }
        Ok(())
    }
}

fn run_owner(queue: &Queue, metrics: &Metrics, inject_prepass: bool, host: &Entered<'_>) -> Sets {
    let _close = CloseQueues(std::slice::from_ref(queue));
    let mut referenced = IdSet::new();
    let mut shared = inject_prepass.then(IdSet::new);
    while let Some(batch) = queue.pop(metrics) {
        if host.invocation.is_cancelled() {
            continue;
        }
        let insert = Stopwatch::start();
        // Keep the dense promotion. Lazy pages saved 74% of set capacity
        // on scattered signed IDs, but increased the serial insertion time
        // from 98-100 ms to 159-167 ms (see the ALTW performance record).
        match &mut shared {
            Some(shared) => {
                for id in batch {
                    if !referenced.insert_if_new(id) {
                        shared.insert(id);
                    }
                }
            }
            None => {
                for id in batch {
                    referenced.insert(id);
                }
            }
        }
        metrics
            .owner_insert_ns
            .fetch_add(insert.elapsed_ns(), Relaxed);
    }
    (referenced, shared)
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::Owners;
    use crate::{host::Host, idset::IdSet};

    #[test]
    fn spill_owners_merge_signed_extremes_and_repeats_across_producers() {
        let host = Host::for_tests();
        let host = host.enter().unwrap();
        let results = Owners::collect(true, &host, |owners| {
            crate::threads::scope(&host.invocation, |scope| {
                let first =
                    scope.spawn(|| owners.route(&[i64::MIN, -1, 0, i64::MAX], &mut Vec::new()))?;
                let second =
                    scope.spawn(|| owners.route(&[i64::MAX, i64::MIN, 1], &mut Vec::new()))?;
                first.join().unwrap()?;
                second.join().unwrap()
            })
        })
        .unwrap();
        let mut referenced = IdSet::new();
        let mut shared = IdSet::new();
        for (refs, repeats) in results {
            referenced.merge(refs);
            shared.merge(repeats.unwrap());
        }
        assert_eq!(
            shared.iter_numeric_from(i64::MIN).collect::<Vec<_>>(),
            [i64::MIN, i64::MAX]
        );
        let ranked = referenced.into_ranked();
        for (rank, id) in [i64::MIN, -1, 0, 1, i64::MAX].into_iter().enumerate() {
            assert_eq!(ranked.numeric_rank_if_set(id), Some(rank as u64));
        }
        assert_eq!(ranked.total_count(), 5);
    }
}
