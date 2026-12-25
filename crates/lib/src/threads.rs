//! Scoped `std` worker threads, every one joined before its scope returns.
//!
//! `std::thread::scope` waits for each thread's main function only: a thread
//! still running its thread-local destructors counts as finished, so a call
//! built on it can return while its threads still hold whatever their
//! thread-locals hold. `JoinHandle::join` waits for the whole thread,
//! destructors included. [`scope`] is `std::thread::scope` with every thread
//! registered at spawn and explicitly joined, in spawn order, before it
//! returns: on success, error and unwind alike. Every library worker set that
//! runs inside a call goes through here; `clippy.toml` disallows the raw
//! `std` spawns outside this module, [`JoinedPool`](crate::joined_pool) (the
//! library's rayon pools, joined the same way) and the session threads that
//! keep and join their own `JoinHandle`.
//!
//! Only the thread that opened a scope can spawn into it, and a [`Handle`]
//! cannot leave that thread or the scope's body (neither is `Send`), so once
//! the body has returned nothing can add a thread or still hold a handle:
//! the join pass sees every thread. A thread that wants workers of its own
//! opens its own scope. Guards that must act before the join (a ledger stop,
//! a channel drop) are dropped by the body, as with `std`'s scope.
//!
//! Panics: [`Handle::join`] returns a thread's panic to its caller. A thread
//! nobody joined that panicked has its payload re-raised once every thread
//! has been joined (the first such payload; the others are disposed of by
//! `error::discard_panic`, which forgets any payload but a plain message, as
//! its destructor could panic again). If the body itself panicked, its panic
//! is the one that continues and every child payload is disposed of the same
//! way.
//! Neither a join nor the disposal of a result runs under the registry
//! borrow.

use std::cell::RefCell;
use std::marker::PhantomData;
use std::sync::{Arc, Mutex, PoisonError};
use std::thread::ScopedJoinHandle;

/// A scope's spawning side, lent to its body. Not `Send` and not `Sync`.
pub(crate) struct Scope<'w, 'scope, 'env: 'scope> {
    inner: &'scope std::thread::Scope<'scope, 'env>,
    /// Every thread spawned, in spawn order; `None` once joined.
    registry: RefCell<Vec<Option<ScopedJoinHandle<'scope, ()>>>>,
    /// The invocation the scope's threads run for; hook builds consult its
    /// fault plan before every spawn.
    #[cfg(pbfhogg_test_hooks)]
    invocation: &'env crate::host::Invocation,
    _owner: PhantomData<(&'w (), *const ())>,
}

/// A thread spawned into a [`Scope`]. Dropping it unjoined leaves the thread
/// to the scope's join pass. The unclaimed result is dropped on whichever
/// thread last releases the shared result slot.
pub(crate) struct Handle<'w, 'scope, 'env: 'scope, T> {
    scope: &'w Scope<'w, 'scope, 'env>,
    index: usize,
    slot: Arc<Mutex<Option<T>>>,
    thread: std::thread::Thread,
}

impl<'w, 'scope, 'env> Scope<'w, 'scope, 'env> {
    /// Spawn an unnamed thread, returning the OS refusal. There is no
    /// panicking form: a refused spawn is the caller's failure to return, and
    /// before it returns the caller releases every wait a thread it already
    /// started could be parked on for a peer that will now never exist.
    pub(crate) fn spawn<T, F>(&'w self, f: F) -> std::io::Result<Handle<'w, 'scope, 'env, T>>
    where
        F: FnOnce() -> T + Send + 'scope,
        T: Send + 'scope,
    {
        self.spawn_with(std::thread::Builder::new(), f)
    }

    /// Spawn a thread named `name`, returning the OS refusal.
    pub(crate) fn spawn_named<T, F>(
        &'w self,
        name: String,
        f: F,
    ) -> std::io::Result<Handle<'w, 'scope, 'env, T>>
    where
        F: FnOnce() -> T + Send + 'scope,
        T: Send + 'scope,
    {
        self.spawn_with(std::thread::Builder::new().name(name), f)
    }

    /// Spawn a thread the caller can do without: its refusal is ignored by
    /// the caller, so the required-spawn refusal sweep
    /// (`FaultPlan::scoped_spawn_refuse_at`) does not count it; its own
    /// refusal is `FaultPlan::optional_spawn_refuse_at`. Registered and
    /// joined like any other.
    pub(crate) fn spawn_optional<T, F>(
        &'w self,
        f: F,
    ) -> std::io::Result<Handle<'w, 'scope, 'env, T>>
    where
        F: FnOnce() -> T + Send + 'scope,
        T: Send + 'scope,
    {
        #[cfg(pbfhogg_test_hooks)]
        self.invocation.faults().on_optional_spawn()?;
        self.spawn_registered(std::thread::Builder::new(), f)
    }

    /// [`Self::spawn_optional`] for a read adviser
    /// (`read::body_advice`): optional the same way, counted and refused
    /// as its own category (`FaultPlan::adviser_spawn_refuse_at`), so it
    /// takes no ordinal from the other optional threads a run starts, whose
    /// order beside it is not fixed.
    pub(crate) fn spawn_adviser<T, F>(
        &'w self,
        f: F,
    ) -> std::io::Result<Handle<'w, 'scope, 'env, T>>
    where
        F: FnOnce() -> T + Send + 'scope,
        T: Send + 'scope,
    {
        #[cfg(pbfhogg_test_hooks)]
        self.invocation.faults().on_adviser_spawn()?;
        self.spawn_registered(std::thread::Builder::new(), f)
    }

    fn spawn_with<T, F>(
        &'w self,
        builder: std::thread::Builder,
        f: F,
    ) -> std::io::Result<Handle<'w, 'scope, 'env, T>>
    where
        F: FnOnce() -> T + Send + 'scope,
        T: Send + 'scope,
    {
        #[cfg(pbfhogg_test_hooks)]
        self.invocation.faults().on_scoped_spawn()?;
        self.spawn_registered(builder, f)
    }

    fn spawn_registered<T, F>(
        &'w self,
        builder: std::thread::Builder,
        f: F,
    ) -> std::io::Result<Handle<'w, 'scope, 'env, T>>
    where
        F: FnOnce() -> T + Send + 'scope,
        T: Send + 'scope,
    {
        let slot = Arc::new(Mutex::new(None));
        let theirs = Arc::clone(&slot);
        let (index, thread) = self.start(
            builder,
            Box::new(move || {
                let value = f();
                *theirs.lock().unwrap_or_else(PoisonError::into_inner) = Some(value);
            }),
        )?;
        Ok(Handle {
            scope: self,
            index,
            slot,
            thread,
        })
    }

    // Erase the task once per worker so std's spawn and our registry
    // are compiled once, independent of the worker closure and result.
    fn start(
        &self,
        builder: std::thread::Builder,
        task: Box<dyn FnOnce() + Send + 'scope>,
    ) -> std::io::Result<(usize, std::thread::Thread)> {
        #[allow(
            clippy::disallowed_methods,
            reason = "the one sanctioned scoped spawn: the handle is registered and joined"
        )]
        let native = builder.spawn_scoped(self.inner, task)?;
        let thread = native.thread().clone();
        let mut registry = self.registry.borrow_mut();
        let index = registry.len();
        registry.push(Some(native));
        drop(registry);
        Ok((index, thread))
    }

    /// Where the next spawn registers, for [`Self::join_from`].
    pub(crate) fn mark(&self) -> usize {
        self.registry.borrow().len()
    }

    /// Join every thread spawned since `mark` and not yet joined, in spawn
    /// order, all of them before returning, then continue the first panic
    /// among them on this thread (later ones go to `error::discard_panic`):
    /// for a group of threads that must be gone before the body goes on,
    /// in a scope that lives longer than the group. Never call it from
    /// `Drop`: it can panic.
    pub(crate) fn join_from(&self, mark: usize) {
        if let Some(payload) = self.join_since(mark) {
            std::panic::resume_unwind(payload);
        }
    }

    /// Threads spawned and not yet joined, for a test to see that a group
    /// was joined early.
    #[cfg(pbfhogg_test_hooks)]
    pub(crate) fn unjoined(&self) -> usize {
        self.registry.borrow().iter().flatten().count()
    }

    /// Join every thread not yet joined, in spawn order. Returns the first
    /// panic payload; later ones go to `error::discard_panic`.
    fn join_all(&self) -> Option<Box<dyn std::any::Any + Send>> {
        self.join_since(0)
    }

    /// [`Self::join_all`] from the thread registered at `start`.
    fn join_since(&self, start: usize) -> Option<Box<dyn std::any::Any + Send>> {
        let mut first = None;
        let mut index = start;
        loop {
            let native = {
                let mut registry = self.registry.borrow_mut();
                let Some(entry) = registry.get_mut(index) else {
                    break;
                };
                entry.take()
            };
            index += 1;
            if let Some(native) = native
                && let Err(payload) = native.join()
            {
                if first.is_none() {
                    first = Some(payload);
                } else {
                    crate::error::discard_panic(payload);
                }
            }
        }
        first
    }
}

impl<T> Handle<'_, '_, '_, T> {
    /// Wait for the thread to exit, thread-local destructors included, and
    /// return its result, or its panic payload.
    pub(crate) fn join(self) -> std::thread::Result<T> {
        let native = self.scope.registry.borrow_mut()[self.index].take();
        if let Some(native) = native {
            native.join()?;
        }
        let value = self
            .slot
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .take();
        value.ok_or_else(|| Box::new("scoped thread produced no result") as _)
    }

    /// The thread's `std` handle.
    pub(crate) fn thread(&self) -> &std::thread::Thread {
        &self.thread
    }
}

/// `std::thread::scope`, with every spawned thread joined before it returns.
/// `invocation` is the run the threads work for (hook builds refuse the
/// spawn its fault plan names).
pub(crate) fn scope<'env, F, T>(invocation: &'env crate::host::Invocation, body: F) -> T
where
    F: for<'w, 'scope> FnOnce(&'w Scope<'w, 'scope, 'env>) -> T,
{
    let mut body = Some(body);
    let mut result = None;
    with_scope(invocation, &mut |scope| {
        let run = body
            .take()
            .unwrap_or_else(|| unreachable!("scope body called twice"));
        result = Some(run(scope));
    });
    result.unwrap_or_else(|| unreachable!("scope body did not return"))
}

// Borrow the callback on the opening thread. The join and panic paths
// then have one implementation for all closure and return types.
fn with_scope<'env>(
    invocation: &'env crate::host::Invocation,
    body: &mut dyn for<'w, 'scope> FnMut(&'w Scope<'w, 'scope, 'env>),
) {
    #[cfg(not(pbfhogg_test_hooks))]
    let _ = invocation;
    #[allow(
        clippy::disallowed_methods,
        reason = "the one sanctioned std scope: every thread in it is joined"
    )]
    std::thread::scope(|inner| {
        let scope = Scope {
            inner,
            registry: RefCell::new(Vec::new()),
            #[cfg(pbfhogg_test_hooks)]
            invocation,
            _owner: PhantomData,
        };
        let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| body(&scope)));
        let child_panic = scope.join_all();
        match result {
            Ok(()) => {
                if let Some(payload) = child_panic {
                    std::panic::resume_unwind(payload);
                }
            }
            Err(payload) => {
                if let Some(child) = child_panic {
                    crate::error::discard_panic(child);
                }
                std::panic::resume_unwind(payload)
            }
        }
    });
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;
    use std::cell::RefCell as Cell;
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering::SeqCst};

    /// Set when the scope body has returned or unwound: a thread that waits
    /// for it is provably still running when the scope reaches its join.
    #[derive(Default)]
    struct BodyEnded {
        ended: AtomicBool,
        bell: pbfhogg_test_scratch::Bell,
    }

    impl BodyEnded {
        /// Wait (bounded) until the body has ended.
        fn wait(&self) {
            let deadline = std::time::Instant::now() + crate::test_support::OBSERVE_BOUND;
            assert!(
                self.bell.wait(deadline, || self.ended.load(SeqCst)),
                "the scope body never ended"
            );
        }
    }

    /// Marks the body ended when dropped, on a return or an unwind alike.
    struct EndBody<'a>(&'a BodyEnded);

    impl Drop for EndBody<'_> {
        fn drop(&mut self) {
            self.0.ended.store(true, SeqCst);
            self.0.bell.ring();
        }
    }

    /// Parks in its destructor until the scope body has ended (when given
    /// one to wait for), then records that it finished.
    struct SlowTeardown {
        finished: Arc<AtomicUsize>,
        body: Option<Arc<BodyEnded>>,
    }

    impl Drop for SlowTeardown {
        fn drop(&mut self) {
            if let Some(body) = &self.body {
                body.wait();
            }
            self.finished.fetch_add(1, SeqCst);
        }
    }

    thread_local! {
        /// What a worker leaves for its thread-local destructors.
        static HELD: Cell<Option<SlowTeardown>> = const { Cell::new(None) };
    }

    /// The scope does not return until every thread's thread-local
    /// destructors have run, joined or not, borrowed results included. The
    /// unjoined threads' destructors wait for the body to end, so they are
    /// still running when the scope reaches its join; the joined one needs
    /// no wait, since the body itself joins it.
    #[test]
    fn scope_waits_for_thread_local_destructors() {
        let inv = crate::host::Invocation::new();
        let finished = Arc::new(AtomicUsize::new(0));
        let body = Arc::new(BodyEnded::default());
        let borrowed = [1, 2, 3];
        let total = scope(&inv, |s| {
            let _end = EndBody(&body);
            let mine = Arc::clone(&finished);
            let joined = s
                .spawn(move || {
                    HELD.with(|h| {
                        *h.borrow_mut() = Some(SlowTeardown {
                            finished: mine,
                            body: None,
                        });
                    });
                    borrowed.iter().sum::<i32>()
                })
                .unwrap();
            for _ in 0..3 {
                let (mine, body) = (Arc::clone(&finished), Arc::clone(&body));
                drop(
                    s.spawn(move || {
                        HELD.with(|h| {
                            *h.borrow_mut() = Some(SlowTeardown {
                                finished: mine,
                                body: Some(body),
                            });
                        });
                    })
                    .unwrap(),
                );
            }
            joined.join().unwrap()
        });
        assert_eq!(total, 6);
        assert_eq!(finished.load(SeqCst), 4);
    }

    /// A joined panic is the joiner's; an unjoined one is re-raised after
    /// every thread has exited.
    #[test]
    fn panics_follow_join_ownership() {
        let inv = crate::host::Invocation::new();
        let caught = scope(&inv, |s| {
            s.spawn(|| panic!("joined"))
                .unwrap()
                .join()
                .err()
                .map(|payload| crate::test_support::panic_text(&*payload))
        });
        assert_eq!(caught, Some(Some("joined".to_owned())));

        let late = AtomicBool::new(false);
        let body = BodyEnded::default();
        let unwound = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            scope(&inv, |s| {
                let _end = EndBody(&body);
                drop(s.spawn(|| panic!("unjoined")).unwrap());
                drop(
                    s.spawn(|| {
                        body.wait();
                        late.store(true, SeqCst);
                    })
                    .unwrap(),
                );
            });
        }));
        let payload = unwound.expect_err("the unjoined panic is re-raised");
        assert_eq!(
            crate::test_support::panic_text(&*payload).as_deref(),
            Some("unjoined")
        );
        assert!(
            late.load(SeqCst),
            "re-raised only after every thread exited"
        );
    }

    /// A panicking body keeps its own payload and still joins every thread.
    #[test]
    fn a_panicking_body_joins_and_keeps_its_panic() {
        let inv = crate::host::Invocation::new();
        let late = AtomicBool::new(false);
        let body = BodyEnded::default();
        let payload = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            scope(&inv, |s| {
                let _end = EndBody(&body);
                drop(s.spawn(|| panic!("child")).unwrap());
                drop(
                    s.spawn(|| {
                        body.wait();
                        late.store(true, SeqCst);
                    })
                    .unwrap(),
                );
                panic!("body");
            })
        }))
        .unwrap_err();
        assert_eq!(payload.downcast_ref::<&str>(), Some(&"body"));
        assert!(late.load(SeqCst));
    }

    /// A body's result that records, each time one is dropped, how many
    /// workers had finished their thread-local destructors by then.
    struct Returned<'a> {
        torn_down: &'a AtomicUsize,
        drops: &'a Mutex<Vec<usize>>,
    }

    impl Drop for Returned<'_> {
        fn drop(&mut self) {
            self.drops.lock().unwrap().push(self.torn_down.load(SeqCst));
        }
    }

    /// A body that succeeds while a worker nobody joined panics: the caller
    /// gets the worker's panic, and the result it never sees is dropped
    /// once, on the way out, after every worker has exited. The workers'
    /// destructors wait for the body to end, so none of them can have
    /// finished when the body returns its result.
    #[test]
    fn a_worker_panic_drops_the_result_once_after_every_worker_exits() {
        let inv = crate::host::Invocation::new();
        let torn_down = Arc::new(AtomicUsize::new(0));
        let drops = Mutex::new(Vec::new());
        let body = Arc::new(BodyEnded::default());
        let unwound = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            scope(&inv, |s| {
                let _end = EndBody(&body);
                for index in 0..3 {
                    let (finished, body) = (Arc::clone(&torn_down), Arc::clone(&body));
                    drop(
                        s.spawn(move || {
                            HELD.with(|h| {
                                *h.borrow_mut() = Some(SlowTeardown {
                                    finished,
                                    body: Some(body),
                                });
                            });
                            assert!(index != 1, "the worker's own panic");
                        })
                        .unwrap(),
                    );
                }
                Returned {
                    torn_down: &torn_down,
                    drops: &drops,
                }
            })
        }));
        let payload = unwound
            .map(drop)
            .expect_err("the worker's panic reaches the caller");
        assert_eq!(
            crate::test_support::panic_text(&*payload).as_deref(),
            Some("the worker's own panic")
        );
        assert_eq!(*drops.lock().unwrap(), [3]);
    }

    /// What the body captured by value is gone before the workers are
    /// joined, on a return and on an unwind: a worker that receives until
    /// its channel disconnects would otherwise wait for a sender the scope
    /// drops only after joining it.
    #[test]
    fn the_bodys_captures_are_dropped_before_the_join() {
        for panics in [false, true] {
            let inv = crate::host::Invocation::new();
            let (tx, rx) = std::sync::mpsc::channel::<()>();
            let seen = Mutex::new(None);
            let seen_by_worker = &seen;
            let ran = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                scope(&inv, move |s| {
                    // Borrowed, so the sender stays the closure's capture
                    // and no local of the body owns it.
                    let _sender = &tx;
                    drop(
                        s.spawn(move || {
                            // wait-deliberate: ends on the disconnect; expiry fails below
                            let end = rx.recv_timeout(crate::test_support::OBSERVE_BOUND);
                            *seen_by_worker.lock().unwrap() = Some(end);
                        })
                        .unwrap(),
                    );
                    assert!(!panics, "body");
                });
            }));
            assert_eq!(
                ran.err()
                    .and_then(|payload| crate::test_support::panic_text(&*payload))
                    .as_deref(),
                panics.then_some("body")
            );
            assert_eq!(
                *seen.lock().unwrap(),
                Some(Err(std::sync::mpsc::RecvTimeoutError::Disconnected)),
                "body panics: {panics}"
            );
        }
    }
}
