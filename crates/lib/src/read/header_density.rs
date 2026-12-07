//! How big a header walk's next read is: a [`HEADER_PROBE_SIZE`] probe, or a
//! [`HEADER_WINDOW_SIZE`] window over dense frames, for the walks that read
//! windows (an `O_DIRECT` `HeaderWalker` walk, the public seekable reader).
//!
//! A walk is a dependency chain: frame N+1's offset comes from frame N's
//! header, so on a cold file each probe is one device latency with nothing
//! else in flight. Over dense frames a window resolves many headers per
//! latency; over sparse ones it reads mostly payload. So a walk reads a
//! window only while the mean of the last [`HEADER_WINDOW_SAMPLE_FRAMES`]
//! sampled data frames is below [`HEADER_WINDOW_DENSE_FRAME_BYTES`], and
//! only after [`HEADER_WINDOW_STREAK`] dense reads in a row. Which frames
//! are sampled is the walk's to say.

use crate::tunables::{
    HEADER_PROBE_SIZE, HEADER_WINDOW_DENSE_FRAME_BYTES, HEADER_WINDOW_SAMPLE_FRAMES,
    HEADER_WINDOW_SIZE, HEADER_WINDOW_STREAK,
};

/// The window decision of one header walk.
#[derive(Clone, Debug, Default)]
pub(crate) struct HeaderDensity {
    /// Extents of the last [`HEADER_WINDOW_SAMPLE_FRAMES`] sampled frames, a
    /// ring indexed by `samples`.
    recent: [u64; HEADER_WINDOW_SAMPLE_FRAMES],
    /// Frames sampled since the walk started or last moved.
    samples: u64,
    /// Consecutive dense reads.
    streak: u32,
}

impl HeaderDensity {
    /// A completed data frame of `len` bytes (prefix, header and payload).
    pub(crate) fn sample(&mut self, len: u64) {
        // The slot is below the ring length, a usize.
        #[allow(clippy::cast_possible_truncation)]
        let slot = (self.samples % HEADER_WINDOW_SAMPLE_FRAMES as u64) as usize;
        self.recent[slot] = len;
        self.samples += 1;
    }

    /// Whether the sampled frames are dense: false before any was sampled.
    pub(crate) fn dense(&self) -> bool {
        let n = self.samples.min(HEADER_WINDOW_SAMPLE_FRAMES as u64);
        if n == 0 {
            return false;
        }
        // n is at most the ring length, a usize.
        #[allow(clippy::cast_possible_truncation)]
        let total: u64 = self.recent[..n as usize].iter().sum();
        total / n < HEADER_WINDOW_DENSE_FRAME_BYTES
    }

    /// The size of the next read, of `remaining` bytes left in the walk's
    /// extent, and whether it is a window: a dense read extends the streak,
    /// and the one that completes it and every dense read after it read a
    /// window; a sparse read ends the streak.
    pub(crate) fn next_read(&mut self, remaining: usize) -> (usize, bool) {
        if self.dense() {
            self.streak = self.streak.saturating_add(1);
            if self.streak >= HEADER_WINDOW_STREAK {
                return (remaining.min(HEADER_WINDOW_SIZE), true);
            }
        } else {
            self.streak = 0;
        }
        (remaining.min(HEADER_PROBE_SIZE), false)
    }

    /// Whether the ring is full and its mean sparse: the walk has crossed
    /// enough large frames to call its region sparse.
    pub(crate) fn settled_sparse(&self) -> bool {
        self.samples >= HEADER_WINDOW_SAMPLE_FRAMES as u64 && !self.dense()
    }

    /// Forget every sample and the streak: the walk moved.
    pub(crate) fn reset(&mut self) {
        *self = Self::default();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const DENSE: u64 = HEADER_WINDOW_DENSE_FRAME_BYTES / 2;
    const SPARSE: u64 = HEADER_WINDOW_DENSE_FRAME_BYTES * 8;
    const LEFT: usize = 3 * HEADER_WINDOW_SIZE;

    fn reads(density: &mut HeaderDensity, n: usize) -> Vec<usize> {
        (0..n).map(|_| density.next_read(LEFT).0).collect()
    }

    /// The streak's last dense read is the first window, and every read
    /// after it is one while the frames stay dense.
    #[test]
    fn the_streak_opens_windows() {
        let mut density = HeaderDensity::default();
        density.sample(DENSE);
        let streak = HEADER_WINDOW_STREAK as usize;
        let mut want = vec![HEADER_PROBE_SIZE; streak - 1];
        want.extend([HEADER_WINDOW_SIZE; 2]);
        assert_eq!(reads(&mut density, streak + 1), want);
    }

    /// The ring's mean decides, so a sparse region closes windows within the
    /// ring's length.
    #[test]
    fn the_mean_decides() {
        let mut density = HeaderDensity::default();
        assert_eq!(reads(&mut density, 2), vec![HEADER_PROBE_SIZE; 2]);
        density.sample(DENSE);
        let streak = HEADER_WINDOW_STREAK as usize;
        assert_eq!(reads(&mut density, streak)[streak - 1], HEADER_WINDOW_SIZE);
        for _ in 0..HEADER_WINDOW_SAMPLE_FRAMES {
            density.sample(SPARSE);
        }
        assert_eq!(reads(&mut density, 2), vec![HEADER_PROBE_SIZE; 2]);
    }

    /// A reset forgets the streak: with windows open, a reset and one dense
    /// sample (no read between them, which would end a stale streak by
    /// itself) take the whole streak again before the first window.
    #[test]
    fn a_reset_forgets_the_streak() {
        let mut density = HeaderDensity::default();
        density.sample(DENSE);
        let streak = HEADER_WINDOW_STREAK as usize;
        assert_eq!(reads(&mut density, streak)[streak - 1], HEADER_WINDOW_SIZE);
        density.reset();
        density.sample(DENSE);
        let mut want = vec![HEADER_PROBE_SIZE; streak - 1];
        want.extend([HEADER_WINDOW_SIZE; 2]);
        assert_eq!(reads(&mut density, streak + 1), want);
    }

    /// A reset forgets the samples: after seven dense samples, one frame at
    /// twice the threshold after a reset is the whole evidence and reads as
    /// sparse, where the eight together average 0.6875 of it and would open
    /// windows. No sample is added while the reads are judged.
    #[test]
    fn a_reset_forgets_the_samples() {
        let mut density = HeaderDensity::default();
        for _ in 0..HEADER_WINDOW_SAMPLE_FRAMES - 1 {
            density.sample(DENSE);
        }
        density.reset();
        density.sample(HEADER_WINDOW_DENSE_FRAME_BYTES * 2);
        let streak = HEADER_WINDOW_STREAK as usize;
        assert_eq!(
            reads(&mut density, streak + 1),
            vec![HEADER_PROBE_SIZE; streak + 1]
        );
    }

    /// A window never reaches past what is left.
    #[test]
    fn a_window_is_clipped_to_what_is_left() {
        let mut density = HeaderDensity::default();
        density.sample(DENSE);
        let streak = HEADER_WINDOW_STREAK as usize;
        let last = (0..streak).map(|_| density.next_read(1000)).last();
        assert_eq!(last, Some((1000, true)));
    }
}
