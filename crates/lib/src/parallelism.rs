//! How many worker threads an operation may use.

use std::num::NonZeroUsize;

/// How many worker threads a command may run its worker pools with.
///
/// The one shape every command with a `-j/--jobs` knob takes. `Auto` is not
/// one rule: each command sizes itself as it always has (a reserve of cores
/// for its scanner, drain or writer threads, a minimum, a fallback when the
/// host cannot say how many cores it has), and that sizing lives with the
/// command. `Fixed(1)` runs a command's sequential path where it has one;
/// `Fixed(n)` caps its worker pools at `n` threads. For `merge_changes`,
/// `simplify_changes` and `filter_changes`, whose workers are jobs on
/// [`Host::executor`](crate::host::Host::executor) at every setting, `Fixed(n)` caps how many of those jobs
/// run at once (and, for the first two, their reader threads at `n`); `Auto`
/// leaves the jobs to the executor's width.
///
/// pbfhogg makes no pool of more than 1024 threads, whatever `n` is, and runs no
/// more of those jobs at once.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum Parallelism {
    /// The command sizes its own pools from the host.
    #[default]
    Auto,
    /// At most this many worker threads.
    Fixed(NonZeroUsize),
}

impl Parallelism {
    /// A number of threads as people give it: [`Fixed`](Self::Fixed) at `jobs`,
    /// or [`Auto`](Self::Auto) for 0.
    #[must_use]
    pub const fn from_jobs(jobs: usize) -> Self {
        match NonZeroUsize::new(jobs) {
            Some(n) => Self::Fixed(n),
            None => Self::Auto,
        }
    }

    /// The explicit cap, if one was asked for.
    #[must_use]
    pub const fn fixed(self) -> Option<usize> {
        match self {
            Self::Auto => None,
            Self::Fixed(n) => Some(n.get()),
        }
    }

    /// [`Self::fixed`] as a number of threads to start: at most
    /// [`MAX_WORKER_THREADS`](crate::tunables::MAX_WORKER_THREADS). What sizes
    /// a pool takes this one.
    pub(crate) fn fixed_threads(self) -> Option<usize> {
        self.fixed()
            .map(|n| n.min(crate::tunables::MAX_WORKER_THREADS))
    }

    /// The cap, or `auto()` - the command's own sizing - when none was asked
    /// for; under the same ceiling either way.
    pub(crate) fn resolve(self, auto: impl FnOnce() -> usize) -> usize {
        self.fixed()
            .unwrap_or_else(auto)
            .min(crate::tunables::MAX_WORKER_THREADS)
    }
}
