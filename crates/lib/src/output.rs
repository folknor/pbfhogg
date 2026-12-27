//! Output publication: the one policy behind every file or directory a
//! command produces. What it promises is the documentation of [`Output`].

// This module is the output choke point the crate-root deny points at: the
// staging, publication, rollback and directory syncs it owns are the calls
// `clippy.toml` refuses everywhere else.
#![allow(clippy::disallowed_methods)]

use std::ffi::{OsStr, OsString};
use std::fs;
use std::io;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, PoisonError};

use crate::error::{Error, OutputError, Result, StagingProblem, new_output_error};
use crate::host::Diagnostics;
use crate::write::metrics::WriterMetrics;

/// Whether an output may replace an existing destination.
///
/// There is no default: every caller states its intent.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Overwrite {
    /// Refuse a destination that already exists, at construction and again,
    /// exclusively, at publication.
    Refuse,
    /// Replace an existing destination of the right kind.
    Replace,
}

/// Where publication puts the entries it creates for an output: the staging
/// entry it writes, and, when it replaces an existing directory output or a
/// member of a group, the backup the previous output is moved into.
///
/// Both directory variants are checked at construction the same way: the
/// directory must exist, be on the same mount as every destination's
/// directory, not be or contain a destination's directory, not lie inside a
/// directory output, and the destination's directory must be writable.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Staging<'a> {
    /// Everything beside the destination.
    Beside,
    /// The staging entry in this directory; a backup stays beside its
    /// destination. A caller that gives each run a directory of its own may
    /// remove it whole once the run has stopped, without losing a previous
    /// output: a backup can be the only copy of one, so it never goes there.
    Dir(&'a Path),
    /// The staging entry and every backup in this directory, so publication
    /// creates nothing beside a destination but the destination itself.
    /// Choosing it accepts that removing the directory also removes any
    /// previous output a publication kept there (a rollback that could not
    /// restore it, an unsynced replacement, a removal that failed, a process
    /// killed inside publication), which can be the only copy of that
    /// output. pbfhogg itself still never deletes a kept backup, and errors
    /// and warnings name it at its path in this directory. For a caller whose
    /// destinations are its own disposable state, a test harness's output
    /// slots, say, where an undeclared sibling is a failure.
    DirWithBackups(&'a Path),
}

impl<'a> Staging<'a> {
    /// `Dir(dir)` when `dir` is given, else `Beside`.
    #[must_use]
    pub fn dir(dir: Option<&'a Path>) -> Self {
        dir.map_or(Self::Beside, Self::Dir)
    }

    /// The caller-chosen directory, if any.
    #[must_use]
    pub fn directory(self) -> Option<&'a Path> {
        match self {
            Self::Beside => None,
            Self::Dir(dir) | Self::DirWithBackups(dir) => Some(dir),
        }
    }

    fn backup_dir(self) -> Option<&'a Path> {
        match self {
            Self::DirWithBackups(dir) => Some(dir),
            Self::Beside | Self::Dir(_) => None,
        }
    }
}

/// An extra acceptance rule for an existing directory destination, run at
/// construction and again immediately before publication. The geocode
/// builder uses it to refuse replacing a directory that is not an index.
pub type Validator = fn(&Path) -> Result<()>;

/// A fault injected into publication by a test.
#[cfg(pbfhogg_test_hooks)]
#[doc(hidden)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PublishFault {
    /// Fail after every recheck passed, before anything is installed: the
    /// latest point at which a run can fail with its output fully written.
    BeforeInstall,
    /// Make the rename that moves an existing destination into its freshly
    /// reserved backup fail.
    MoveAside,
    /// Fail after an existing destination was moved to its backup, before
    /// the new output is renamed in.
    AfterBackup,
    /// Force the `link(2)` fallback instead of `renameat2`.
    ForceLinkFallback,
    /// Fail after the `link(2)` that installs a file, before the staging
    /// name is unlinked.
    AfterLink,
    /// Fail after member `k` (0-based) of a group was installed.
    AfterInstalled(usize),
    /// Make the syscall that installs member `k` (0-based; a lone output is
    /// member 0) answer `EXDEV`, as a rename or link across a mount does:
    /// `renameat2`, the `link(2)` fallback, or the replacing rename after
    /// any backup was made.
    CrossMount(usize),
    /// Make every rollback restore step fail: nothing is taken back out of
    /// the destination and no previous output is put back.
    Restore,
    /// Make only the rename that puts a previous output back fail, after
    /// any step that took the new output out of the destination succeeded
    /// (a directory output's new generation is then back in staging and the
    /// destination is empty).
    RestoreRename,
    /// Fail the directory sync after publication.
    DirSync,
    /// Fail the sync that makes a previous output's backup durable, after
    /// the output was moved aside and before the new one is installed.
    BackupSync,
    /// Fail only the sync of the directory holding a backup's container,
    /// made when that is not the destination's directory
    /// ([`Staging::DirWithBackups`]): after the container's own sync, before
    /// the destination's directory is synced.
    BackupLinkSync,
    /// Make the move into a backup answer as a rename across mounts does
    /// (`EXDEV`).
    MoveAsideCrossMount,
    /// Fail the removal of a replaced output's backup after a successful
    /// publication.
    BackupRemoval,
}

/// One spelling per fault, the one [`std::str::FromStr`] reads: kebab case,
/// a member index after a colon (`after-installed:1`).
#[cfg(pbfhogg_test_hooks)]
impl std::str::FromStr for PublishFault {
    type Err = Error;

    fn from_str(s: &str) -> Result<Self> {
        let (name, member) = split_member(s)?;
        let fault = match (name, member) {
            ("before-install", None) => Self::BeforeInstall,
            ("move-aside", None) => Self::MoveAside,
            ("after-backup", None) => Self::AfterBackup,
            ("force-link-fallback", None) => Self::ForceLinkFallback,
            ("after-link", None) => Self::AfterLink,
            ("after-installed", Some(k)) => Self::AfterInstalled(k),
            ("cross-mount", Some(k)) => Self::CrossMount(k),
            ("restore", None) => Self::Restore,
            ("restore-rename", None) => Self::RestoreRename,
            ("dir-sync", None) => Self::DirSync,
            ("backup-sync", None) => Self::BackupSync,
            ("backup-link-sync", None) => Self::BackupLinkSync,
            ("move-aside-cross-mount", None) => Self::MoveAsideCrossMount,
            ("backup-removal", None) => Self::BackupRemoval,
            _ => {
                return Err(Error::invalid_argument(format!(
                    "not a publication fault: {s}"
                )));
            }
        };
        Ok(fault)
    }
}

/// `name` or `name:k`.
#[cfg(pbfhogg_test_hooks)]
fn split_member(s: &str) -> Result<(&str, Option<usize>)> {
    match s.split_once(':') {
        None => Ok((s, None)),
        Some((name, k)) => k
            .parse()
            .map(|k| (name, Some(k)))
            .map_err(|_| Error::invalid_argument(format!("not a member index in {s}"))),
    }
}

/// A namespace operation inside publication that has just succeeded,
/// announced to the invocation's publication observer
/// ([`FaultPlan::on_publish_step`](crate::test_hooks::FaultPlan::on_publish_step))
/// so a test can see, or stop the process at, every state a publication
/// passes through. A process killed while the observer runs leaves exactly
/// the names the step describes, since no cleanup runs after it.
///
/// Only successful operations are announced, each at the syscall that made
/// it; a failed step changes nothing and announces nothing, and a missing
/// step never means a failure (the unlink after a link install is best
/// effort). `k` is the member's position in its group (0 for a lone
/// output). Directory syncs change no names, so they are one step that
/// says every attempt finished, whatever the outcome; durability is not
/// something a killed process can show.
#[cfg(pbfhogg_test_hooks)]
#[doc(hidden)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PublishStep {
    /// Every staged file or tree was synced; nothing is installed yet.
    StagedSynced,
    /// An empty `.pbfhogg-backup-*` container was created for member `k`:
    /// beside its destination, or in the staging directory under
    /// [`Staging::DirWithBackups`].
    BackupReserved(usize),
    /// Member `k`'s previous output was moved into its backup: the
    /// destination is absent and the backup is its only name.
    MovedAside(usize),
    /// Member `k`'s backup container and parent were synced.
    BackupSynced(usize),
    /// Member `k` was installed by `link(2)`: the destination and the
    /// staging name are two links to the new output.
    Linked(usize),
    /// The staging name of a link-installed member `k` was unlinked.
    StagingUnlinked(usize),
    /// Member `k`'s new output was renamed into place.
    Installed(usize),
    /// Rollback took member `k`'s new output out of the destination (a
    /// directory renamed back into staging, a file without a backup
    /// unlinked): the destination is absent.
    Uninstalled(usize),
    /// Rollback renamed member `k`'s previous output back into place; its
    /// backup container is empty.
    Restored(usize),
    /// Member `k`'s backup container was removed: emptied by a restore, or
    /// removed with the previous output after a successful publication.
    BackupRemoved(usize),
    /// Every changed directory's sync was attempted.
    DirsSynced,
    /// A published directory output's emptied staging container (member
    /// `k`) was removed.
    StagingRemoved(usize),
}

#[cfg(pbfhogg_test_hooks)]
impl std::fmt::Display for PublishStep {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let (name, member) = match *self {
            Self::StagedSynced => ("staged-synced", None),
            Self::BackupReserved(k) => ("backup-reserved", Some(k)),
            Self::MovedAside(k) => ("moved-aside", Some(k)),
            Self::BackupSynced(k) => ("backup-synced", Some(k)),
            Self::Linked(k) => ("linked", Some(k)),
            Self::StagingUnlinked(k) => ("staging-unlinked", Some(k)),
            Self::Installed(k) => ("installed", Some(k)),
            Self::Uninstalled(k) => ("uninstalled", Some(k)),
            Self::Restored(k) => ("restored", Some(k)),
            Self::BackupRemoved(k) => ("backup-removed", Some(k)),
            Self::DirsSynced => ("dirs-synced", None),
            Self::StagingRemoved(k) => ("staging-removed", Some(k)),
        };
        match member {
            Some(k) => write!(f, "{name}:{k}"),
            None => f.write_str(name),
        }
    }
}

/// Reads what [`Display`](std::fmt::Display) writes.
#[cfg(pbfhogg_test_hooks)]
impl std::str::FromStr for PublishStep {
    type Err = Error;

    fn from_str(s: &str) -> Result<Self> {
        let (name, member) = split_member(s)?;
        let step = match (name, member) {
            ("staged-synced", None) => Self::StagedSynced,
            ("backup-reserved", Some(k)) => Self::BackupReserved(k),
            ("moved-aside", Some(k)) => Self::MovedAside(k),
            ("backup-synced", Some(k)) => Self::BackupSynced(k),
            ("linked", Some(k)) => Self::Linked(k),
            ("staging-unlinked", Some(k)) => Self::StagingUnlinked(k),
            ("installed", Some(k)) => Self::Installed(k),
            ("uninstalled", Some(k)) => Self::Uninstalled(k),
            ("restored", Some(k)) => Self::Restored(k),
            ("backup-removed", Some(k)) => Self::BackupRemoved(k),
            ("dirs-synced", None) => Self::DirsSynced,
            ("staging-removed", Some(k)) => Self::StagingRemoved(k),
            _ => {
                return Err(Error::invalid_argument(format!(
                    "not a publication step: {s}"
                )));
            }
        };
        Ok(step)
    }
}

/// One publication's test hooks, read from the publishing invocation's
/// fault plan once, at the start: the faults armed there, and the plan
/// whose observer hears every [`PublishStep`]. Publication faults ride the
/// token like every other fault, so a front end that builds its outputs in
/// several places arms them in one.
#[cfg(pbfhogg_test_hooks)]
struct Faults {
    armed: Vec<PublishFault>,
    invocation: crate::host::Invocation,
}

#[cfg(pbfhogg_test_hooks)]
impl Faults {
    fn of(invocation: &crate::host::Recorder) -> Self {
        Self {
            armed: invocation.faults().publish_faults(),
            invocation: invocation.handle().clone(),
        }
    }

    fn has(&self, wanted: PublishFault) -> bool {
        self.armed.contains(&wanted)
    }

    fn step(&self, step: PublishStep) {
        self.invocation.faults().publish_step(step);
    }
}

/// Without `test-hooks` there are no faults to carry.
#[cfg(not(pbfhogg_test_hooks))]
#[derive(Clone, Copy, Debug, Default)]
struct Faults;

#[cfg(not(pbfhogg_test_hooks))]
impl Faults {
    fn of(_invocation: &crate::host::Recorder) -> Self {
        Self
    }
}

/// Spell a fault in a way that compiles away without `test-hooks`.
macro_rules! fault_is {
    ($faults:expr, $variant:expr) => {{
        #[cfg(pbfhogg_test_hooks)]
        let hit = $faults.has($variant);
        #[cfg(not(pbfhogg_test_hooks))]
        let hit = {
            let _ = $faults;
            false
        };
        hit
    }};
}

/// Announce a [`PublishStep`]; compiles away without `test-hooks`.
macro_rules! step {
    ($faults:expr, $step:expr) => {{
        #[cfg(pbfhogg_test_hooks)]
        $faults.step($step);
        #[cfg(not(pbfhogg_test_hooks))]
        let _ = $faults;
    }};
}

fn injected(what: &str) -> Error {
    Error::internal(format!("injected publication fault: {what}"))
}

// ---------------------------------------------------------------------------
// The writing session
// ---------------------------------------------------------------------------

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Session {
    /// Nothing has started writing the staging file.
    Reserved,
    /// One writer owns the staging file and has not finished.
    Writing,
    /// The writer finished successfully.
    Finished,
    /// The writer failed, or was abandoned in a way that cannot be certified.
    /// Terminal.
    Failed,
}

/// The one writing session of an output, shared by the output and whatever
/// writes its staging file. Publication needs it `Finished`; an output
/// nobody opened a writer on, or whose writer is unfinished or failed, is
/// refused before anything is synced or installed. Nothing in the crate
/// publishes an output it did not write, so `Reserved` is not an exception.
///
/// Transitions are checked under a lock: `Reserved -> Writing -> Finished`,
/// and `Failed` is terminal, so a later success can never overwrite it.
///
/// It also carries the destination's path: the one owner of the output's
/// identity, so every writer filling it names the same file in an error.
///
/// It records no invocation: a session is opened only through a bound output
/// ([`BoundOutput`], [`BoundOutputDir`]), under the invocation the output was
/// bound to, so an output cannot be written under one invocation and
/// published under another. It decides nothing either: abandoning an output
/// is its bound owner's act, not a writer's.
#[derive(Clone, Debug)]
pub(crate) struct Completion(Arc<Mutex<SessionState>>, Arc<Path>);

#[derive(Debug)]
struct SessionState {
    session: Session,
}

impl Completion {
    fn new(destination: &Path) -> Self {
        Self(
            Arc::new(Mutex::new(SessionState {
                session: Session::Reserved,
            })),
            Arc::from(destination),
        )
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, SessionState> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// The path the caller named for this output.
    pub(crate) fn destination(&self) -> &Arc<Path> {
        &self.1
    }

    fn state(&self) -> Session {
        self.lock().session
    }

    /// `Reserved -> Writing`. A second session on one output is a mistake in
    /// the caller's order of calls, and leaves the first as it was.
    fn begin(&self, destination: &Path) -> Result<()> {
        let mut state = self.lock();
        if state.session == Session::Reserved {
            state.session = Session::Writing;
            Ok(())
        } else {
            Err(Error::invalid_argument(format!(
                "output {} already has a writing session",
                destination.display()
            )))
        }
    }

    /// `Writing -> Finished`. Does nothing in any other state.
    pub(crate) fn finish(&self) {
        let mut state = self.lock();
        if state.session == Session::Writing {
            state.session = Session::Finished;
        }
    }

    /// Fail the session for good.
    pub(crate) fn fail(&self) {
        self.lock().session = Session::Failed;
    }
}

/// A callback run at the start of an authorized publication, before anything
/// is synced or installed. Exists so a front end can stop its own timer where
/// the work ends and publication begins.
struct Hook(Box<dyn FnOnce() + Send + Sync>);

impl std::fmt::Debug for Hook {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Hook")
    }
}

/// One publication's syncs: every `fsync` it attempts (staged files and
/// trees, backup durability, rollback, the final parent directories, kept
/// backups after an unsynced commit, failures included) goes through
/// [`sync`](Self::sync), which records it in the invocation's
/// `writer_sync_all_*` and in this publication's own tally from the one
/// measurement. One tally for a whole group, whose parent syncs are shared.
///
/// Planet cells on bygg recorded publication syncs of 0.88 ms (renumber)
/// and 1.05 ms (apply-changes). A small publication counter can also
/// follow substantial writeback at writer close. On ext4, `O_TRUNC`
/// marked the empty stage for delayed allocation on close, and omitting
/// it moved the cost to this sync. See reference/performance/write-pipeline.md.
struct PublishSync<'a> {
    metrics: &'a WriterMetrics,
    calls: std::cell::Cell<u64>,
    ns: std::cell::Cell<u64>,
}

impl<'a> PublishSync<'a> {
    fn new(invocation: &'a crate::host::Recorder) -> Self {
        Self {
            metrics: &invocation.metrics().writer,
            calls: std::cell::Cell::new(0),
            ns: std::cell::Cell::new(0),
        }
    }

    fn sync(&self, file: &fs::File) -> io::Result<()> {
        let (result, elapsed_ns) = self.metrics.sync_timed(file);
        self.calls.set(self.calls.get().saturating_add(1));
        self.ns.set(self.ns.get().saturating_add(elapsed_ns));
        result
    }
}

/// Emits `PUBLISH_START` now and `PUBLISH_END` when dropped, so the pair
/// closes on every return. Just before `PUBLISH_END` it emits the
/// publication's own syncs, `publish_sync_calls` and `publish_sync_ns`, from
/// its [`PublishSync`] tally (repeated publications emit repeated values),
/// so a reader can tell the syncs publication did from any a writer did.
///
/// The span runs inside the invocation's publication execution lock (taken
/// by [`publish_unit`] before the decision and released after the row is
/// finalized), so two publications of one invocation (a caller running two
/// commands at once under one token) run their spans one after the other:
/// on the stream each `PUBLISH_START` is followed by its own two counters
/// and `PUBLISH_END` before the next publication's `PUBLISH_START`. Only the
/// publication spans are made pairable this way; other phase spans of
/// concurrent calls grouped under one invocation can still overlap under the
/// same names. The span starts after the decision, so a token tripped by
/// then does not stop it. Markers and counters are best effort: the sidecar
/// drops one when its pipe is full.
struct PublishSpan<'a> {
    invocation: &'a crate::host::Recorder,
    sync: &'a PublishSync<'a>,
}

impl<'a> PublishSpan<'a> {
    fn start(invocation: &'a crate::host::Recorder, sync: &'a PublishSync<'a>) -> Self {
        invocation.marker("PUBLISH_START");
        Self { invocation, sync }
    }
}

impl Drop for PublishSpan<'_> {
    fn drop(&mut self) {
        self.invocation
            .counter("publish_sync_calls", self.sync.calls.get());
        self.invocation
            .counter("publish_sync_ns", self.sync.ns.get());
        self.invocation.marker("PUBLISH_END");
    }
}

/// A file output's buffered writer. The only way a command that is not a
/// `PbfWriter` (OSC, diff text, export) gets its output file: it holds the
/// output's single writing session, and [`finish`](Self::finish) is the one
/// place the buffer is flushed checked. Dropping it unfinished (an error path,
/// a panic) leaves the session open, so the output cannot be published, and
/// any failed `write` or `flush` fails the session for good: a caller that
/// carries on after a lost write cannot certify the output.
///
/// `finish` flushes; it does not sync. Durability belongs to publication,
/// which syncs every staged file after the run's timers have stopped.
#[derive(Debug)]
pub struct OutputWriter {
    inner: Option<io::BufWriter<CancellableFile>>,
    completion: Completion,
    cancel: crate::host::Invocation,
}

/// The staging file under an [`OutputWriter`]'s buffer: every write the
/// buffer passes down (one per buffer flush, not one per caller write) first
/// observes the invocation's cancellation token. A tripped token is
/// `ErrorKind::Cancelled` carried in an `io::Error` of kind `Other`, which no
/// `Write` layer retries (an `Interrupted` kind would be retried forever by
/// `write_all`, since the token stays tripped).
#[derive(Debug)]
struct CancellableFile {
    file: fs::File,
    cancel: crate::host::Invocation,
}

impl Write for CancellableFile {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        self.cancel.check().map_err(io::Error::from)?;
        self.file.write(buf)
    }

    fn write_vectored(&mut self, bufs: &[io::IoSlice<'_>]) -> io::Result<usize> {
        self.cancel.check().map_err(io::Error::from)?;
        self.file.write_vectored(bufs)
    }

    fn flush(&mut self) -> io::Result<()> {
        self.file.flush()
    }
}

impl OutputWriter {
    /// Fail the session on any error but a retryable interruption, which
    /// wrote nothing, and name the output in it: a bare "No space left on
    /// device" does not say which of a run's files filled the disk. The
    /// error keeps its `io::ErrorKind`; the name rides inside it.
    fn checked<T>(&self, result: io::Result<T>) -> io::Result<T> {
        match result {
            Err(e) if e.kind() != io::ErrorKind::Interrupted => {
                self.completion.fail();
                Err(io::Error::from(
                    Error::from(e).writing(self.completion.destination()),
                ))
            }
            other => other,
        }
    }

    fn finished_error() -> io::Error {
        io::Error::new(
            io::ErrorKind::InvalidInput,
            "output writer already finished",
        )
    }
}

impl Write for OutputWriter {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        let result = match self.inner.as_mut() {
            Some(inner) => inner.write(buf),
            None => Err(Self::finished_error()),
        };
        self.checked(result)
    }

    /// Overridden so an error `write_all` makes up itself (a `WriteZero`)
    /// fails the session and names the output too, not only one `write`
    /// passes up.
    fn write_all(&mut self, buf: &[u8]) -> io::Result<()> {
        let result = match self.inner.as_mut() {
            Some(inner) => inner.write_all(buf),
            None => Err(Self::finished_error()),
        };
        self.checked(result)
    }

    /// Overridden for the same reason as `write_all`: a `Display` that fails
    /// makes the default `write_fmt` invent an error no `write` returned.
    fn write_fmt(&mut self, args: std::fmt::Arguments<'_>) -> io::Result<()> {
        let result = match self.inner.as_mut() {
            Some(inner) => inner.write_fmt(args),
            None => Err(Self::finished_error()),
        };
        self.checked(result)
    }

    fn flush(&mut self) -> io::Result<()> {
        let result = match self.inner.as_mut() {
            Some(inner) => inner.flush(),
            None => Ok(()),
        };
        self.checked(result)
    }
}

impl OutputWriter {
    /// Flush the buffer, checked (dropping a `BufWriter` swallows its last
    /// write error), and end the session. The file is released, never
    /// handed back, so nothing can be written after the output is certified.
    ///
    /// # Errors
    /// The final write failed, or the invocation was cancelled (checked here
    /// even when nothing is left in the buffer); the session is then failed
    /// for good.
    pub fn finish(mut self) -> Result<()> {
        let Some(inner) = self.inner.take() else {
            return Ok(());
        };
        if let Err(e) = self.cancel.check() {
            self.completion.fail();
            return Err(e);
        }
        match inner.into_inner() {
            Ok(file) => {
                drop(file);
                self.completion.finish();
                Ok(())
            }
            Err(e) => {
                self.completion.fail();
                Err(Error::from(e.into_error()).writing(self.completion.destination()))
            }
        }
    }
}

/// A directory output's writing session: the staging directory to fill, and
/// the declaration that it is complete. Publication refuses the output until
/// [`finish`](Self::finish) is called; dropping the writer unfinished (an
/// error path, a panic) leaves the output unpublishable.
///
/// This certifies the caller's declaration, not the files: whatever the
/// caller wrote must be flushed and closed before `finish`, and nothing may
/// write under [`path`](Self::path) afterwards. Publication syncs the tree.
#[derive(Debug)]
pub struct DirWriter {
    path: PathBuf,
    completion: Completion,
}

impl DirWriter {
    /// The staging directory to fill. It exists, empty, when the writer is
    /// opened.
    #[must_use]
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Declare the directory complete.
    pub fn finish(self) {
        self.completion.finish();
    }

    /// Declare the directory failed: publication refuses it for good.
    pub fn fail(self) {
        self.completion.fail();
    }
}

// ---------------------------------------------------------------------------
// Naming
// ---------------------------------------------------------------------------

/// The longest tail of the destination name kept in a staging or backup
/// name. The prefix adds about 30 bytes, and common filesystems cap a name
/// at 255; keeping the tail keeps the destination's suffix.
const MAX_NAME_TAIL: usize = 200;

static SEQ: AtomicU64 = AtomicU64::new(0);

fn bounded_tail(name: &OsStr) -> &OsStr {
    if let Some(text) = name.to_str() {
        if text.len() <= MAX_NAME_TAIL {
            return name;
        }
        // Cut on a character boundary, so a valid UTF-8 name stays valid
        // UTF-8 and suffix checks on the staging name keep working.
        let mut start = text.len() - MAX_NAME_TAIL;
        while !text.is_char_boundary(start) {
            start += 1;
        }
        return OsStr::new(&text[start..]);
    }
    #[cfg(unix)]
    {
        use std::os::unix::ffi::OsStrExt;
        let bytes = name.as_bytes();
        if bytes.len() > MAX_NAME_TAIL {
            return OsStr::from_bytes(&bytes[bytes.len() - MAX_NAME_TAIL..]);
        }
    }
    name
}

/// An entry named `.pbfhogg-<kind>-<pid>-<n>.<name tail>` for `dest`: in
/// `dir` when given (a caller-chosen staging directory), else beside `dest`.
/// The marker is a prefix, so the entry keeps the destination's suffix.
///
/// The process ID here is read directly, not through the scratch identity
/// adapter: publication sibling names take the PID independently of scratch
/// identity acquisition, so PID acquisition is deliberately not confined to
/// that adapter (only entropy acquisition is).
fn sibling(dest: &Path, dir: Option<&Path>, kind: &str) -> Result<PathBuf> {
    let name = dest.file_name().ok_or_else(|| {
        new_output_error(OutputError::InvalidPath {
            path: dest.to_path_buf(),
        })
    })?;
    let seq = SEQ.fetch_add(1, Ordering::Relaxed);
    let mut sibling_name = OsString::from(format!(".pbfhogg-{kind}-{}-{seq}.", std::process::id()));
    sibling_name.push(bounded_tail(name));
    Ok(match dir {
        Some(dir) => dir.join(sibling_name),
        None => dest.with_file_name(sibling_name),
    })
}

/// Create a fresh entry for `dest` (in `dir`, else beside `dest`) with
/// `make`, retrying under a new name while the name is taken. Exclusive by
/// construction: `make` must fail with `AlreadyExists` rather than reuse an
/// entry.
fn reserve(
    dest: &Path,
    dir: Option<&Path>,
    kind: &str,
    make: impl Fn(&Path) -> io::Result<()>,
) -> Result<PathBuf> {
    loop {
        let path = sibling(dest, dir, kind)?;
        match make(&path) {
            Ok(()) => return Ok(path),
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {}
            Err(e) => {
                let place = match dir {
                    Some(dir) => format!("in staging directory {}", dir.display()),
                    None => "beside it".to_owned(),
                };
                let what = if kind == "backup" {
                    "a backup"
                } else {
                    "a staging entry"
                };
                return Err(Error::from(e).context(format!(
                    "cannot create {what} for output {} {place}",
                    dest.display()
                )));
            }
        }
    }
}

// ---------------------------------------------------------------------------
// A caller-chosen staging directory
// ---------------------------------------------------------------------------

/// The device a path lives on, following symlinks as publication's path
/// walk does.
fn device_of(path: &Path) -> io::Result<u64> {
    use std::os::unix::fs::MetadataExt;
    Ok(fs::metadata(path)?.dev())
}

/// Whether the kernel refuses a rename from directory `from` into directory
/// `to` as crossing mounts, asked without renaming anything.
///
/// Two directories can share a device and still be different mounts (a
/// bind mount), across which `rename(2)` fails with `EXDEV`. The kernel
/// answers that question itself for `rename("from/.", "to/.")`: Linux
/// resolves both parents, refuses with `EXDEV` when they are on different
/// mounts, and only after that refuses a last component that is `.` with
/// `EBUSY`, so the call can never rename anything. That order has held since
/// before the oldest kernel Rust's standard library supports, so the answer
/// is the same on a kernel that reports no `statx` mount id (before 5.8) as
/// on one that does. Only `EXDEV` is a refusal; any other answer (`EBUSY`,
/// or a sandbox denying the call) means "not refused by this check", never a
/// promise that publication's rename succeeds: publication stays
/// authoritative, and a refusal met there is attributed to the staging
/// directory (see [`Target::install_refused`]). The device comparison stays
/// alongside, because a filesystem can refuse after the mount check (btrfs
/// subvolumes share a mount but not a device), which this probe never
/// reaches.
///
/// Other platforms make no such promise about the order of their checks,
/// and the device decides there alone.
fn rename_refused_between(from: &Path, to: &Path) -> bool {
    #[cfg(target_os = "linux")]
    {
        // `push` keeps the literal `.`: it must stay the last component the
        // kernel sees, with a symlinked directory an intermediate one.
        let mut from = from.to_path_buf();
        from.push(".");
        let mut to = to.to_path_buf();
        to.push(".");
        matches!(fs::rename(&from, &to), Err(e) if e.raw_os_error() == Some(libc::EXDEV))
    }
    #[cfg(not(target_os = "linux"))]
    {
        let _ = (from, to);
        false
    }
}

/// Whether the effective user may create and remove entries in `dir`. With a
/// staging directory the reservation no longer proves the destination's
/// directory is writable, and publication renames into it.
fn writable_dir(dir: &Path) -> io::Result<()> {
    use std::os::unix::ffi::OsStrExt;
    let c_path = std::ffi::CString::new(dir.as_os_str().as_bytes())
        .map_err(|e| io::Error::new(io::ErrorKind::InvalidInput, e))?;
    // SAFETY: the path is a valid NUL-terminated string for the call.
    let rc = unsafe {
        libc::faccessat(
            libc::AT_FDCWD,
            c_path.as_ptr(),
            libc::W_OK | libc::X_OK,
            libc::AT_EACCESS,
        )
    };
    if rc == 0 {
        Ok(())
    } else {
        Err(io::Error::last_os_error())
    }
}

/// Check that `dir` can hold the staging entry of `dest`, and with
/// [`Staging::DirWithBackups`] its backup: it is a directory, on the same
/// mount as the destination's directory (publication renames across them),
/// not holding the destination's directory (a caller removing its staging
/// directory must never delete an output, nor a backup kept beside one under
/// [`Staging::Dir`]), and not inside a directory output
/// (replacing it would move the staging along with the old directory). The
/// destination's directory must also be writable. Creates nothing. The
/// same-mount test is the device plus [`rename_refused_between`].
fn check_staging_dir(dir: &Path, dest: &Path, shape: Shape) -> Result<()> {
    use std::os::unix::fs::MetadataExt;
    let refuse = |problem| {
        Err(new_output_error(OutputError::StagingDir {
            dir: dir.to_path_buf(),
            destination: dest.to_path_buf(),
            problem,
            source: None,
        }))
    };
    let meta = match fs::metadata(dir) {
        Ok(meta) => meta,
        // Missing, or a symlink to nothing.
        Err(e) if e.kind() == io::ErrorKind::NotFound => {
            return refuse(StagingProblem::Missing);
        }
        Err(e) => {
            return Err(
                Error::from(e).context(format!("staging directory {} is unusable", dir.display()))
            );
        }
    };
    if !meta.is_dir() {
        return refuse(StagingProblem::NotADirectory);
    }
    let parent = parent_dir(dest);
    let parent_device = device_of(parent).map_err(|e| {
        Error::from(e).context(format!(
            "cannot inspect the directory of output {}",
            dest.display()
        ))
    })?;
    // `meta` is the staging directory's, followed through symlinks like the
    // parent's.
    if meta.dev() != parent_device || rename_refused_between(dir, parent) {
        return refuse(StagingProblem::OtherMount);
    }
    let within = |inner: &Path, outer: &Path| {
        crate::scratch::is_within(inner, outer).map_err(|e| {
            Error::from(e).context(format!(
                "cannot compare staging directory {} with output {}",
                dir.display(),
                dest.display()
            ))
        })
    };
    if within(parent, dir)? {
        return refuse(StagingProblem::HoldsDestination);
    }
    if shape == Shape::Dir && within(dir, dest)? {
        return refuse(StagingProblem::InsideDestination);
    }
    writable_dir(parent).map_err(|e| {
        Error::from(e).context(format!(
            "the directory of output {} is not writable",
            dest.display()
        ))
    })?;
    Ok(())
}

/// `dest` rebuilt from its components: a trailing `/` or `/.` is dropped,
/// so `link/` and `link/.` are inspected as `link` itself rather than
/// through it. A path ending in `..`, a root, or an empty path names
/// nothing a rename could publish.
fn normalize(dest: &Path) -> Result<PathBuf> {
    let name = dest.file_name().ok_or_else(|| {
        new_output_error(OutputError::InvalidPath {
            path: dest.to_path_buf(),
        })
    })?;
    Ok(match dest.parent() {
        Some(parent) => parent.join(name),
        None => PathBuf::from(name),
    })
}

fn parent_dir(dest: &Path) -> &Path {
    match dest.parent() {
        Some(parent) if !parent.as_os_str().is_empty() => parent,
        _ => Path::new("."),
    }
}

// ---------------------------------------------------------------------------
// Inspection
// ---------------------------------------------------------------------------

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Shape {
    File,
    Dir,
}

type Identity = (u64, u64);

#[cfg(unix)]
fn identity_of(meta: &fs::Metadata) -> Option<Identity> {
    use std::os::unix::fs::MetadataExt;
    Some((meta.dev(), meta.ino()))
}
#[cfg(not(unix))]
fn identity_of(_meta: &fs::Metadata) -> Option<Identity> {
    None
}

/// Refuse a destination that is, or lies inside, one of the names pbfhogg
/// leaves behind. The path is checked as given and with its parent resolved,
/// so a symlinked parent cannot hide one.
fn refuse_reserved(dest: &Path) -> Result<()> {
    let mut spellings = vec![dest.to_path_buf()];
    if let Ok(parent) = fs::canonicalize(parent_dir(dest)) {
        spellings.push(parent);
    }
    for spelling in &spellings {
        for component in spelling.components() {
            if let std::path::Component::Normal(name) = component
                && crate::scratch::is_leftover_name(name)
            {
                return Err(new_output_error(OutputError::ReservedName {
                    path: dest.to_path_buf(),
                    component: PathBuf::from(name),
                }));
            }
        }
    }
    Ok(())
}

fn joined_paths(paths: &[PathBuf]) -> String {
    let shown: Vec<String> = paths.iter().map(|p| p.display().to_string()).collect();
    shown.join(", ")
}

/// The advice a kept tree's warning adds: removing it whole would descend
/// into a mounted filesystem, and the walk does not look inside the
/// leftovers it found, so a mount there is not ruled out.
fn unmount_first(found: &crate::scratch::Protected) -> &'static str {
    if found.root_mounted || !found.mounts.is_empty() {
        " (a mount is among them: unmount it before removing anything recursively)"
    } else {
        " (and that nothing in it is mounted before removing it recursively)"
    }
}

/// Refuse to replace a directory that is a mount point, or holds a mount or
/// anything else pbfhogg never deletes.
fn refuse_protected_inside(dest: &Path) -> Result<()> {
    let found = crate::scratch::protected_entries(dest).map_err(|e| {
        Error::from(e).context(format!(
            "cannot check what replacing output directory {} would delete",
            dest.display()
        ))
    })?;
    // Publication renames the directory itself, which a mount point
    // cannot be.
    if found.root_mounted {
        return Err(new_output_error(OutputError::MountPoint {
            path: dest.to_path_buf(),
        }));
    }
    // The rename would carry a mount below along, and the backup's
    // recursive removal would then delete what the mounted filesystem
    // holds.
    if !found.mounts.is_empty() {
        return Err(new_output_error(OutputError::HoldsMount {
            path: dest.to_path_buf(),
            mounts: found.mounts,
        }));
    }
    if found.leftovers.is_empty() {
        Ok(())
    } else {
        Err(new_output_error(OutputError::HoldsLeftovers {
            path: dest.to_path_buf(),
            entries: found.leftovers,
        }))
    }
}

/// Apply the destination rules to whatever is at `dest` now, and return what
/// that is: `None` for nothing.
fn inspect(
    dest: &Path,
    shape: Shape,
    overwrite: Overwrite,
    validator: Option<Validator>,
) -> Result<Option<fs::Metadata>> {
    refuse_reserved(dest)?;
    let there = match fs::symlink_metadata(dest) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => None,
        Err(e) => {
            return Err(Error::from(e).context(format!("cannot inspect output {}", dest.display())));
        }
        Ok(meta) => {
            if meta.file_type().is_symlink() {
                return Err(new_output_error(OutputError::Symlink {
                    path: dest.to_path_buf(),
                    target: fs::read_link(dest).unwrap_or_default(),
                }));
            }
            match shape {
                Shape::File if !meta.is_file() => {
                    return Err(new_output_error(OutputError::NotAFile {
                        path: dest.to_path_buf(),
                    }));
                }
                Shape::Dir if !meta.is_dir() => {
                    return Err(new_output_error(OutputError::NotADirectory {
                        path: dest.to_path_buf(),
                    }));
                }
                _ => {}
            }
            if overwrite == Overwrite::Refuse {
                return Err(new_output_error(OutputError::Exists {
                    path: dest.to_path_buf(),
                }));
            }
            // Replacing a directory deletes the old one whole once the new
            // one is in place; refuse before any work rather than at the end.
            if shape == Shape::Dir {
                refuse_protected_inside(dest)?;
                // Linux checks MAY_WRITE on a directory moved to a new
                // parent. Our backup container is a new parent even when
                // it lives beside the destination. Check effective access,
                // not mode bits: ACLs and privileges can grant it too.
                #[cfg(target_os = "linux")]
                writable_dir(dest).map_err(|e| {
                    Error::from(e).context(format!(
                        "output directory {} is not writable; replacing it requires moving it into a backup container",
                        dest.display()
                    ))
                })?;
            }
            Some(meta)
        }
    };
    if let Some(validator) = validator {
        validator(dest)?;
    }
    Ok(there)
}

// ---------------------------------------------------------------------------
// Exclusive rename
// ---------------------------------------------------------------------------

#[cfg(target_os = "linux")]
fn rename_noreplace(from: &Path, to: &Path) -> io::Result<()> {
    use std::os::unix::ffi::OsStrExt;
    let c_path = |path: &Path| {
        std::ffi::CString::new(path.as_os_str().as_bytes())
            .map_err(|e| io::Error::new(io::ErrorKind::InvalidInput, e))
    };
    let from = c_path(from)?;
    let to = c_path(to)?;
    // The raw syscall rather than the libc wrapper: musl builds link against
    // C libraries that lack `renameat2`, and the kernel call is the same on
    // every Linux libc. A kernel without it answers ENOSYS, which the caller
    // treats as "no exclusive rename".
    // Safety: both pointers are valid NUL-terminated strings for the call.
    let rc = unsafe {
        libc::syscall(
            libc::SYS_renameat2,
            libc::AT_FDCWD,
            from.as_ptr(),
            libc::AT_FDCWD,
            to.as_ptr(),
            libc::RENAME_NOREPLACE,
        )
    };
    if rc == 0 {
        Ok(())
    } else {
        Err(io::Error::last_os_error())
    }
}

#[cfg(not(target_os = "linux"))]
fn rename_noreplace(_from: &Path, _to: &Path) -> io::Result<()> {
    Err(io::Error::from(io::ErrorKind::Unsupported))
}

/// The kernel or filesystem has no exclusive rename. Anything else is a real
/// failure to report.
fn noreplace_unsupported(e: &io::Error) -> bool {
    if e.kind() == io::ErrorKind::Unsupported {
        return true;
    }
    #[cfg(unix)]
    {
        matches!(
            e.raw_os_error(),
            Some(libc::EINVAL | libc::ENOSYS | libc::EOPNOTSUPP)
        )
    }
    #[cfg(not(unix))]
    {
        false
    }
}

/// The filesystem cannot hard-link. `EPERM` is deliberately not on the
/// list: it also means a permission problem, which must surface as one.
///
/// This is not the same decision as the passthrough copy's fallback set
/// (`write::copy_range::kernel_copy_refused`), and the two lists are not
/// meant to match. A refused `link(2)` ends publication with a typed
/// refusal, so an errno on this list stops being reported as what it is;
/// a refused `copy_file_range` instead retries the same bytes through
/// `pread` + `write`, which surfaces any real permission or argument
/// problem on its own. That is why the copy set can take `EPERM` and
/// `EINVAL` and this one must not.
fn link_unsupported(e: &io::Error) -> bool {
    if e.kind() == io::ErrorKind::Unsupported {
        return true;
    }
    #[cfg(unix)]
    {
        matches!(
            e.raw_os_error(),
            Some(libc::EOPNOTSUPP | libc::ENOSYS | libc::EXDEV)
        )
    }
    #[cfg(not(unix))]
    {
        false
    }
}

/// A rename or link refused as crossing a filesystem or mount boundary.
fn is_cross_device(e: &io::Error) -> bool {
    e.raw_os_error() == Some(libc::EXDEV)
}

/// What an install syscall answers across a mount, for the `CrossMount`
/// test fault.
fn cross_mount_error() -> io::Error {
    io::Error::from_raw_os_error(libc::EXDEV)
}

// ---------------------------------------------------------------------------
// One destination
// ---------------------------------------------------------------------------

/// A previous destination moved aside under `Replace`: `entry` is the old
/// output, inside a `container` directory reserved exclusively for it, so
/// the move can never land on another run's backup.
#[derive(Debug)]
struct Backup {
    container: PathBuf,
    entry: PathBuf,
}

#[derive(Debug)]
enum State {
    /// Written (or being written) at the staging path; nothing at the
    /// destination is ours.
    Staged,
    /// The old destination was moved to `backup`; the new output is not
    /// installed, so the destination is (as far as we know) empty.
    BackedUp(Backup),
    /// The new output is at the destination; `displaced` says what was there
    /// before it, which decides whether a rollback can undo it.
    Installed {
        displaced: Displaced,
        identity: Option<Identity>,
    },
    /// Published for good. Backups are removable.
    Committed,
}

/// What an installation displaced from the destination, as observed when it
/// installed.
#[derive(Debug)]
enum Displaced {
    /// The destination was absent (an exclusive install, or a replacing one
    /// that found nothing): removing the new output restores it.
    Nothing,
    /// The previous output was moved into a backup first, which restores it.
    Backup(Backup),
    /// A lone file renamed over the previous output, which is gone: the
    /// installation is irreversible, a commit boundary. A later failure
    /// keeps the new output published and never removes it, which would
    /// destroy the only generation left.
    Unbacked,
}

impl Displaced {
    /// What a replacing rename displaced. `present` is observed at
    /// publication, not construction: what the rename just replaced is what
    /// decides whether removing it would destroy a previous generation.
    fn after_rename(backup: Option<Backup>, present: bool) -> Self {
        match backup {
            Some(backup) => Self::Backup(backup),
            None if present => Self::Unbacked,
            None => Self::Nothing,
        }
    }
}

/// How far rolling back an installed member got.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Undone {
    /// The destination is as it was before publication.
    Fully,
    /// A directory's new generation was renamed back into staging, but its
    /// previous one could not be put back: the destination is empty.
    TakenOut,
    /// Nothing changed: the new output is still at the destination.
    Not,
}

#[derive(Debug)]
struct Target {
    shape: Shape,
    dest: PathBuf,
    /// The reserved staging entry: the file itself, or a container directory
    /// for a directory output.
    staging: PathBuf,
    /// Where the command writes: `staging` for a file, `staging/new` for a
    /// directory.
    write: PathBuf,
    /// The directory installation renames `write` out of (the staging
    /// file's directory, or a directory output's staging container), synced
    /// with the destination's directory at publication. With a staging
    /// directory it is not the destination's directory, and a rename changes
    /// both.
    source_dir: PathBuf,
    /// The caller-chosen staging directory, as given, when there is one: a
    /// refused install is attributed to it ([`Self::install_refused`]).
    /// Not `source_dir`, which for a directory output is the reserved
    /// container inside it.
    staging_dir: Option<PathBuf>,
    /// Where a backup's container is reserved: the staging directory under
    /// [`Staging::DirWithBackups`], else `None`, beside the destination.
    backup_dir: Option<PathBuf>,
    overwrite: Overwrite,
    validator: Option<Validator>,
    /// The input this output must not replace. For a file
    /// ([`BoundOutput::keep_input`]), replacement is refused while the
    /// destination is the input. For a directory that may hold the input
    /// ([`BoundOutputDir::keep_input`]), it is refused while it would delete
    /// the input, and a backup holding any link to it is kept.
    input: Option<crate::read::input::PinnedInput>,
    state: State,
    /// Published by `link(2)`: the staging name is a second link to the
    /// output until it is unlinked.
    linked: bool,
    /// The writing session; see [`Completion`].
    session: Completion,
    /// A file target's descriptor on the staging file, opened before anything
    /// writes it and kept until publication. Publication syncs through it:
    /// Linux reports a writeback error to the descriptions that were open when
    /// it happened, so a descriptor opened afterwards could miss one.
    handle: Option<fs::File>,
    /// A directory target's staging directory as reserved, so a staging root
    /// replaced (by a symlink, say) is refused rather than synced and
    /// installed.
    dir_identity: Option<Identity>,
    /// Run before anything is synced or installed.
    hooks: Vec<Hook>,
    /// Where cleanup trouble is reported. Required at construction, so it
    /// cannot be lost.
    diagnostics: Diagnostics,
    /// Cleanup trouble not yet reported. Emitted when the target drops,
    /// which is after every sync publication attempts: sink code never runs
    /// in the middle of making an output durable.
    pending: Vec<String>,
    /// This publication's namespace transitions so far, each set right
    /// after its syscall succeeded and before any observer runs, so the
    /// effect is read from what happened, never reconstructed from cleanup
    /// state (a restored destination and an untouched one both end
    /// `Staged`). See [`Self::effect`].
    moved: Moved,
}

/// The namespace transitions of one target's publication.
#[derive(Clone, Copy, Debug, Default)]
struct Moved {
    /// The previous generation was renamed out of the destination.
    aside: bool,
    /// It was renamed back.
    put_back: bool,
    /// The new generation is at the destination (installed by rename or
    /// link, and not since removed, taken back out or renamed over).
    new_at_dest: bool,
}

impl Target {
    /// What this publication did to the destination, from its transitions.
    fn effect(&self) -> crate::publication::Effect {
        use crate::publication::Effect;
        match self.moved {
            Moved {
                new_at_dest: true, ..
            } => Effect::Installed,
            Moved {
                aside: true,
                put_back: true,
                ..
            } => Effect::Restored,
            Moved { aside: true, .. } => Effect::Displaced,
            Moved { .. } => Effect::None,
        }
    }
}

impl Target {
    fn prepare(
        dest: &Path,
        shape: Shape,
        overwrite: Overwrite,
        validator: Option<Validator>,
        staging: Staging<'_>,
        diagnostics: &Diagnostics,
    ) -> Result<Self> {
        let staging_dir = staging.directory();
        let backup_dir = staging.backup_dir().map(Path::to_path_buf);
        let dest = normalize(dest)?;
        inspect(&dest, shape, overwrite, validator)?;
        if let Some(dir) = staging_dir {
            check_staging_dir(dir, &dest, shape)?;
        }
        // A staging entry this constructor made and could not remove again
        // is reported, never left silently.
        let undo = |path: &Path, removed: io::Result<()>| {
            if let Err(e) = removed
                && e.kind() != io::ErrorKind::NotFound
            {
                emit_cleanup(
                    diagnostics,
                    &format!(
                        "could not remove the staging entry {} of output {} after its \
                         preparation failed: {e}; it can be deleted by hand",
                        path.display(),
                        dest.display()
                    ),
                );
            }
        };
        let (staging, write) = match shape {
            Shape::File => {
                let staging = reserve(&dest, staging_dir, "tmp", |path| {
                    fs::OpenOptions::new()
                        .write(true)
                        .create_new(true)
                        .open(path)
                        .map(drop)
                })?;
                (staging.clone(), staging)
            }
            Shape::Dir => {
                let staging = reserve(&dest, staging_dir, "tmp", |path| fs::create_dir(path))?;
                let write = staging.join("new");
                if let Err(e) = fs::create_dir(&write) {
                    undo(&staging, fs::remove_dir(&staging));
                    return Err(Error::from(e).context(format!(
                        "cannot create a staging directory for output {}",
                        dest.display()
                    )));
                }
                (staging, write)
            }
        };
        // Opened before any writer touches the file. The staging entry is
        // removed again if the open fails.
        let handle = match shape {
            Shape::File => match fs::OpenOptions::new().write(true).open(&write) {
                Ok(file) => Some(file),
                Err(e) => {
                    undo(&staging, fs::remove_file(&staging));
                    return Err(Error::from(e).context(format!(
                        "cannot open the staging file for output {}",
                        dest.display()
                    )));
                }
            },
            Shape::Dir => None,
        };
        let dir_identity = match shape {
            Shape::File => None,
            Shape::Dir => fs::symlink_metadata(&write)
                .ok()
                .and_then(|meta| identity_of(&meta)),
        };
        let session = Completion::new(&dest);
        let source_dir = match shape {
            Shape::File => parent_dir(&staging).to_path_buf(),
            Shape::Dir => staging.clone(),
        };
        Ok(Self {
            shape,
            dest,
            staging,
            write,
            source_dir,
            staging_dir: staging_dir.map(Path::to_path_buf),
            backup_dir,
            overwrite,
            validator,
            input: None,
            state: State::Staged,
            linked: false,
            session,
            handle,
            dir_identity,
            hooks: Vec::new(),
            diagnostics: diagnostics.clone(),
            pending: Vec::new(),
            moved: Moved::default(),
        })
    }

    /// The session is finished, and the staging entry is still the file that
    /// was reserved (so what gets synced is what gets installed).
    fn check_ready(&self) -> Result<()> {
        if self.session.state() != Session::Finished {
            return Err(new_output_error(OutputError::Unfinished {
                path: self.dest.clone(),
            }));
        }
        let current = fs::symlink_metadata(&self.write).ok();
        let replaced = match self.shape {
            Shape::File => {
                let reserved = self
                    .handle
                    .as_ref()
                    .and_then(|handle| handle.metadata().ok())
                    .and_then(|meta| identity_of(&meta));
                reserved.is_none()
                    || reserved != current.as_ref().and_then(identity_of)
                    || !current.as_ref().is_some_and(fs::Metadata::is_file)
            }
            // Never followed through a symlink: what is synced and installed
            // must be the directory that was reserved.
            Shape::Dir => {
                !current.as_ref().is_some_and(fs::Metadata::is_dir)
                    || self.dir_identity != current.as_ref().and_then(identity_of)
            }
        };
        if replaced {
            return Err(new_output_error(OutputError::StagingReplaced {
                path: self.dest.clone(),
            }));
        }
        Ok(())
    }

    /// `fsync` the staged file or tree through the writer-metrics funnel.
    fn sync_staged(&self, sync: &PublishSync<'_>) -> Result<()> {
        let result = match &self.handle {
            Some(handle) => sync.sync(handle),
            None => sync_tree(&self.write, sync),
        };
        result.map_err(|e| {
            Error::from(e).context(format!(
                "cannot sync the new contents of {} before publishing it",
                self.dest.display()
            ))
        })
    }

    /// Apply the destination rules again, and return what is there.
    fn recheck(&self) -> Result<Option<fs::Metadata>> {
        let there = inspect(&self.dest, self.shape, self.overwrite, self.validator)?;
        match self.shape {
            Shape::File => self.refuse_being_input(there.as_ref())?,
            Shape::Dir => self.refuse_holding_input()?,
        }
        Ok(there)
    }

    /// Refuse a file destination that is the run's input, `there` being what
    /// is at the destination. The input is the pinned file, whatever its path
    /// leads to by now, so its path is not looked at. A second link to it is
    /// refused too, though the file would survive under the other one: the
    /// caller named the input as the output.
    fn refuse_being_input(&self, there: Option<&fs::Metadata>) -> Result<()> {
        let (Some(input), Some(there)) = (&self.input, there) else {
            return Ok(());
        };
        let same = match (identity_of(there), identity_of(&input.metadata()?)) {
            (Some(there), Some(input)) => there == input,
            // A platform without file identities pins a path, not a file.
            _ => crate::path_guard::same_file(input.path(), &self.dest)?,
        };
        if same {
            return Err(Error::invalid_argument(format!(
                "output '{}' aliases input '{}'",
                self.dest.display(),
                input.path().display()
            )));
        }
        Ok(())
    }

    /// Refuse while replacing a directory would delete the run's input
    /// (see [`crate::path_guard::replacing_dir_deletes`]).
    fn refuse_holding_input(&self) -> Result<()> {
        let Some(input) = &self.input else {
            return Ok(());
        };
        let file = input.metadata()?;
        let deletes = crate::path_guard::replacing_dir_deletes(&self.dest, input.path(), &file)
            .map_err(|e| {
                Error::from(e).context(format!(
                    "cannot check whether output {} holds the input {}",
                    self.dest.display(),
                    input.path().display()
                ))
            })?;
        if deletes {
            return Err(new_output_error(OutputError::HoldsInput {
                path: self.dest.clone(),
                input: input.path().to_path_buf(),
            }));
        }
        Ok(())
    }

    /// Whether `tree` holds a link to the run's input, so it is never
    /// removed; the caller keeps the tree when this cannot be answered.
    fn links_to_input(&self, tree: &Path) -> Result<bool> {
        let Some(input) = &self.input else {
            return Ok(false);
        };
        let file = input.metadata()?;
        Ok(crate::path_guard::tree_links_to(tree, &file)?)
    }

    fn identity(&self) -> Option<Identity> {
        fs::symlink_metadata(&self.write)
            .ok()
            .and_then(|meta| identity_of(&meta))
    }

    /// Put the new output at the destination. `use_backup` moves an existing
    /// destination aside first (directories and group members, which may
    /// need restoring); a lone file under `Replace` is replaced in one
    /// atomic rename instead, which no rollback can undo.
    ///
    /// `member` is this target's position in its group (0 for a lone
    /// output), which only a test's fault plan reads.
    #[cfg_attr(not(pbfhogg_test_hooks), allow(unused_variables))]
    fn install(
        &mut self,
        member: usize,
        use_backup: bool,
        faults: &Faults,
        metrics: &PublishSync<'_>,
    ) -> Result<()> {
        let identity = self.identity();
        let cross_mount = fault_is!(faults, PublishFault::CrossMount(member));
        match self.overwrite {
            Overwrite::Refuse => self.install_exclusive(member, identity, cross_mount, faults),
            Overwrite::Replace => {
                self.install_replacing(member, identity, use_backup, cross_mount, faults, metrics)
            }
        }
    }

    /// The error for a failed install syscall that no earlier arm
    /// classified. With a caller-chosen staging directory, `EXDEV` means
    /// the rename (or link) out of it into the destination's directory was
    /// refused as crossing a filesystem or mount boundary, which the
    /// construction check could not foresee (a filesystem refusing after
    /// the mount check, a mount table changed while the run worked): that
    /// is a staging-directory refusal, typed so a front end can say which
    /// setting caused it. Everything else, and `EXDEV` without a staging
    /// directory, is a plain publication failure. The three forward install
    /// syscalls come here, and the move into a backup when the backup lives
    /// in the staging directory ([`Staging::DirWithBackups`]); never a
    /// rollback, whose failure is reported with what it kept.
    fn install_refused(&self, e: io::Error) -> Error {
        match &self.staging_dir {
            Some(dir) if is_cross_device(&e) => new_output_error(OutputError::StagingDir {
                dir: dir.clone(),
                destination: self.dest.clone(),
                problem: StagingProblem::OtherMount,
                source: Some(e),
            }),
            _ => Error::from(e).context(format!("cannot publish {}", self.dest.display())),
        }
    }

    #[cfg_attr(not(pbfhogg_test_hooks), allow(unused_variables))]
    fn install_exclusive(
        &mut self,
        member: usize,
        identity: Option<Identity>,
        cross_mount: bool,
        faults: &Faults,
    ) -> Result<()> {
        let attempt = if fault_is!(faults, PublishFault::ForceLinkFallback) {
            Err(io::Error::from(io::ErrorKind::Unsupported))
        } else if cross_mount {
            Err(cross_mount_error())
        } else {
            rename_noreplace(&self.write, &self.dest)
        };
        match attempt {
            Ok(()) => {
                self.moved.new_at_dest = true;
                self.state = State::Installed {
                    displaced: Displaced::Nothing,
                    identity,
                };
                step!(faults, PublishStep::Installed(member));
                Ok(())
            }
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {
                Err(new_output_error(OutputError::Exists {
                    path: self.dest.clone(),
                }))
            }
            Err(e) if noreplace_unsupported(&e) => match self.shape {
                // No exclusive primitive for a directory: refuse rather than
                // let a plain rename replace an empty directory that is not
                // ours.
                Shape::Dir => Err(new_output_error(OutputError::ExclusivePublishUnsupported {
                    path: self.dest.clone(),
                    source: e,
                })),
                Shape::File => self.install_by_link(member, identity, cross_mount, faults),
            },
            Err(e) => Err(self.install_refused(e)),
        }
    }

    /// `link(2)` fails when the destination exists, so it is exclusive. It
    /// publishes at the moment it succeeds; removing the staging name after
    /// that is cleanup, never a publication failure.
    #[cfg_attr(not(pbfhogg_test_hooks), allow(unused_variables))]
    fn install_by_link(
        &mut self,
        member: usize,
        identity: Option<Identity>,
        cross_mount: bool,
        faults: &Faults,
    ) -> Result<()> {
        let attempt = if cross_mount {
            Err(cross_mount_error())
        } else {
            fs::hard_link(&self.write, &self.dest)
        };
        match attempt {
            Ok(()) => {
                self.moved.new_at_dest = true;
                self.state = State::Installed {
                    displaced: Displaced::Nothing,
                    identity,
                };
                self.linked = true;
                step!(faults, PublishStep::Linked(member));
                if fault_is!(faults, PublishFault::AfterLink) {
                    return Err(injected("after link"));
                }
                if fs::remove_file(&self.write).is_ok() {
                    step!(faults, PublishStep::StagingUnlinked(member));
                }
                Ok(())
            }
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {
                Err(new_output_error(OutputError::Exists {
                    path: self.dest.clone(),
                }))
            }
            // A link out of a staging directory refused as crossing a mount
            // is that directory's fault, not a filesystem without links:
            // checked before `link_unsupported`, which lists `EXDEV` for the
            // beside-the-destination case.
            Err(e) if self.staging_dir.is_some() && is_cross_device(&e) => {
                Err(self.install_refused(e))
            }
            Err(e) if link_unsupported(&e) => {
                Err(new_output_error(OutputError::ExclusivePublishUnsupported {
                    path: self.dest.clone(),
                    source: e,
                }))
            }
            Err(e) => Err(self.install_refused(e)),
        }
    }

    #[cfg_attr(not(pbfhogg_test_hooks), allow(unused_variables))]
    fn install_replacing(
        &mut self,
        member: usize,
        identity: Option<Identity>,
        use_backup: bool,
        cross_mount: bool,
        faults: &Faults,
        metrics: &PublishSync<'_>,
    ) -> Result<()> {
        let present = match self.shape {
            // The rules again: syncing what was staged can take long, and a
            // symlink or the run's own input may be there by now.
            Shape::File => self.recheck()?.is_some(),
            // Not here: the rules for a directory walk all of it.
            Shape::Dir => match fs::symlink_metadata(&self.dest) {
                Ok(_) => true,
                Err(e) if e.kind() == io::ErrorKind::NotFound => false,
                Err(e) => {
                    return Err(Error::from(e)
                        .context(format!("cannot inspect output {}", self.dest.display())));
                }
            },
        };
        let backup = if present && use_backup {
            Some(self.move_aside(member, faults, metrics)?)
        } else {
            None
        };
        let renamed = if cross_mount {
            Err(cross_mount_error())
        } else {
            fs::rename(&self.write, &self.dest)
        };
        if let Err(e) = renamed {
            if let Some(backup) = backup {
                self.state = State::BackedUp(backup);
            }
            return Err(self.install_refused(e));
        }
        self.moved.new_at_dest = true;
        let displaced = Displaced::after_rename(backup, present);
        self.state = State::Installed {
            displaced,
            identity,
        };
        step!(faults, PublishStep::Installed(member));
        Ok(())
    }

    /// Move the present destination into an exclusively reserved backup
    /// and make that durable, for a replacement that must stay reversible.
    #[cfg_attr(not(pbfhogg_test_hooks), allow(unused_variables))]
    fn move_aside(
        &mut self,
        member: usize,
        faults: &Faults,
        metrics: &PublishSync<'_>,
    ) -> Result<Backup> {
        // Beside the destination unless the caller put backups in its
        // staging directory (`Staging::DirWithBackups`): a backup can be
        // the only copy of the previous output, and a caller removes its
        // staging directory wholesale, so only a caller that accepted
        // losing it there gets it there.
        let container = reserve(&self.dest, self.backup_dir.as_deref(), "backup", |path| {
            fs::create_dir(path)
        })?;
        step!(faults, PublishStep::BackupReserved(member));
        let entry = container.join(self.dest.file_name().unwrap_or_default());
        let moved = if fault_is!(faults, PublishFault::MoveAside) {
            Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                "injected move-aside fault",
            ))
        } else if fault_is!(faults, PublishFault::MoveAsideCrossMount) {
            Err(cross_mount_error())
        } else {
            fs::rename(&self.dest, &entry)
        };
        if let Err(e) = moved {
            match fs::remove_dir(&container) {
                Ok(()) => step!(faults, PublishStep::BackupRemoved(member)),
                Err(e) => self.pending.push(format!(
                    "could not remove the empty backup directory {} after moving {} aside \
                         failed: {e}; it can be deleted by hand",
                    container.display(),
                    self.dest.display()
                )),
            }
            // A move into a backup in the staging directory crosses from
            // the destination's directory into it, so a refusal across
            // mounts there is the staging directory's, typed as at
            // install, whether or not the empty container went.
            if self.backup_dir.is_some() && is_cross_device(&e) {
                return Err(self.install_refused(e));
            }
            return Err(Error::from(e).context(format!(
                "cannot move existing output {} aside",
                self.dest.display()
            )));
        }
        self.moved.aside = true;
        self.state = State::BackedUp(Backup { container, entry });
        step!(faults, PublishStep::MovedAside(member));
        if fault_is!(faults, PublishFault::AfterBackup) {
            return Err(injected("after backup"));
        }
        // The backup is the previous output's only name from here until
        // the new output is in place, so it is made durable before
        // anything relies on it: the entry inside its container, then
        // the container's link in the staging directory when it lives
        // there, then the vacated name in the destination's directory
        // (the container's link too when it lives beside the
        // destination). Each step needs the one before, so the first
        // failure stops the chain; it is an install failure, and the
        // rollback restores.
        if let State::BackedUp(backup) = &self.state {
            let synced = if fault_is!(faults, PublishFault::BackupSync) {
                Err(io::Error::new(
                    io::ErrorKind::StorageFull,
                    "injected backup sync fault",
                ))
            } else {
                sync_dir(&backup.container, metrics)
                    .and_then(|()| match self.backup_dir.as_deref() {
                        Some(_) if fault_is!(faults, PublishFault::BackupLinkSync) => {
                            Err(io::Error::new(
                                io::ErrorKind::StorageFull,
                                "injected backup link sync fault",
                            ))
                        }
                        Some(dir) => sync_dir(dir, metrics),
                        None => Ok(()),
                    })
                    .and_then(|()| sync_dir(parent_dir(&self.dest), metrics))
            };
            synced.map_err(|e| {
                Error::from(e).context(format!(
                    "cannot make the backup of {} durable before replacing it",
                    self.dest.display()
                ))
            })?;
            step!(faults, PublishStep::BackupSynced(member));
        }
        match std::mem::replace(&mut self.state, State::Staged) {
            State::BackedUp(backup) => Ok(backup),
            other => {
                self.state = other;
                Err(Error::internal("output backup state lost"))
            }
        }
    }

    /// Undo this member's installation. `Some` describes what could not be
    /// undone; whatever it names is left in place, never deleted.
    ///
    /// `member` is this target's position in its group, for the steps it
    /// announces.
    fn rollback(&mut self, member: usize, faults: &Faults) -> Option<String> {
        let fail_restore = fault_is!(faults, PublishFault::Restore);
        match std::mem::replace(&mut self.state, State::Staged) {
            State::Staged => None,
            State::Committed => {
                self.state = State::Committed;
                None
            }
            State::BackedUp(backup) => {
                let dest_free = matches!(
                    fs::symlink_metadata(&self.dest),
                    Err(ref e) if e.kind() == io::ErrorKind::NotFound
                );
                if !fail_restore && dest_free && self.restore(member, &backup, faults) {
                    self.remove_empty_backup(member, &backup, faults);
                    None
                } else {
                    Some(self.keep_backed_up(backup))
                }
            }
            // Irreversible: the new output stays, and publication reports it
            // (after syncing, so the report can say whether it is durable).
            State::Installed {
                displaced: Displaced::Unbacked,
                identity,
            } => {
                self.state = State::Installed {
                    displaced: Displaced::Unbacked,
                    identity,
                };
                None
            }
            State::Installed {
                displaced,
                identity,
            } => {
                let backup = match displaced {
                    Displaced::Backup(backup) => Some(backup),
                    Displaced::Nothing | Displaced::Unbacked => None,
                };
                let ours = match fs::symlink_metadata(&self.dest) {
                    Ok(meta) => {
                        !meta.file_type().is_symlink()
                            && (identity.is_none() || identity_of(&meta) == identity)
                    }
                    Err(_) => false,
                };
                let undone = if !fail_restore && ours {
                    self.uninstall(member, backup.as_ref(), faults)
                } else {
                    Undone::Not
                };
                match undone {
                    Undone::Fully => {
                        if let Some(backup) = backup {
                            self.remove_empty_backup(member, &backup, faults);
                        }
                        None
                    }
                    // The new output is back in staging and the destination
                    // is empty: the state is a backed-up one again, whose
                    // backup holds the only copy of the previous output.
                    Undone::TakenOut => backup.map(|backup| self.keep_backed_up(backup)),
                    Undone::Not => {
                        let note = match &backup {
                            Some(backup) => format!(
                                "{}: the new output could not be rolled back; the previous \
                                 output is kept at {}",
                                self.dest.display(),
                                backup.entry.display()
                            ),
                            None => format!(
                                "{}: the new output could not be removed and remains in place",
                                self.dest.display()
                            ),
                        };
                        self.state = State::Installed {
                            displaced: backup.map_or(Displaced::Nothing, Displaced::Backup),
                            identity,
                        };
                        Some(note)
                    }
                }
            }
        }
    }

    /// Record a previous output that could not be put back: the target stays
    /// backed up, and the note names where the previous output is kept.
    fn keep_backed_up(&mut self, backup: Backup) -> String {
        let note = format!(
            "{}: the previous output could not be restored and is kept at {}",
            self.dest.display(),
            backup.entry.display()
        );
        self.state = State::BackedUp(backup);
        note
    }

    /// Rename the previous output back to the destination.
    #[cfg_attr(not(pbfhogg_test_hooks), allow(unused_variables))]
    fn restore(&mut self, member: usize, backup: &Backup, faults: &Faults) -> bool {
        let restored = !fault_is!(faults, PublishFault::RestoreRename)
            && fs::rename(&backup.entry, &self.dest).is_ok();
        if restored {
            // A file's restore renames over the new generation.
            self.moved.put_back = true;
            self.moved.new_at_dest = false;
            step!(faults, PublishStep::Restored(member));
        }
        restored
    }

    /// Take our output back out of the destination and put the backup (if
    /// any) back. The new output returns to the staging area, where Drop
    /// removes it. A file with a backup is restored by one rename over the
    /// new file, so it is never taken out without being restored; a
    /// directory is renamed back into staging first, so it can be taken
    /// out and its previous generation still fail to come back.
    #[cfg_attr(not(pbfhogg_test_hooks), allow(unused_variables))]
    fn uninstall(&mut self, member: usize, backup: Option<&Backup>, faults: &Faults) -> Undone {
        let taken_out = match (self.shape, backup) {
            (Shape::File, Some(_)) => false,
            (Shape::Dir, _) => fs::rename(&self.dest, &self.write).is_ok(),
            (Shape::File, None) => fs::remove_file(&self.dest).is_ok(),
        };
        if taken_out {
            self.moved.new_at_dest = false;
            step!(faults, PublishStep::Uninstalled(member));
        }
        match backup {
            None if taken_out => Undone::Fully,
            None => Undone::Not,
            Some(backup) if self.shape == Shape::File || taken_out => {
                if self.restore(member, backup, faults) {
                    Undone::Fully
                } else if taken_out {
                    Undone::TakenOut
                } else {
                    Undone::Not
                }
            }
            Some(_) => Undone::Not,
        }
    }

    /// Remove a backup container that a restore just emptied.
    #[cfg_attr(not(pbfhogg_test_hooks), allow(unused_variables))]
    fn remove_empty_backup(&mut self, member: usize, backup: &Backup, faults: &Faults) {
        match fs::remove_dir(&backup.container) {
            Ok(()) => step!(faults, PublishStep::BackupRemoved(member)),
            Err(e) => self.pending.push(format!(
                "{} was restored, but removing its emptied backup directory {} failed: {e}; it \
                 can be deleted by hand",
                self.dest.display(),
                backup.container.display()
            )),
        }
    }

    /// Mark published and drop what publication no longer needs.
    ///
    /// With `remove_backup` false (the parent sync failed, so the
    /// replacement is not known to be durable) a backup is kept and its
    /// container returned. With it true the backup is removed, unless the
    /// walk before the recursive removal finds something pbfhogg never
    /// deletes, or cannot complete: then it is kept and reported. Cleanup is
    /// best effort: the output is already in place, so trouble is recorded
    /// for the warning, never returned as an error.
    #[cfg_attr(not(pbfhogg_test_hooks), allow(unused_variables))]
    fn commit(&mut self, member: usize, remove_backup: bool, faults: &Faults) -> Option<PathBuf> {
        let mut kept = None;
        if let State::Installed {
            displaced: Displaced::Backup(backup),
            ..
        } = std::mem::replace(&mut self.state, State::Committed)
        {
            if remove_backup {
                self.remove_backup(member, &backup, faults);
            } else {
                kept = Some(backup.container);
            }
        }
        if self.shape == Shape::Dir {
            match fs::remove_dir(&self.staging) {
                Ok(()) => step!(faults, PublishStep::StagingRemoved(member)),
                Err(e) => self.pending.push(format!(
                    "{} was published, but removing its staging directory {} failed: {e}; it \
                     can be deleted by hand",
                    self.dest.display(),
                    self.staging.display()
                )),
            }
        }
        kept
    }

    #[cfg_attr(not(pbfhogg_test_hooks), allow(unused_variables))]
    fn remove_backup(&mut self, member: usize, backup: &Backup, faults: &Faults) {
        match crate::scratch::protected_entries(&backup.container) {
            Ok(found) if found.is_empty() => {}
            Ok(found) => {
                self.pending.push(format!(
                    "{} was published; the backup of the previous output at {} is kept because \
                     it holds {}, which pbfhogg never deletes. Check it{}, then remove it yourself",
                    self.dest.display(),
                    backup.container.display(),
                    joined_paths(&found.paths(&backup.container)),
                    unmount_first(&found)
                ));
                return;
            }
            Err(e) => {
                self.pending.push(format!(
                    "{} was published; the backup of the previous output at {} is kept because \
                     what it holds could not be checked ({e}). Check it, and that nothing in it \
                     is mounted, then remove it yourself",
                    self.dest.display(),
                    backup.container.display()
                ));
                return;
            }
        }
        // The input's other links were checked before the swap, but a link
        // count can go stale; a backup holding any link to it is kept.
        match self.links_to_input(&backup.container) {
            Ok(false) => {}
            Ok(true) => {
                self.pending.push(format!(
                    "{} was published; the backup of the previous output at {} is kept because \
                     it holds a link to the run's input. Check it, then remove it yourself",
                    self.dest.display(),
                    backup.container.display()
                ));
                return;
            }
            Err(e) => {
                self.pending.push(format!(
                    "{} was published; the backup of the previous output at {} is kept because \
                     whether it holds the run's input could not be checked ({e}). Check it, \
                     then remove it yourself",
                    self.dest.display(),
                    backup.container.display()
                ));
                return;
            }
        }
        let removed = if fault_is!(faults, PublishFault::BackupRemoval) {
            Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                "injected backup removal fault",
            ))
        } else {
            fs::remove_dir_all(&backup.container)
        };
        // A removal killed or failing partway leaves a backup holding only
        // what was not yet removed; it creates no name anywhere, so that
        // state needs no step of its own.
        match removed {
            Ok(()) => step!(faults, PublishStep::BackupRemoved(member)),
            Err(e) => self.pending.push(format!(
                "{} was published, but removing the backup of the previous output at {} \
                 failed: {e}; the cleanup is incomplete and what is left there can be \
                 deleted by hand",
                self.dest.display(),
                backup.container.display()
            )),
        }
    }

    /// Remove an unpublished directory output's staging container, unless
    /// something pbfhogg never deletes ended up inside it (or the check
    /// cannot complete): then it is kept and reported.
    fn drop_dir_staging(&mut self) {
        match crate::scratch::protected_entries(&self.staging) {
            Ok(found) if found.is_empty() => {}
            Ok(found) => {
                self.pending.push(format!(
                    "{} was not published; its staging directory {} is kept because it holds {}, \
                     which pbfhogg never deletes. Check it{}",
                    self.dest.display(),
                    self.staging.display(),
                    joined_paths(&found.paths(&self.staging)),
                    unmount_first(&found)
                ));
                return;
            }
            Err(e) => {
                self.pending.push(format!(
                    "{} was not published; its staging directory {} is kept because what it \
                     holds could not be checked ({e})",
                    self.dest.display(),
                    self.staging.display()
                ));
                return;
            }
        }
        let staging = self.staging.clone();
        self.remove_or_note(fs::remove_dir_all(&staging), &staging);
    }

    fn remove_or_note(&mut self, removed: io::Result<()>, path: &Path) {
        if let Err(e) = removed
            && e.kind() != io::ErrorKind::NotFound
        {
            self.pending.push(format!(
                "could not remove the staging entry {} of output {}: {e}; it can be deleted by \
                 hand",
                path.display(),
                self.dest.display()
            ));
        }
    }
}

/// Report cleanup trouble. This runs from destructors, during unwinding
/// too; `Diagnostics::emit` contains a panicking sink, so a sink panic here
/// cannot become a second panic that aborts the process.
fn emit_cleanup(diagnostics: &Diagnostics, message: &str) {
    diagnostics.emit(
        crate::host::EventKind::Warning,
        "output.cleanup",
        format_args!("{message}"),
    );
}

impl Drop for Target {
    fn drop(&mut self) {
        match self.state {
            // Only ever the staging entry this run reserved. A backup is a
            // separate `.pbfhogg-backup-*` entry (wherever `Staging` put it,
            // never inside the staging container) and is never touched here:
            // after a failed restore it may be the only copy of the old
            // output.
            //
            // A directory's staging container holds this run's new
            // generation (or nothing, once it was moved into place); it is
            // removed whole in every state but `Committed`, after the same
            // check that guards every recursive removal.
            State::Staged | State::BackedUp(_) | State::Installed { .. } => match self.shape {
                Shape::Dir => self.drop_dir_staging(),
                // After a plain rename the staging name is gone (the removal
                // finds nothing, which is not reported); it is still there
                // after a link install (removing that name leaves the
                // published output intact) and after a failed install.
                Shape::File => {
                    let write = self.write.clone();
                    self.remove_or_note(fs::remove_file(&write), &write);
                }
            },
            // A link-installed file whose staging name could not be unlinked
            // at publication gets one more try here.
            State::Committed => {
                if self.linked {
                    let write = self.write.clone();
                    self.remove_or_note(fs::remove_file(&write), &write);
                }
            }
        }
        for message in std::mem::take(&mut self.pending) {
            emit_cleanup(&self.diagnostics, &message);
        }
    }
}

/// What an authorized publication came to once every member was in place.
#[must_use]
enum Installed {
    Synced,
    /// Syncing a directory that the publication changed failed; the fields are
    /// those of [`OutputError::Unsynced`].
    Unsynced {
        path: PathBuf,
        source: io::Error,
        kept: Vec<PathBuf>,
        kept_synced: bool,
    },
}

impl Installed {
    /// The outcome for the caller. `result` says what the output holds, which is
    /// as true of one that was not synced, so the error takes it along.
    fn with<T: Send + Sync + 'static>(self, result: T) -> Result<T> {
        match self {
            Self::Synced => Ok(result),
            Self::Unsynced {
                path,
                source,
                kept,
                kept_synced,
            } => Err(new_output_error(OutputError::Unsynced {
                path,
                source,
                kept,
                kept_synced,
                result: Box::new(result),
            })),
        }
    }
}

/// Admit, decide and execute one publication unit: the one publication
/// routine behind every shape (Decision B of the library harness design,
/// ADR-0017 and ADR-0019).
///
/// 1. The test-only checkpoint hook runs outside every lock.
/// 2. A publication attempted from a callback of one this thread is already
///    executing (a hook, the sink, a step observer) is refused, never
///    waited on: the execution lock is not reentrant.
/// 3. The invocation's execution lock is taken and held through the row's
///    finalization, so ordinal order is execution order.
/// 4. Readiness is checked (filesystem reads, outside the log's lock), then
///    the decision is made under the log's lock: a tripped token refuses
///    (`Cancelled`), a readiness failure refuses with its error, anything
///    else authorizes. A unit `cancel` decided while this waited stays
///    decided.
/// 5. An authorized publication runs to completion with unwinding caught,
///    its members' effects are written into its row, and only then is the
///    execution lock released and an unwind resumed (so the targets' cleanup
///    still runs while unwinding, as before).
fn publish_unit(
    targets: &mut [Target],
    invocation: &crate::host::Recorder,
    unit: &Enlisted,
) -> Result<Installed> {
    use crate::publication::{Decided, Decision};
    invocation.checkpoint_hook();
    {
        let mut log = invocation.log();
        if log.reentered() {
            let decided = log.decide(unit.unit, Decision::RefusedError);
            drop(log);
            return Err(match decided {
                Decided::Earlier(Decision::RefusedCancelled)
                | Decided::Now {
                    decision: Decision::RefusedCancelled,
                    ..
                } => crate::error::new_cancelled(),
                _ => Error::invalid_argument(
                    "an output was published from a callback of a publication in progress \
                     under the same invocation (a before_publish hook, the instrument sink or \
                     a step observer); publication cannot be re-entered",
                ),
            });
        }
    }
    let exclusive = invocation.publication_lock();
    let ready = targets.iter().try_for_each(Target::check_ready);
    let decided = {
        let mut log = invocation.log();
        let decision = if invocation.is_cancelled() {
            Decision::RefusedCancelled
        } else if ready.is_err() {
            Decision::RefusedError
        } else {
            Decision::Authorized
        };
        log.decide(unit.unit, decision)
    };
    let ordinal = match decided {
        Decided::Now {
            decision: Decision::Authorized,
            ordinal,
        } => ordinal,
        Decided::Now {
            decision: Decision::RefusedCancelled,
            ..
        }
        | Decided::Earlier(Decision::RefusedCancelled) => {
            return Err(crate::error::new_cancelled());
        }
        Decided::Now {
            decision: Decision::RefusedError,
            ..
        } => {
            return Err(ready.err().unwrap_or_else(|| {
                Error::internal("an output that was ready was refused as not ready")
            }));
        }
        Decided::Earlier(_) => {
            return Err(Error::internal("an output's publication was decided twice"));
        }
    };
    let faults = Faults::of(invocation);
    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        execute(targets, &faults, invocation)
    }));
    invocation
        .log()
        .finish(ordinal, targets.iter().map(Target::effect));
    drop(exclusive);
    match result {
        Ok(result) => result,
        Err(payload) => std::panic::resume_unwind(payload),
    }
}

/// A unit enlisted in its invocation's publication log, held by the bound
/// owner (never by a writer or a set member). Dropping it decides the unit
/// if it is still pending: `RefusedCancelled` once the token is tripped,
/// `RefusedError` otherwise. A unit already decided is left as it was.
#[derive(Debug)]
struct Enlisted {
    /// The unit's permit: its drop decides the unit, so it records outside
    /// any call. Retired only after `Drop::drop` has decided.
    permit: crate::host::Permit,
    unit: u64,
}

impl Enlisted {
    /// The permit first, then the registration, then the guard at once:
    /// nothing that can unwind runs between enlisting the unit and owning
    /// its abandonment.
    fn new(invocation: &crate::host::Recorder, destinations: Vec<PathBuf>) -> Self {
        let permit = invocation.permit();
        let unit = permit.log().enlist(destinations);
        Self { permit, unit }
    }
}

impl Drop for Enlisted {
    fn drop(&mut self) {
        use crate::publication::Decision;
        let mut log = self.permit.log();
        // Read under the log's lock, where `cancel` trips it.
        let decision = if self.permit.is_cancelled() {
            Decision::RefusedCancelled
        } else {
            Decision::RefusedError
        };
        let _ = log.decide(self.unit, decision);
    }
}

/// Install every member, rolling back on the first failure, then commit and
/// sync: an authorized publication's execution. Every sync records into the
/// publishing invocation's writer set, and the span's markers go to its sink.
fn execute(
    targets: &mut [Target],
    faults: &Faults,
    invocation: &crate::host::Recorder,
) -> Result<Installed> {
    let sync = PublishSync::new(invocation);
    let metrics = &sync;
    // The caller's timers stop here: the work is done, and what follows is
    // durability and publication.
    for target in targets.iter_mut() {
        for Hook(hook) in std::mem::take(&mut target.hooks) {
            hook();
        }
    }
    let _span = PublishSpan::start(invocation, &sync);
    for target in targets.iter() {
        // Again after the hooks: a hook is caller code and may have failed
        // a session (a write after the end of stream, say). A failure on
        // another thread after this point wrote nothing (a finished writer
        // holds no file), so it cannot change what is installed.
        target.check_ready()?;
        target.recheck()?;
    }
    // Make every new generation durable before it replaces anything, so a
    // delayed write error stops the publication instead of surfacing after
    // the previous output is gone. Staged buffered writers can start data
    // writeback during streaming. This checked sync on the reserved file
    // descriptor establishes durability before install.
    for target in targets.iter() {
        target.sync_staged(metrics)?;
    }
    step!(faults, PublishStep::StagedSynced);
    if fault_is!(faults, PublishFault::BeforeInstall) {
        return Err(injected("before install"));
    }
    let group = targets.len() > 1;
    for i in 0..targets.len() {
        let use_backup = group || targets[i].shape == Shape::Dir;
        let mut result = targets[i].install(i, use_backup, faults, metrics);
        if result.is_ok() && fault_is!(faults, PublishFault::AfterInstalled(i)) {
            result = Err(injected("after a member was installed"));
        }
        if let Err(error) = result {
            let touched = &mut targets[..=i];
            let mut unresolved: Vec<String> = touched
                .iter_mut()
                .enumerate()
                .rev()
                .filter_map(|(member, target)| target.rollback(member, faults))
                .collect();
            let failed = sync_after_rollback(touched, metrics);
            // An irreversible installation is kept, and is reported as what
            // the rollback could not undo.
            for target in touched.iter().rev() {
                if let State::Installed {
                    displaced: Displaced::Unbacked,
                    ..
                } = target.state
                {
                    unresolved.push(kept_irreversible(target, &failed));
                }
            }
            if unresolved.is_empty() {
                return Err(error);
            }
            return Err(new_output_error(OutputError::RollbackIncomplete {
                unresolved,
                source: error,
            }));
        }
    }
    // The renames are done and stay done; a sync failure only means their
    // durability is unconfirmed, and says so. Every parent is attempted, and
    // the first failure is the one reported. Backups are removed only once
    // every parent is durable: until then a backup may be the only copy that
    // is, so on a failure every one is kept and named.
    let mut unsynced: Option<(PathBuf, io::Error)> = None;
    for dir in changed_dirs(targets) {
        let result = if fault_is!(faults, PublishFault::DirSync) {
            Err(io::Error::new(
                io::ErrorKind::StorageFull,
                "injected directory sync fault",
            ))
        } else {
            sync_dir(&dir, metrics)
        };
        if let Err(source) = result
            && unsynced.is_none()
        {
            let dest = targets
                .iter()
                .find(|target| parent_dir(&target.dest) == dir || target.source_dir == dir)
                .map_or_else(|| dir.clone(), |target| target.dest.clone());
            unsynced = Some((dest, source));
        }
    }
    step!(faults, PublishStep::DirsSynced);
    let remove_backups = unsynced.is_none();
    let mut kept = Vec::new();
    for (member, target) in targets.iter_mut().enumerate() {
        kept.extend(target.commit(member, remove_backups, faults));
    }
    let Some((path, source)) = unsynced else {
        return Ok(Installed::Synced);
    };
    let mut kept_synced = true;
    for container in &kept {
        kept_synced &= sync_dir(container, metrics).is_ok();
    }
    // Cleanup warnings are emitted when the targets drop, after all of this.
    Ok(Installed::Unsynced {
        path,
        source,
        kept,
        kept_synced,
    })
}

/// Best effort after a rollback: the restored names are visible now; syncing
/// their directories, and first every backup a failed restore kept (its
/// container, then the directory holding the container, which for a
/// directory output's backup in the staging directory is no changed
/// directory at all), is all
/// that can be done for their durability on an error path. Every sync is
/// attempted whatever the others answer; nothing renames in between, so a
/// directory synced for a backup is not synced again.
///
/// Returns the directories whose sync failed, which a kept irreversible
/// installation needs to say whether it is durable.
fn sync_after_rollback(touched: &[Target], metrics: &PublishSync<'_>) -> Vec<(PathBuf, io::Error)> {
    let mut synced: Vec<PathBuf> = Vec::new();
    let mut failed = Vec::new();
    for target in touched {
        if let State::BackedUp(backup)
        | State::Installed {
            displaced: Displaced::Backup(backup),
            ..
        } = &target.state
        {
            drop(sync_dir(&backup.container, metrics));
            let holder = parent_dir(&backup.container).to_path_buf();
            if !synced.contains(&holder) {
                if let Err(e) = sync_dir(&holder, metrics) {
                    failed.push((holder.clone(), e));
                }
                synced.push(holder);
            }
        }
    }
    for dir in changed_dirs(touched) {
        if !synced.contains(&dir)
            && let Err(e) = sync_dir(&dir, metrics)
        {
            failed.push((dir, e));
        }
    }
    failed
}

/// The report for a lone file whose replacement could not be undone: the
/// rename over the previous output was irreversible, so the new output was
/// kept, as durable as a successful publication unless a directory it
/// changed failed to sync (`failed`, from [`sync_after_rollback`]).
fn kept_irreversible(target: &Target, failed: &[(PathBuf, io::Error)]) -> String {
    let mut note = format!(
        "{}: the previous output was replaced in one rename, without a backup, and cannot be \
         restored; the new output remains published",
        target.dest.display()
    );
    let mine = failed
        .iter()
        .find(|(dir, _)| dir == parent_dir(&target.dest) || *dir == target.source_dir);
    if let Some((dir, e)) = mine {
        note.push_str(&format!(
            ", but its durability across a crash is unconfirmed: syncing {} failed: {e}",
            dir.display()
        ));
    }
    note
}

/// Every directory installing `targets` changes, each once, in order: each
/// destination's directory, and the directory its new generation was renamed
/// out of (the staging file's directory, which a staging directory makes a
/// different one, or a directory output's staging container). A rename
/// changes both directories, and only syncing each one makes its change
/// durable; syncing an ancestor does not.
fn changed_dirs(targets: &[Target]) -> Vec<PathBuf> {
    let mut dirs: Vec<PathBuf> = Vec::new();
    for target in targets {
        for dir in [parent_dir(&target.dest), target.source_dir.as_path()] {
            if !dirs.iter().any(|seen| seen == dir) {
                dirs.push(dir.to_path_buf());
            }
        }
    }
    dirs
}

#[cfg(unix)]
fn sync_dir(dir: &Path, sync: &PublishSync<'_>) -> io::Result<()> {
    sync.sync(&fs::File::open(dir)?)
}

/// Sync every regular file under `dir`, then every directory, the root
/// last.
fn sync_tree(dir: &Path, metrics: &PublishSync<'_>) -> io::Result<()> {
    for entry in fs::read_dir(dir)? {
        let entry = entry?;
        let kind = entry.file_type()?;
        if kind.is_dir() {
            sync_tree(&entry.path(), metrics)?;
        } else if kind.is_file() {
            metrics.sync(&fs::File::open(entry.path())?)?;
        }
    }
    sync_dir(dir, metrics)
}
#[cfg(not(unix))]
fn sync_dir(_dir: &Path, _sync: &PublishSync<'_>) -> io::Result<()> {
    Ok(())
}

// ---------------------------------------------------------------------------
// Public shapes
// ---------------------------------------------------------------------------

/// One output file.
///
/// Construct it before any work: [`Output::new`] applies the destination
/// rules and reserves the staging file. An `Output` is bound to no
/// invocation; [`bind`](Self::bind) it to one, which enlists it in that
/// invocation's publication log, and write and publish the
/// [`BoundOutput`]. Library command entry points take an `Output` (bound to
/// the host's invocation at entry) or a `BoundOutput` (refused unless bound
/// to the host's invocation) and publish it themselves once they have
/// succeeded.
///
/// # The contract
///
/// - **Nothing is written under the destination's name until the run has
///   succeeded.** Constructing an output reserves a hidden staging entry
///   (`.pbfhogg-tmp-<pid>-<n>.<name>`) in the destination's directory, or in
///   a caller-chosen staging directory ([`Output::with_staging`]); the
///   command writes there, and [`BoundOutput::publish`] renames it into
///   place after the final flush and every post-write check. Dropping an
///   output without publishing removes the staging entry, so a failed,
///   cancelled, panicking or dropped run leaves nothing at the destination
///   and leaves a pre-existing destination byte-identical. A run cancelled
///   before [`BoundOutput::publish`] decides is refused there; once
///   publication has decided it completes (ADR-0019).
/// - **An output is bound to one invocation before work, for good.**
///   [`Output::bind`] (and [`OutputDir::bind`], [`OutputSet::bind`])
///   consumes the unbound value and enlists it as pending in the
///   invocation's publication log ([`Publication`](crate::Publication)): the invocation
///   then owes it exactly one decision, made by its publication, by
///   [`Invocation::cancel`](crate::host::Invocation::cancel), or by the
///   bound owner being dropped undecided. Writing and publishing happen only
///   on the bound value, under that invocation. Publications of one
///   invocation are admitted one at a time through completion, so their
///   ordinals are their execution order, and each row records what it did
///   to every destination (an [`Effect`](crate::publication::Effect)),
///   observed from the renames and removals it made. A process ended without unwinding
///   (SIGKILL, the OOM killer, power loss, the CLI's second interrupt) skips
///   the cleanup and can leave a hidden `.pbfhogg-tmp-*` entry (in the
///   staging directory, when there is one), never a partial file under the
///   name the caller chose. Ended inside publication, it can also leave
///   `.pbfhogg-backup-*` entries beside the destinations (in the staging
///   directory under [`Staging::DirWithBackups`]; empty, holding the
///   previous output whole, or holding part of it when the end came while a
///   backup was being removed), and each destination holds its previous
///   output, its whole new one, or, while a backed-up destination is between
///   its two renames, nothing, with the previous output in its backup. A
///   group is not all-or-nothing across such an end. At each step a
///   publication announces to a test (`PublishStep`) the names are exactly
///   what the steps so far describe; between two steps the only operation
///   that leaves an intermediate state is a backup's recursive removal,
///   which deletes only inside that backup.
/// - **An existing destination is refused unless the caller asked to replace
///   it** ([`Overwrite::Replace`]). The check runs at construction, which a
///   caller does before handing the output to a command, so a refusal costs
///   no work. Under [`Overwrite::Refuse`] publication itself is exclusive as
///   well: a destination that appeared while the command ran is not
///   replaced, and a filesystem that cannot publish exclusively is reported
///   ([`OutputError::ExclusivePublishUnsupported`]) rather than raced.
/// - **A symlink is never an output path**, whatever the overwrite intent:
///   renaming over it would silently turn the caller's link into a regular
///   file. The error names the link and its target.
/// - **The destination must be of the right kind.** A file output refuses an
///   existing directory or special file (renaming over `/dev/null` would
///   replace the device node), a directory output refuses an existing
///   non-directory or mount point, even under [`Overwrite::Replace`].
/// - **Nothing pbfhogg never deletes is deleted by publication.** A
///   destination named like, or inside, a staging entry, a backup or a run
///   directory is refused ([`OutputError::ReservedName`]). A directory to be
///   replaced is walked first, and one that holds any of those names
///   anywhere inside it is refused ([`OutputError::HoldsLeftovers`]); only an
///   index's `.buckets-level*` scratch trees may go with it. The same walk
///   runs before a replaced output's backup or a directory output's staging
///   is removed recursively, and what it finds is kept and reported.
/// - **Only a finished writing session is published.** Every output is
///   written through [`BoundOutput::writer`], [`BoundOutput::pbf_writer`] or
///   [`BoundOutputDir::writer`]; publication refuses an output nobody wrote, or
///   whose writer was not finished or failed ([`OutputError::Unfinished`]).
/// - **Trouble that does not fail the run is reported, never dropped.** Every
///   output is constructed with a [`Diagnostics`]; cleanup that fails, and
///   anything kept back from cleanup, becomes an `output.cleanup` warning,
///   delivered while a panic unwinds too. A sink that panicked earlier has
///   been switched off ([`Diagnostics::sink_failed`]) and gets nothing more.
///
/// The staging and backup names, which an external tool may delete, and the
/// guarantee a caller-chosen staging directory gives a caller that removes
/// it after a killed run, are defined in `docs/cli/commands.md`,
/// "Staging directory" and "Names pbfhogg leaves behind". A backup stays
/// beside its destination unless the caller chose
/// [`Staging::DirWithBackups`], accepting that removing its staging
/// directory removes any previous output kept there.
/// Durability and timing are decided in ADR-0017: writers finish their files,
/// publication syncs them, and `PUBLISH_START`/`PUBLISH_END` bracket it.
///
/// # Concurrency
///
/// Under `Refuse` the guarantee holds against concurrent processes: the
/// final step is `renameat2(RENAME_NOREPLACE)` or, for files where that is
/// unavailable, `link(2)`, both of which fail rather than replace. Under
/// `Replace` a file's destination is re-inspected after the staged file has
/// been synced, immediately before the rename; a directory's, which takes a
/// walk of its tree, before the staged tree is synced;
/// another process mutating the destination entry in the instant between
/// that inspection and the rename is outside the contract (the rename never
/// follows a link, so nothing is written through one), and so is another
/// process creating entries inside a directory destination while it is being
/// published: the walks before a recursive removal narrow that window, they
/// do not close it. Nothing here makes a group of outputs visible to readers
/// atomically.
///
/// # Shapes
///
/// [`Output`] is one file, [`OutputDir`] one directory (the geocode index),
/// [`OutputSet`] a group of files published together (`extract --config`).
/// A group publishes all or nothing as far as failures allow: if a member
/// fails to install, members already installed are rolled back, and a
/// rollback step that cannot complete keeps the previous output in a
/// `.pbfhogg-backup-*` entry (a sibling, or in the staging directory under
/// [`Staging::DirWithBackups`]) and says so in the error. A lone file
/// replacing an existing one has no backup, so its rename is irreversible:
/// a failure after it keeps the new output and reports it as not undone.
#[derive(Debug)]
pub struct Output {
    target: Target,
}

impl Output {
    /// Check `destination` against the output rules and reserve its staging
    /// file. `diagnostics` receives the `output.cleanup` warnings: cleanup
    /// that failed, and anything kept back from cleanup.
    ///
    /// # Errors
    /// [`OutputError::Exists`] for an existing destination under
    /// [`Overwrite::Refuse`]; [`OutputError::Symlink`] for a symlink;
    /// [`OutputError::NotAFile`] for a directory or special file;
    /// [`OutputError::InvalidPath`] for a path that names no file;
    /// [`OutputError::ReservedName`] for a path named like, or inside, an
    /// entry pbfhogg leaves behind; an I/O error if the staging file cannot
    /// be created (the directory is missing or not writable).
    pub fn new(
        destination: impl AsRef<Path>,
        overwrite: Overwrite,
        diagnostics: &Diagnostics,
    ) -> Result<Self> {
        Self::with_staging(destination, overwrite, Staging::Beside, diagnostics)
    }

    /// [`Output::new`], with the staging file reserved where `staging`
    /// says. A caller that owns a private staging directory can remove it
    /// whole once every process using it has stopped, so a run killed
    /// outright leaves no staging where its destination is. A lone file
    /// never has a backup (replacing an existing file is one irreversible
    /// rename); as a member of an [`OutputSet`] it does, placed
    /// by `staging` too.
    ///
    /// # Errors
    /// As [`Output::new`], plus [`OutputError::StagingDir`] when the staging
    /// directory is missing, is not a directory, is on another mount than
    /// the destination's directory, or is or holds the destination's
    /// directory; an I/O error when either directory cannot be inspected or
    /// the destination's directory is not writable.
    pub fn with_staging(
        destination: impl AsRef<Path>,
        overwrite: Overwrite,
        staging: Staging<'_>,
        diagnostics: &Diagnostics,
    ) -> Result<Self> {
        Ok(Self {
            target: Target::prepare(
                destination.as_ref(),
                Shape::File,
                overwrite,
                None,
                staging,
                diagnostics,
            )?,
        })
    }

    /// The path the caller named, for messages and identity checks. Never
    /// write here.
    #[must_use]
    pub fn destination(&self) -> &Path {
        &self.target.dest
    }

    /// The staging file, for reading back what was written (its size, say).
    /// It exists (empty) from construction until publication or drop. Write
    /// it only through [`BoundOutput::writer`] or
    /// [`BoundOutput::pbf_writer`]: publication refuses an output no
    /// writing session finished, and bytes written past a session are not
    /// part of what it certified.
    #[must_use]
    pub fn path(&self) -> &Path {
        &self.target.write
    }

    /// Bind the output to `invocation` for good: enlist it as pending in the
    /// invocation's publication log, which from now on owes it exactly one
    /// decision (its publication, a cancel, or the bound owner dropped
    /// undecided). Bind before any work, so a run that fails before it
    /// writes the output still records that its publication was refused.
    ///
    /// # Errors
    /// [`ErrorKind::Sealed`](crate::ErrorKind::Sealed) when `invocation` has
    /// been sealed; the output is dropped unbound.
    pub fn bind(self, invocation: &crate::host::Invocation) -> Result<BoundOutput> {
        let call = invocation.call()?;
        Ok(self.bind_under(&call).issued(&call))
    }

    /// [`bind`](Self::bind) for the library's own binding of an output a
    /// command was handed: the bound value never returns to the caller, so
    /// it takes no census ticket.
    pub(crate) fn bind_unissued(self, invocation: &crate::host::Invocation) -> Result<BoundOutput> {
        let call = invocation.call()?;
        Ok(self.bind_under(&call))
    }

    fn bind_under(self, invocation: &crate::host::Recorder) -> BoundOutput {
        let unit = Enlisted::new(invocation, vec![self.target.dest.clone()]);
        BoundOutput {
            output: self,
            invocation: invocation.handle().clone(),
            unit: Some(unit),
            ticket: None,
        }
    }

    fn pbf_writer_under(
        &self,
        compression: crate::write::compression::Compression,
        header_block_bytes: &[u8],
        backend: crate::write::OutputBackend,
        host: &crate::host::Entered<'_>,
    ) -> Result<crate::write::writer::PbfWriter<crate::write::file_writer::FileWriter>> {
        use crate::write::OutputBackend;
        use crate::write::writer::PbfWriter;
        let completion = self.begin_write()?;
        let path = self.path();
        let finish = crate::write::Finish::Deferred;
        // A test can make every backend refuse as a platform would; the
        // refusal is the constructor's result, so the failure handling below
        // runs exactly as for a real one.
        #[cfg(pbfhogg_test_hooks)]
        let refused = host.invocation.faults().output_backend_refusal();
        #[cfg(not(pbfhogg_test_hooks))]
        let refused: Option<Error> = None;
        let writer = if let Some(refusal) = refused {
            Err(refusal)
        } else {
            match backend {
                OutputBackend::Uring => {
                    #[cfg(feature = "linux-io-uring")]
                    {
                        PbfWriter::to_path_uring_in(
                            path,
                            compression,
                            header_block_bytes,
                            host.executor.clone(),
                            host.diagnostics.clone(),
                            finish,
                            host.invocation.permit(),
                        )
                    }
                    #[cfg(not(feature = "linux-io-uring"))]
                    {
                        Err(Error::invalid_argument(
                            "the io_uring output backend needs the linux-io-uring feature, \
                         which this build was compiled without",
                        ))
                    }
                }
                OutputBackend::Direct => {
                    #[cfg(feature = "linux-direct-io")]
                    {
                        PbfWriter::to_path_direct_in(
                            path,
                            compression,
                            header_block_bytes,
                            host.executor.clone(),
                            host.diagnostics.clone(),
                            finish,
                            host.invocation.permit(),
                        )
                    }
                    #[cfg(not(feature = "linux-direct-io"))]
                    {
                        Err(Error::invalid_argument(
                            "the O_DIRECT output backend needs the linux-direct-io feature, \
                         which this build was compiled without",
                        ))
                    }
                }
                OutputBackend::Parallel => PbfWriter::to_path_parallel_in(
                    path,
                    compression,
                    header_block_bytes,
                    host.executor.clone(),
                    host.diagnostics.clone(),
                    finish,
                    host.invocation.permit(),
                ),
                OutputBackend::Buffered => PbfWriter::to_path_in(
                    path,
                    compression,
                    header_block_bytes,
                    host.executor.clone(),
                    host.diagnostics.clone(),
                    finish,
                    host.invocation.permit(),
                ),
            }
        };
        // A constructor failure (the staging file, the writer thread's
        // start, the header write) names the output like every later one.
        let writer = writer.map_err(|e| {
            completion.fail();
            e.writing(completion.destination())
        })?;
        Ok(writer.with_completion(completion))
    }

    /// The overwrite intent this output was built with.
    #[must_use]
    pub fn overwrite(&self) -> Overwrite {
        self.target.overwrite
    }

    fn writer_under(&self, cancel: &crate::host::Invocation) -> Result<OutputWriter> {
        let completion = self.begin_write()?;
        match fs::OpenOptions::new()
            .write(true)
            .truncate(true)
            .open(&self.target.write)
        {
            Ok(file) => Ok(OutputWriter {
                inner: Some(io::BufWriter::with_capacity(
                    crate::write::IO_BUF_BYTES,
                    CancellableFile {
                        file,
                        cancel: cancel.clone(),
                    },
                )),
                completion,
                cancel: cancel.clone(),
            }),
            Err(e) => {
                completion.fail();
                Err(Error::from(e).context(format!(
                    "cannot open the staging file for output {}",
                    self.target.dest.display()
                )))
            }
        }
    }

    /// Start the output's writing session for a writer that opens
    /// [`path`](Self::path) itself (the PBF backends). The returned lease is
    /// finished by that writer's successful end of stream; until then, and
    /// after any failure, publication refuses the output.
    fn begin_write(&self) -> Result<Completion> {
        self.target.session.begin(&self.target.dest)?;
        Ok(self.target.session.clone())
    }

    fn sync_pbf_writer_under(
        &self,
        compression: crate::write::compression::Compression,
        invocation: &crate::host::Invocation,
    ) -> Result<crate::write::writer::PbfWriter<std::io::BufWriter<fs::File>>> {
        let completion = self.begin_write()?;
        match crate::write::writer::PbfWriter::to_staged_file(self.path(), compression, invocation)
        {
            Ok(writer) => Ok(writer.with_completion(completion)),
            Err(e) => {
                completion.fail();
                Err(e.context(format!("failed to create {}", self.target.dest.display())))
            }
        }
    }

    /// Run `hook` when an authorized publication starts, after its decision
    /// and before anything is synced or installed (and before the
    /// `PUBLISH_START` marker). A front end uses it to stop a wall-clock
    /// timer where the work ends: the sync and the rename that follow are
    /// not part of the work being timed. Hooks run in the order added; every
    /// member of a group runs its hooks before any of them syncs. A hook
    /// must not fail and must not publish under the same invocation (that is
    /// refused as re-entry); a panic unwinds before any destination was
    /// touched, and the publication's row records nothing done.
    #[must_use]
    pub fn before_publish(mut self, hook: impl FnOnce() + Send + Sync + 'static) -> Self {
        self.target.hooks.push(Hook(Box::new(hook)));
        self
    }
}

pub(crate) mod sealed {
    pub trait Sealed {}

    /// The library's own binding, by actual visibility: unreachable from
    /// outside the crate, so a value bound through it was never issued.
    pub trait Bind: Sized {
        type Bound;
        /// `Internal` is unconstructible outside the crate, so this method,
        /// though reachable through a public bound, cannot be called there.
        fn bind_unissued(
            self,
            invocation: &crate::host::Invocation,
            internal: Internal,
        ) -> crate::Result<Self::Bound>;
    }

    /// The crate's own key to [`Bind::bind_unissued`].
    pub struct Internal(pub(super) ());
}

/// What a command entry point accepts as its file output: an [`Output`],
/// which it binds to its host's invocation at entry, or a [`BoundOutput`],
/// which it refuses (invalid argument) unless bound to that invocation.
/// Sealed.
pub trait BindOutput: sealed::Sealed + sealed::Bind<Bound = BoundOutput> {
    /// Bind to `invocation`, or check that the output already is.
    ///
    /// # Errors
    /// A [`BoundOutput`] bound to another invocation. It is dropped, which
    /// decides its publication refused in its own invocation's log.
    fn bind_to(self, invocation: &crate::host::Invocation) -> Result<BoundOutput>;
}

/// Bind an output a command was handed, without issuing it: an unbound one
/// binds to `invocation`, a bound one is checked and keeps its own ticket.
pub(crate) fn bind_unissued<B: sealed::Bind>(
    output: B,
    invocation: &crate::host::Invocation,
) -> Result<B::Bound> {
    output.bind_unissued(invocation, sealed::Internal(()))
}

impl sealed::Sealed for Output {}
impl sealed::Sealed for BoundOutput {}
impl sealed::Sealed for OutputSet {}
impl sealed::Sealed for BoundOutputSet {}

impl BindOutput for Output {
    fn bind_to(self, invocation: &crate::host::Invocation) -> Result<BoundOutput> {
        self.bind(invocation)
    }
}

impl BindOutput for BoundOutput {
    fn bind_to(self, invocation: &crate::host::Invocation) -> Result<BoundOutput> {
        // Admitted on the invocation the output is bound to, which a refusal
        // decides in: `this` drops, abandoning it, inside that admission.
        // Never refused: the owner's permit keeps that invocation open.
        let call = self.invocation.call()?;
        let this = self;
        refuse_other(&this.invocation, invocation, this.destination())?;
        Ok(this.issued(&call))
    }
}

impl sealed::Bind for Output {
    type Bound = BoundOutput;
    fn bind_unissued(
        self,
        invocation: &crate::host::Invocation,
        _: sealed::Internal,
    ) -> Result<BoundOutput> {
        Output::bind_unissued(self, invocation)
    }
}

impl sealed::Bind for BoundOutput {
    type Bound = BoundOutput;
    fn bind_unissued(
        self,
        invocation: &crate::host::Invocation,
        _: sealed::Internal,
    ) -> Result<BoundOutput> {
        refuse_other(&self.invocation, invocation, self.destination())?;
        Ok(self)
    }
}

/// [`BindOutput`] for a group of files.
pub trait BindOutputSet: sealed::Sealed + sealed::Bind<Bound = BoundOutputSet> {
    /// Bind to `invocation`, or check that the set already is.
    ///
    /// # Errors
    /// A [`BoundOutputSet`] bound to another invocation, which is dropped
    /// and so decided refused in its own invocation's log.
    fn bind_to(self, invocation: &crate::host::Invocation) -> Result<BoundOutputSet>;
}

impl BindOutputSet for OutputSet {
    fn bind_to(self, invocation: &crate::host::Invocation) -> Result<BoundOutputSet> {
        self.bind(invocation)
    }
}

impl BindOutputSet for BoundOutputSet {
    fn bind_to(self, invocation: &crate::host::Invocation) -> Result<BoundOutputSet> {
        // As `BoundOutput::bind_to`: admitted on the set's own invocation.
        let call = self.invocation.call()?;
        let this = self;
        sealed::Bind::bind_unissued(this, invocation, sealed::Internal(()))
            .map(|set| set.issued(&call))
    }
}

impl sealed::Bind for OutputSet {
    type Bound = BoundOutputSet;
    fn bind_unissued(
        self,
        invocation: &crate::host::Invocation,
        _: sealed::Internal,
    ) -> Result<BoundOutputSet> {
        OutputSet::bind_unissued(self, invocation)
    }
}

impl sealed::Bind for BoundOutputSet {
    type Bound = BoundOutputSet;
    fn bind_unissued(
        self,
        invocation: &crate::host::Invocation,
        _: sealed::Internal,
    ) -> Result<BoundOutputSet> {
        let first = self
            .members
            .first()
            .map_or_else(PathBuf::new, |m| m.destination().to_path_buf());
        refuse_other(&self.invocation, invocation, &first)?;
        Ok(self)
    }
}

fn refuse_other(
    bound: &crate::host::Invocation,
    wanted: &crate::host::Invocation,
    dest: &Path,
) -> Result<()> {
    if bound.same_invocation(wanted) {
        Ok(())
    } else {
        Err(Error::invalid_argument(format!(
            "output {} is bound to a different invocation than the one running the operation",
            dest.display()
        )))
    }
}

/// An [`Output`] bound to one invocation for good ([`Output::bind`]): the
/// owner of its publication. Its writing session opens under that
/// invocation, and [`publish`](Self::publish) decides under it, so neither
/// can be done under another. Dropping it undecided decides it refused.
#[derive(Debug)]
pub struct BoundOutput {
    output: Output,
    invocation: crate::host::Invocation,
    /// `None` for a member of a bound set, whose set owns the unit; such a
    /// member is only ever lent.
    unit: Option<Enlisted>,
    /// The census ticket of an output bound by the caller; `None` for one
    /// the library bound, and for a set member. After `unit`, so the unit is
    /// decided before the ticket retires.
    ticket: Option<crate::host::Ticket>,
}

impl BoundOutput {
    /// This output, issued to the caller: one `output` in its census.
    /// Idempotent, so an output passed back in keeps its one ticket.
    fn issued(mut self, call: &crate::host::Recorder) -> Self {
        if self.ticket.is_none() {
            self.ticket = Some(call.ticket(crate::host::Kind::Output));
        }
        self
    }

    /// The path the caller named. Never write here.
    #[must_use]
    pub fn destination(&self) -> &Path {
        self.output.destination()
    }

    /// The staging file; see [`Output::path`].
    #[must_use]
    pub fn path(&self) -> &Path {
        self.output.path()
    }

    /// The overwrite intent this output was built with.
    #[must_use]
    pub fn overwrite(&self) -> Overwrite {
        self.output.overwrite()
    }

    /// The invocation it is bound to.
    #[must_use]
    pub fn invocation(&self) -> &crate::host::Invocation {
        &self.invocation
    }

    /// Never replace `input`, which the run reads: refused while the file at
    /// the destination is the pinned one, by whatever name it was pinned. This
    /// is judged now, before publication, and once more after the staged file
    /// has been synced, right before the rename.
    #[cfg(feature = "changes")]
    pub(crate) fn keep_input(&mut self, input: crate::read::input::PinnedInput) -> Result<()> {
        let target = &mut self.output.target;
        target.input = Some(input);
        target.recheck().map(drop)
    }

    /// As [`Output::before_publish`].
    #[must_use]
    pub fn before_publish(mut self, hook: impl FnOnce() + Send + Sync + 'static) -> Self {
        self.output = self.output.before_publish(hook);
        self
    }

    /// Open the output's single writing session as a pipelined [`PbfWriter`](crate::write::PbfWriter)
    /// on `backend`, with `header_block_bytes` (a serialized `HeaderBlock`,
    /// as [`HeaderBuilder::build`](crate::write::HeaderBuilder::build)
    /// makes) already written. The session finishes when the writer's
    /// [`flush`](crate::write::PbfWriter::flush) succeeds; any error the writer reports
    /// fails it for good. The writer does not `fsync` at its end of stream:
    /// [`publish`](Self::publish) does.
    ///
    /// The writer observes the bound invocation: once it is tripped every
    /// write method returns `ErrorKind::Cancelled` (failing the session),
    /// and the writer thread stops a queued `copy_file_range` splice between
    /// kernel calls.
    ///
    /// # Errors
    /// [`InvalidArgument`](crate::ErrorKind::InvalidArgument) if `host` runs
    /// another invocation or the output already has a writing session, which
    /// is left as it is, or if `backend` needs a feature that is not compiled
    /// in; the staging file cannot be opened or the header written. The session
    /// is failed in each of the last three.
    pub fn pbf_writer(
        &self,
        compression: crate::write::compression::Compression,
        header_block_bytes: &[u8],
        backend: crate::write::OutputBackend,
        host: &crate::host::Host,
    ) -> Result<crate::write::writer::PbfWriter<crate::write::file_writer::FileWriter>> {
        let host = &host.enter()?;
        self.pbf_writer_unissued(compression, header_block_bytes, backend, host)
            .map(crate::write::writer::PbfWriter::issued)
    }

    /// [`pbf_writer`](Self::pbf_writer) for a command's own output: the
    /// writer never reaches the caller, so it takes no census ticket.
    pub(crate) fn pbf_writer_unissued(
        &self,
        compression: crate::write::compression::Compression,
        header_block_bytes: &[u8],
        backend: crate::write::OutputBackend,
        host: &crate::host::Entered<'_>,
    ) -> Result<crate::write::writer::PbfWriter<crate::write::file_writer::FileWriter>> {
        refuse_other(&self.invocation, &host.invocation, self.destination())?;
        self.output
            .pbf_writer_under(compression, header_block_bytes, backend, host)
    }

    /// Open the output's single writing session for a writer that is not a
    /// `PbfWriter`: the staging file, truncated, behind an [`OutputWriter`]
    /// whose [`finish`](OutputWriter::finish) is the one checked flush.
    /// [`publish`](Self::publish) refuses an output whose writer was never
    /// finished.
    ///
    /// The writer observes the bound invocation at every buffer it passes to
    /// the file and in `finish`; a tripped token fails the session with
    /// `ErrorKind::Cancelled`.
    ///
    /// # Errors
    /// [`InvalidArgument`](crate::ErrorKind::InvalidArgument) if the output
    /// already has a writing session, which is left as it is; the staging file
    /// cannot be opened (the error names the destination).
    pub fn writer(&self) -> Result<OutputWriter> {
        self.output.writer_under(&self.invocation)
    }

    /// Open the output's single writing session as a synchronous
    /// [`PbfWriter`](crate::write::writer::PbfWriter) over the staging file
    /// (256 KiB buffered, compressing on the caller), under the bound
    /// invocation. As [`pbf_writer`](Self::pbf_writer), the writer does not
    /// `fsync`; publication does.
    pub(crate) fn sync_pbf_writer(
        &self,
        compression: crate::write::compression::Compression,
    ) -> Result<crate::write::writer::PbfWriter<std::io::BufWriter<fs::File>>> {
        self.output
            .sync_pbf_writer_under(compression, &self.invocation)
    }

    /// Sync the staging file and rename it into place, under the bound
    /// invocation. Call only after the writer has been finished and every
    /// check on the output has passed.
    ///
    /// The decision comes first, under the invocation's publication log,
    /// with every earlier publication of the invocation finished: a tripped
    /// token refuses (`ErrorKind::Cancelled`), an output no writing session
    /// finished (none was opened, or it is open or failed) is refused
    /// ([`OutputError::Unfinished`]), and either way nothing is synced or
    /// installed and the staging entry is removed. An authorized publication
    /// runs to completion whatever happens to the token, and its result -
    /// success, [`OutputError::Unsynced`], a refusal - is authoritative. Its
    /// row in [`Invocation::for_each_publication`](crate::host::Invocation::for_each_publication)
    /// records the decision and what it did to the destination.
    ///
    /// # Errors
    /// The destination rules are re-applied first; under
    /// [`Overwrite::Refuse`] a destination that appeared meanwhile is
    /// refused exclusively. [`OutputError::Unsynced`] means the output *was*
    /// published and only the directory sync failed. Publishing from a
    /// callback of a publication in progress under the same invocation is
    /// an invalid argument.
    pub fn publish(self) -> Result<()> {
        self.publish_with(())
    }

    /// [`publish`](Self::publish) for an operation that has `result` to return: the
    /// error of an output that is in place but not synced holds it
    /// ([`Error::published_result`]). Private to the crate, so that what an error
    /// keeps alive is a plain result and never something of the caller's, such as
    /// another output.
    pub(crate) fn publish_with<T: Send + Sync + 'static>(mut self, result: T) -> Result<T> {
        let Some(unit) = self.unit.take() else {
            return Err(Error::internal("a set member was published on its own"));
        };
        // Under the unit's own permit, so never refused.
        let call = unit.permit.call();
        publish_unit(std::slice::from_mut(&mut self.output.target), &call, &unit)?.with(result)
    }
}

/// One output directory, written in a staging directory and swapped into
/// place as a whole. What an output promises is said at [`Output`](Output#the-contract).
#[derive(Debug)]
pub struct OutputDir {
    target: Target,
}

impl OutputDir {
    /// Check `destination` against the output rules (plus `validator`, if
    /// given) and reserve the staging directory.
    ///
    /// # Errors
    /// As [`Output::new`], with [`OutputError::NotADirectory`] and
    /// [`OutputError::MountPoint`] in place of `NotAFile`;
    /// [`OutputError::HoldsLeftovers`] for an existing directory to be
    /// replaced that holds anything pbfhogg never deletes; plus whatever
    /// `validator` refuses. On Linux an existing directory must be writable
    /// by the effective user so it can be moved into its backup container.
    pub fn new(
        destination: impl AsRef<Path>,
        overwrite: Overwrite,
        validator: Option<Validator>,
        diagnostics: &Diagnostics,
    ) -> Result<Self> {
        Self::with_staging(
            destination,
            overwrite,
            validator,
            Staging::Beside,
            diagnostics,
        )
    }

    /// [`OutputDir::new`], with the staging directory, and the backup of a
    /// replaced directory, placed where `staging` says, as
    /// [`Output::with_staging`].
    ///
    /// # Errors
    /// As [`OutputDir::new`] and [`Output::with_staging`], plus
    /// [`OutputError::StagingDir`] when the staging directory lies inside
    /// the destination.
    pub fn with_staging(
        destination: impl AsRef<Path>,
        overwrite: Overwrite,
        validator: Option<Validator>,
        staging: Staging<'_>,
        diagnostics: &Diagnostics,
    ) -> Result<Self> {
        Ok(Self {
            target: Target::prepare(
                destination.as_ref(),
                Shape::Dir,
                overwrite,
                validator,
                staging,
                diagnostics,
            )?,
        })
    }

    /// The directory the caller named. Never write here.
    #[must_use]
    pub fn destination(&self) -> &Path {
        &self.target.dest
    }

    /// Bind to `invocation` for good, as [`Output::bind`].
    ///
    /// # Errors
    /// [`ErrorKind::Sealed`](crate::ErrorKind::Sealed) when `invocation` has
    /// been sealed.
    pub fn bind(self, invocation: &crate::host::Invocation) -> Result<BoundOutputDir> {
        let call = invocation.call()?;
        let mut bound = self.bind_under(&call);
        bound.ticket = Some(call.ticket(crate::host::Kind::Output));
        Ok(bound)
    }

    /// [`bind`](Self::bind) for the library's own use: no census ticket.
    pub(crate) fn bind_unissued(
        self,
        invocation: &crate::host::Invocation,
    ) -> Result<BoundOutputDir> {
        let call = invocation.call()?;
        Ok(self.bind_under(&call))
    }

    fn bind_under(self, invocation: &crate::host::Recorder) -> BoundOutputDir {
        let unit = Enlisted::new(invocation, vec![self.target.dest.clone()]);
        BoundOutputDir {
            dir: self,
            invocation: invocation.handle().clone(),
            unit,
            ticket: None,
        }
    }
}

/// An [`OutputDir`] bound to one invocation for good ([`OutputDir::bind`]),
/// as [`BoundOutput`].
#[derive(Debug)]
pub struct BoundOutputDir {
    dir: OutputDir,
    invocation: crate::host::Invocation,
    unit: Enlisted,
    /// The census ticket of an output bound by the caller. After `unit`, so
    /// the unit is decided before the ticket retires.
    ticket: Option<crate::host::Ticket>,
}

impl BoundOutputDir {
    /// The directory the caller named. Never write here.
    #[must_use]
    pub fn destination(&self) -> &Path {
        self.dir.destination()
    }

    /// The invocation it is bound to.
    #[must_use]
    pub fn invocation(&self) -> &crate::host::Invocation {
        &self.invocation
    }

    /// Guard `input`, which the run reads, against this output's
    /// replacement: refused now, and again in the final inspection before
    /// publication, while replacing the destination would delete the name
    /// the caller gave or the file's last link (a hard link outside
    /// survives; a symlink inside does not), and a backup holding any link
    /// to it is kept rather than removed. The rule is
    /// [`crate::path_guard::replacing_dir_deletes`].
    pub(crate) fn keep_input(&mut self, input: crate::read::input::PinnedInput) -> Result<()> {
        let target = &mut self.dir.target;
        target.input = Some(input);
        target.refuse_holding_input()
    }

    /// Open the output's single writing session: the staging directory to
    /// fill, and the [`DirWriter::finish`] that lets it be published.
    ///
    /// # Errors
    /// [`InvalidArgument`](crate::ErrorKind::InvalidArgument) if the output
    /// already has a writing session, which is left as it is.
    pub fn writer(&self) -> Result<DirWriter> {
        let target = &self.dir.target;
        target.session.begin(&target.dest)?;
        Ok(DirWriter {
            path: target.write.clone(),
            completion: target.session.clone(),
        })
    }

    /// Swap the staging directory into place. An existing destination is
    /// moved to a backup first (made durable before the swap) and restored
    /// if the swap fails. Decided exactly as [`BoundOutput::publish`].
    ///
    /// # Errors
    /// As [`BoundOutput::publish`]; [`OutputError::RollbackIncomplete`] if
    /// the swap failed and the previous directory could not be put back (the
    /// error names where it is kept).
    pub fn publish(self) -> Result<()> {
        self.publish_with(())
    }

    /// As [`BoundOutput::publish_with`].
    pub(crate) fn publish_with<T: Send + Sync + 'static>(mut self, result: T) -> Result<T> {
        // Under the unit's own permit, so never refused.
        let call = self.unit.permit.call();
        publish_unit(
            std::slice::from_mut(&mut self.dir.target),
            &call,
            &self.unit,
        )?
        .with(result)
    }
}

/// A group of output files published together.
///
/// Every member is checked at construction, so a refusal for the last
/// member costs no work, and two members resolving to one file are refused.
/// Members are lent out as `&Output` only; the set publishes them all at
/// once. What an output promises, and what a failure halfway through a group
/// can leave, is said at [`Output`](Output#the-contract).
#[derive(Debug)]
pub struct OutputSet {
    members: Vec<Output>,
}

impl OutputSet {
    /// Check every destination and reserve a staging file for each, every
    /// member reporting to `diagnostics`.
    ///
    /// # Errors
    /// Any member's [`Output::new`] error;
    /// [`OutputError::Collision`] when two destinations name one file (the
    /// same canonical directory and name, or an existing hard link); an
    /// invalid argument for no destinations at all.
    pub fn files<I, P>(
        destinations: I,
        overwrite: Overwrite,
        diagnostics: &Diagnostics,
    ) -> Result<Self>
    where
        I: IntoIterator<Item = P>,
        P: AsRef<Path>,
    {
        Self::files_with_staging(destinations, overwrite, Staging::Beside, diagnostics)
    }

    /// [`OutputSet::files`], with every member's staging file, and every
    /// replaced member's backup, placed where `staging` says, as
    /// [`Output::with_staging`]. A staging directory is checked against
    /// every member's destination before any member is reserved: one
    /// staging directory cannot serve destinations on different mounts, and
    /// such a set is refused whole.
    ///
    /// # Errors
    /// As [`OutputSet::files`] and [`Output::with_staging`].
    pub fn files_with_staging<I, P>(
        destinations: I,
        overwrite: Overwrite,
        staging: Staging<'_>,
        diagnostics: &Diagnostics,
    ) -> Result<Self>
    where
        I: IntoIterator<Item = P>,
        P: AsRef<Path>,
    {
        let paths = destinations
            .into_iter()
            .map(|path| normalize(path.as_ref()))
            .collect::<Result<Vec<_>>>()?;
        // A publication covers at least one destination.
        if paths.is_empty() {
            return Err(Error::invalid_argument(
                "an output set needs at least one member",
            ));
        }
        let mut planned: Vec<(PathBuf, Option<Identity>)> = Vec::with_capacity(paths.len());
        for path in &paths {
            let parent = fs::canonicalize(parent_dir(path)).map_err(|e| {
                Error::from(e).context(format!(
                    "cannot resolve the directory of output {}",
                    path.display()
                ))
            })?;
            let resolved = parent.join(path.file_name().unwrap_or_default());
            let identity = fs::metadata(path).ok().and_then(|meta| identity_of(&meta));
            if let Some(index) = planned.iter().position(|(other, other_identity)| {
                *other == resolved || (identity.is_some() && *other_identity == identity)
            }) {
                return Err(new_output_error(OutputError::Collision {
                    first: paths[index].clone(),
                    second: path.clone(),
                }));
            }
            planned.push((resolved, identity));
        }
        if let Some(dir) = staging.directory() {
            for path in &paths {
                check_staging_dir(dir, path, Shape::File)?;
            }
        }
        let members = paths
            .iter()
            .map(|path| Output::with_staging(path, overwrite, staging, diagnostics))
            .collect::<Result<Vec<_>>>()?;
        Ok(Self { members })
    }

    /// Number of members.
    #[must_use]
    pub fn len(&self) -> usize {
        self.members.len()
    }

    /// Whether the set has no members.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.members.is_empty()
    }

    /// Member `index`, borrowed.
    #[must_use]
    pub fn get(&self, index: usize) -> Option<&Output> {
        self.members.get(index)
    }

    /// The members in order, borrowed.
    pub fn iter(&self) -> impl Iterator<Item = &Output> {
        self.members.iter()
    }

    /// Bind the whole set to `invocation` for good, as one publication
    /// unit ([`Output::bind`]). Its members are lent, bound, only after.
    ///
    /// # Errors
    /// [`ErrorKind::Sealed`](crate::ErrorKind::Sealed) when `invocation` has
    /// been sealed.
    pub fn bind(self, invocation: &crate::host::Invocation) -> Result<BoundOutputSet> {
        let call = invocation.call()?;
        Ok(self.bind_under(&call).issued(&call))
    }

    /// [`bind`](Self::bind) for the library's own use: no census ticket.
    pub(crate) fn bind_unissued(
        self,
        invocation: &crate::host::Invocation,
    ) -> Result<BoundOutputSet> {
        let call = invocation.call()?;
        Ok(self.bind_under(&call))
    }

    fn bind_under(self, invocation: &crate::host::Recorder) -> BoundOutputSet {
        let destinations = self
            .members
            .iter()
            .map(|member| member.target.dest.clone())
            .collect();
        let unit = Enlisted::new(invocation, destinations);
        let handle = invocation.handle();
        BoundOutputSet {
            members: self
                .members
                .into_iter()
                .map(|output| BoundOutput {
                    output,
                    invocation: handle.clone(),
                    unit: None,
                    ticket: None,
                })
                .collect(),
            invocation: handle.clone(),
            unit,
            ticket: None,
        }
    }
}

/// An [`OutputSet`] bound to one invocation for good ([`OutputSet::bind`]):
/// one publication unit, whose members inherit its invocation and are lent
/// as `&BoundOutput` only. A member's writer finishing, failing or being
/// dropped is session state: only the set decides, by its publication or
/// by being dropped undecided.
#[derive(Debug)]
pub struct BoundOutputSet {
    members: Vec<BoundOutput>,
    invocation: crate::host::Invocation,
    unit: Enlisted,
    /// The census ticket of a set bound by the caller (one per set: its
    /// members are only lent). After `unit`, so the set is decided first.
    ticket: Option<crate::host::Ticket>,
}

impl BoundOutputSet {
    /// This set, issued to the caller: one `output` in its census.
    /// Idempotent.
    fn issued(mut self, call: &crate::host::Recorder) -> Self {
        if self.ticket.is_none() {
            self.ticket = Some(call.ticket(crate::host::Kind::Output));
        }
        self
    }
}

impl BoundOutputSet {
    /// Number of members.
    #[must_use]
    pub fn len(&self) -> usize {
        self.members.len()
    }

    /// Whether the set has no members (never: an empty set is refused at
    /// construction).
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.members.is_empty()
    }

    /// Member `index`, borrowed.
    #[must_use]
    pub fn get(&self, index: usize) -> Option<&BoundOutput> {
        self.members.get(index)
    }

    /// The members in order, borrowed.
    pub fn iter(&self) -> impl Iterator<Item = &BoundOutput> {
        self.members.iter()
    }

    /// The invocation it is bound to.
    #[must_use]
    pub fn invocation(&self) -> &crate::host::Invocation {
        &self.invocation
    }

    /// Publish every member as one publication: decided once for the whole
    /// group, exactly as [`BoundOutput::publish`], before any member's hook
    /// runs or anything is installed; then recheck all, install each, and
    /// on a failure roll back the members already installed. The row has
    /// one effect per member.
    ///
    /// # Errors
    /// As [`BoundOutput::publish`], plus [`OutputError::RollbackIncomplete`]
    /// naming every member whose previous state could not be restored.
    pub fn publish(self) -> Result<()> {
        self.publish_with(())
    }

    /// As [`BoundOutput::publish_with`].
    pub(crate) fn publish_with<T: Send + Sync + 'static>(mut self, result: T) -> Result<T> {
        let mut targets: Vec<Target> = Vec::with_capacity(self.members.len());
        for member in self.members.drain(..) {
            targets.push(member.output.target);
        }
        // Under the unit's own permit, so never refused.
        let call = self.unit.permit.call();
        publish_unit(&mut targets, &call, &self.unit)?.with(result)
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    fn scratch() -> pbfhogg_test_scratch::TestScratch {
        crate::path_guard::tests::scratch()
    }

    /// Every entry in `dir` except the ones named.
    fn others(dir: &Path, keep: &[&str]) -> Vec<String> {
        let mut names: Vec<String> = fs::read_dir(dir)
            .unwrap()
            .filter_map(|e| e.ok().map(|e| e.file_name().to_string_lossy().into_owned()))
            .filter(|name| !keep.contains(&name.as_str()))
            .collect();
        names.sort();
        names
    }

    fn output_error(err: &Error) -> &OutputError {
        match err.kind() {
            crate::ErrorKind::Output(output) => output,
            other => panic!("expected an output error, got {other:?}: {err}"),
        }
    }

    fn discard() -> Diagnostics {
        Diagnostics::discard()
    }

    /// An output bound to one invocation is refused by a command running
    /// another, and by a PBF writer opened with another's host; the refused
    /// one is decided `refused_error` in its own invocation's log and its
    /// staging entry removed.
    #[test]
    fn an_output_bound_to_another_invocation_is_refused() {
        let run = crate::host::Host::for_tests();
        let dir = scratch();
        let mine = crate::host::Invocation::new();
        let out = Output::new(dir.path().join("out"), Overwrite::Refuse, &discard())
            .unwrap()
            .bind(&mine)
            .unwrap();
        let Err(err) = out.pbf_writer(
            crate::write::compression::Compression::default(),
            &[],
            crate::write::OutputBackend::Buffered,
            &run.entered(),
        ) else {
            panic!("a host running another invocation is refused");
        };
        assert!(
            matches!(err.kind(), crate::ErrorKind::InvalidArgument { .. }),
            "{err}"
        );
        let err = out.bind_to(&run.invocation).unwrap_err();
        assert!(
            matches!(err.kind(), crate::ErrorKind::InvalidArgument { .. }),
            "{err}"
        );
        let mut rows = Vec::new();
        mine.for_each_publication(|row| rows.push(row.clone()));
        assert_eq!(rows.len(), 1);
        assert_eq!(
            rows[0].decision(),
            crate::publication::Decision::RefusedError
        );
        assert_eq!(others(dir.path(), &[]), Vec::<String>::new());
    }

    /// Write `bytes` through the output's writing session and finish it.
    fn stage(out: &BoundOutput, bytes: &[u8]) -> Result<()> {
        let mut writer = out.writer()?;
        writer.write_all(bytes)?;
        writer.finish()
    }

    /// Write one file into a directory output's session and finish it.
    fn stage_dir(out: &BoundOutputDir, name: &str, bytes: &[u8]) {
        let writer = out.writer().unwrap();
        fs::write(writer.path().join(name), bytes).unwrap();
        writer.finish();
    }

    #[test]
    fn a_fresh_output_publishes_and_leaves_nothing_else() {
        let run = crate::host::Host::for_tests();
        let dir = scratch();
        let dest = dir.path().join("out.osm.pbf");
        let out = Output::new(&dest, Overwrite::Refuse, &discard()).unwrap();
        let out = out.bind(&run.invocation).expect("bind output fixture");
        assert!(!dest.exists(), "nothing at the destination before publish");
        stage(&out, b"new").unwrap();
        out.publish().unwrap();
        assert_eq!(fs::read(&dest).unwrap(), b"new");
        assert!(others(dir.path(), &["out.osm.pbf"]).is_empty());
    }

    #[test]
    fn an_existing_output_is_refused_at_construction() {
        let dir = scratch();
        let dest = dir.path().join("out.osm.pbf");
        fs::write(&dest, b"user data").unwrap();
        let err = Output::new(&dest, Overwrite::Refuse, &discard()).unwrap_err();
        assert!(matches!(output_error(&err), OutputError::Exists { path } if *path == dest));
        // The text names no front-end flag.
        assert!(!err.to_string().contains("--"), "{err}");
        assert_eq!(fs::read(&dest).unwrap(), b"user data");
        assert!(others(dir.path(), &["out.osm.pbf"]).is_empty());
    }

    #[test]
    fn replace_overwrites_an_existing_output() {
        let run = crate::host::Host::for_tests();
        let dir = scratch();
        let dest = dir.path().join("out.osm.pbf");
        fs::write(&dest, b"old").unwrap();
        let out = Output::new(&dest, Overwrite::Replace, &discard()).unwrap();
        let out = out.bind(&run.invocation).expect("bind output fixture");
        stage(&out, b"new").unwrap();
        out.publish().unwrap();
        assert_eq!(fs::read(&dest).unwrap(), b"new");
        assert!(others(dir.path(), &["out.osm.pbf"]).is_empty());
    }

    /// The failure path: a run that drops its output without publishing
    /// leaves a pre-existing destination byte-identical and no staging file.
    #[test]
    fn a_dropped_output_publishes_nothing() {
        let run = crate::host::Host::for_tests();
        let dir = scratch();
        let dest = dir.path().join("important.json");
        fs::write(&dest, b"user data").unwrap();
        {
            let out = Output::new(&dest, Overwrite::Replace, &discard()).unwrap();
            let out = out.bind(&run.invocation).expect("bind output fixture");
            stage(&out, b"complete-looking output").unwrap();
        }
        assert_eq!(fs::read(&dest).unwrap(), b"user data");
        assert!(others(dir.path(), &["important.json"]).is_empty());

        let fresh = dir.path().join("fresh.json");
        {
            let out = Output::new(&fresh, Overwrite::Refuse, &discard()).unwrap();
            let out = out.bind(&run.invocation).expect("bind output fixture");
            stage(&out, b"complete-looking output").unwrap();
        }
        assert!(!fresh.exists());
        assert!(others(dir.path(), &["important.json"]).is_empty());
    }

    /// Under `Refuse`, a destination that appears while the command runs is
    /// not replaced at publication.
    #[test]
    fn refuse_is_exclusive_at_publication() {
        let run = crate::host::Host::for_tests();
        let dir = scratch();
        let dest = dir.path().join("out.osm.pbf");
        let out = Output::new(&dest, Overwrite::Refuse, &discard()).unwrap();
        let out = out.bind(&run.invocation).expect("bind output fixture");
        stage(&out, b"ours").unwrap();
        fs::write(&dest, b"theirs").unwrap();
        let err = out.publish().unwrap_err();
        assert!(matches!(output_error(&err), OutputError::Exists { .. }));
        assert_eq!(fs::read(&dest).unwrap(), b"theirs");
        assert!(others(dir.path(), &["out.osm.pbf"]).is_empty());
    }

    #[cfg(unix)]
    #[test]
    fn a_symlink_is_refused_in_every_spelling_and_under_replace() {
        let dir = scratch();
        let target = dir.path().join("target.osm.pbf");
        fs::write(&target, b"user data").unwrap();
        let link = dir.path().join("link.osm.pbf");
        std::os::unix::fs::symlink(&target, &link).unwrap();
        let dangling = dir.path().join("dangling.osm.pbf");
        std::os::unix::fs::symlink(dir.path().join("nowhere"), &dangling).unwrap();
        let link_text = link.to_str().unwrap();
        for spelling in [
            link.clone(),
            PathBuf::from(format!("{link_text}/")),
            PathBuf::from(format!("{link_text}/.")),
            dangling.clone(),
        ] {
            for overwrite in [Overwrite::Refuse, Overwrite::Replace] {
                let err = Output::new(&spelling, overwrite, &discard()).unwrap_err();
                match output_error(&err) {
                    OutputError::Symlink { path, target: to } => {
                        assert!(path == &link || path == &dangling, "{err}");
                        assert!(!to.as_os_str().is_empty(), "the target is named: {err}");
                    }
                    other => panic!("{spelling:?}: expected a symlink refusal, got {other:?}"),
                }
                assert!(err.to_string().contains(" is a symlink to "), "{err}");
            }
        }
        assert_eq!(fs::read(&target).unwrap(), b"user data");
        assert!(
            fs::symlink_metadata(&link)
                .unwrap()
                .file_type()
                .is_symlink()
        );

        // A directory output too.
        let dir_target = dir.path().join("real-dir");
        fs::create_dir(&dir_target).unwrap();
        let dir_link = dir.path().join("dir-link");
        std::os::unix::fs::symlink(&dir_target, &dir_link).unwrap();
        let err = OutputDir::new(&dir_link, Overwrite::Replace, None, &discard()).unwrap_err();
        assert!(matches!(output_error(&err), OutputError::Symlink { .. }));
    }

    #[test]
    fn the_wrong_kind_is_refused_even_under_replace() {
        let dir = scratch();
        let a_dir = dir.path().join("a-dir");
        fs::create_dir(&a_dir).unwrap();
        let err = Output::new(&a_dir, Overwrite::Replace, &discard()).unwrap_err();
        assert!(matches!(output_error(&err), OutputError::NotAFile { .. }));

        let a_file = dir.path().join("a-file");
        fs::write(&a_file, b"x").unwrap();
        let err = OutputDir::new(&a_file, Overwrite::Replace, None, &discard()).unwrap_err();
        assert!(matches!(
            output_error(&err),
            OutputError::NotADirectory { .. }
        ));

        #[cfg(unix)]
        {
            let err = Output::new("/dev/null", Overwrite::Replace, &discard()).unwrap_err();
            assert!(matches!(output_error(&err), OutputError::NotAFile { .. }));
        }
    }

    #[test]
    fn a_path_naming_nothing_is_refused() {
        for path in ["..", "/", "a/.."] {
            let err = Output::new(path, Overwrite::Replace, &discard()).unwrap_err();
            assert!(
                matches!(output_error(&err), OutputError::InvalidPath { .. }),
                "{path}: {err}"
            );
        }
    }

    #[test]
    fn a_missing_directory_is_reported_before_any_work() {
        let dir = scratch();
        let dest = dir.path().join("no-such-dir").join("out.osm.pbf");
        let err = Output::new(&dest, Overwrite::Refuse, &discard()).unwrap_err();
        assert!(err.report().contains("out.osm.pbf"), "{}", err.report());
    }

    /// Writers that pick an encoding from the name's tail (merge-changes
    /// gzips a `.gz`) see the same tail on the staging file, and a long
    /// UTF-8 name stays valid UTF-8 when shortened.
    #[test]
    fn the_staging_name_keeps_the_suffix() {
        let dir = scratch();
        let dest = dir.path().join("changes.osc.gz");
        let out = Output::new(&dest, Overwrite::Refuse, &discard()).unwrap();
        let name = out.path().file_name().unwrap().to_str().unwrap();
        assert!(
            name.starts_with(".pbfhogg-tmp-") && name.ends_with(".osc.gz"),
            "{name}"
        );
        assert_eq!(out.path().parent(), dest.parent());
        drop(out);

        let long = format!("{}.osc.gz", "\u{e9}".repeat(120));
        let dest = dir.path().join(&long);
        let out = Output::new(&dest, Overwrite::Refuse, &discard()).unwrap();
        let name = out.path().file_name().unwrap();
        let name = name
            .to_str()
            .expect("a UTF-8 destination keeps a UTF-8 staging name");
        assert!(name.ends_with(".osc.gz") && name.len() <= 255, "{name}");
    }

    #[test]
    fn a_directory_output_swaps_in_whole() {
        let run = crate::host::Host::for_tests();
        let dir = scratch();
        let dest = dir.path().join("index");
        fs::create_dir(&dest).unwrap();
        fs::write(dest.join("old.bin"), b"old").unwrap();
        let out = OutputDir::new(&dest, Overwrite::Replace, None, &discard()).unwrap();
        let out = out.bind(&run.invocation).expect("bind output fixture");
        stage_dir(&out, "new.bin", b"new");
        out.publish().unwrap();
        assert!(!dest.join("old.bin").exists());
        assert_eq!(fs::read(dest.join("new.bin")).unwrap(), b"new");
        assert!(others(dir.path(), &["index"]).is_empty());

        let err = OutputDir::new(&dest, Overwrite::Refuse, None, &discard()).unwrap_err();
        assert!(matches!(output_error(&err), OutputError::Exists { .. }));
    }

    /// All backup placements change the old directory's parent. Refuse
    /// before reserving staging, and recheck if permissions change later.
    #[cfg(target_os = "linux")]
    #[test]
    fn a_read_only_directory_output_is_refused_before_work() {
        let run = crate::host::Host::for_tests();
        let dir = scratch();
        let dest = dir.path().join("index");
        let staging = dir.path().join("staging");
        fs::create_dir(&dest).unwrap();
        fs::create_dir(&staging).unwrap();
        fs::write(dest.join("old.bin"), b"old").unwrap();
        for placement in [
            Staging::Beside,
            Staging::Dir(&staging),
            Staging::DirWithBackups(&staging),
        ] {
            let denial = match dir.deny_write(&dest) {
                Ok(guard) => guard,
                Err(reason) => {
                    crate::test_support::skip(reason);
                    return;
                }
            };
            let refused =
                OutputDir::with_staging(&dest, Overwrite::Replace, None, placement, &discard());
            drop(denial);
            let err = refused.unwrap_err();
            assert!(err.report().contains("output directory"), "{err}");
            assert!(err.report().contains("is not writable"), "{err}");
            assert!(err.report().contains(&dest.display().to_string()), "{err}");
            assert!(others(dir.path(), &["index", "staging"]).is_empty());
            assert!(others(&staging, &[]).is_empty());

            let out =
                OutputDir::with_staging(&dest, Overwrite::Replace, None, placement, &discard())
                    .unwrap();
            let out = out.bind(&run.invocation).expect("bind output fixture");
            stage_dir(&out, "new.bin", b"new");
            let denial = match dir.deny_write(&dest) {
                Ok(guard) => guard,
                Err(reason) => {
                    crate::test_support::skip(reason);
                    return;
                }
            };
            let result = out.publish();
            drop(denial);
            let err = result.unwrap_err();
            assert!(err.report().contains("is not writable"), "{err}");
            assert_eq!(fs::read(dest.join("old.bin")).unwrap(), b"old");
            assert!(!dest.join("new.bin").exists());
            assert!(others(dir.path(), &["index", "staging"]).is_empty());
            assert!(others(&staging, &[]).is_empty());
        }
    }

    #[test]
    fn a_directory_validator_runs_at_construction_and_publication() {
        fn refuse_marked(path: &Path) -> Result<()> {
            if path.join("marker").exists() {
                Err(Error::invalid_argument("marked"))
            } else {
                Ok(())
            }
        }
        let run = crate::host::Host::for_tests();
        let dir = scratch();
        let dest = dir.path().join("index");
        fs::create_dir(&dest).unwrap();
        fs::write(dest.join("marker"), b"").unwrap();
        crate::test_support::assert_err_kind!(
            OutputDir::new(&dest, Overwrite::Replace, Some(refuse_marked), &discard()),
            crate::ErrorKind::InvalidArgument { msg, .. } if msg == "marked"
        );
        fs::remove_file(dest.join("marker")).unwrap();
        let out =
            OutputDir::new(&dest, Overwrite::Replace, Some(refuse_marked), &discard()).unwrap();
        let out = out.bind(&run.invocation).expect("bind output fixture");
        stage_dir(&out, "new.bin", b"new");
        fs::write(dest.join("marker"), b"").unwrap();
        let err = out.publish().unwrap_err();
        assert!(
            err.to_string().contains("marked"),
            "the validator is rerun before the swap: {err}"
        );
        assert!(
            dest.join("marker").exists(),
            "a refused swap touches nothing"
        );
        assert!(others(dir.path(), &["index"]).is_empty());
    }

    #[test]
    fn a_set_refuses_colliding_members_and_existing_ones_up_front() {
        let dir = scratch();
        let a = dir.path().join("a.osm.pbf");
        let b = dir.path().join("b.osm.pbf");
        let err = OutputSet::files(
            [&a, &dir.path().join(".").join("a.osm.pbf")],
            Overwrite::Refuse,
            &discard(),
        )
        .unwrap_err();
        assert!(matches!(output_error(&err), OutputError::Collision { .. }));
        fs::write(&b, b"user data").unwrap();
        let err = OutputSet::files([&a, &b], Overwrite::Refuse, &discard()).unwrap_err();
        assert!(matches!(output_error(&err), OutputError::Exists { .. }));
        assert!(!a.exists());
        assert!(others(dir.path(), &["b.osm.pbf"]).is_empty());
    }

    /// A diagnostics handle that records `(key, text)` of every event.
    #[derive(Default)]
    struct Recording(Mutex<Vec<(&'static str, String)>>);
    impl crate::host::DiagnosticSink for Recording {
        fn event(&self, event: &crate::host::Event<'_>) {
            self.0
                .lock()
                .unwrap()
                .push((event.key, event.args.to_string()));
        }
    }
    fn recording() -> (Arc<Recording>, Diagnostics) {
        let sink = Arc::new(Recording::default());
        let diagnostics =
            Diagnostics::new(Arc::clone(&sink) as Arc<dyn crate::host::DiagnosticSink>);
        (sink, diagnostics)
    }

    #[test]
    fn a_finished_writer_publishes_and_an_unfinished_one_does_not() {
        let run = crate::host::Host::for_tests();
        let dir = scratch();
        let dest = dir.path().join("out.osc");
        let out = Output::new(&dest, Overwrite::Refuse, &discard()).unwrap();
        let out = out.bind(&run.invocation).expect("bind output fixture");
        let mut writer = out.writer().unwrap();
        writer.write_all(b"<osmChange/>").unwrap();
        // Bytes are still in the buffer: the output is not publishable.
        let err = out.publish().unwrap_err();
        assert!(matches!(output_error(&err), OutputError::Unfinished { .. }));
        assert!(!dest.exists());
        drop(writer);
        assert!(others(dir.path(), &[]).is_empty(), "staging is removed");

        let out = Output::new(&dest, Overwrite::Refuse, &discard()).unwrap();
        let out = out.bind(&run.invocation).expect("bind output fixture");
        let mut writer = out.writer().unwrap();
        writer.write_all(b"<osmChange/>").unwrap();
        writer.finish().unwrap();
        out.publish().unwrap();
        assert_eq!(fs::read(&dest).unwrap(), b"<osmChange/>");
    }

    #[test]
    fn an_output_has_one_writing_session() {
        let run = crate::host::Host::for_tests();
        let dir = scratch();
        let out = Output::new(dir.path().join("o"), Overwrite::Refuse, &discard()).unwrap();
        let out = out.bind(&run.invocation).expect("bind output fixture");
        let first = out.writer().unwrap();
        crate::test_support::assert_err_kind!(
            out.writer(),
            crate::ErrorKind::InvalidArgument { msg, .. } if msg.contains("already has a writing session"),
            "a second writer would truncate the first"
        );
        crate::test_support::assert_err_kind!(
            out.output.begin_write(),
            crate::ErrorKind::InvalidArgument { msg, .. } if msg.contains("already has a writing session"),
        );
        // The refusal leaves the session it met alone.
        first.finish().unwrap();
        out.publish().unwrap();
    }

    /// No session, no publication: writing through `path` behind the
    /// session's back cannot be certified, and an empty output is a writer
    /// finished with nothing written.
    #[test]
    fn an_output_nobody_wrote_is_refused() {
        let run = crate::host::Host::for_tests();
        let dir = scratch();
        let dest = dir.path().join("empty");
        let out = Output::new(&dest, Overwrite::Refuse, &discard()).unwrap();
        let out = out.bind(&run.invocation).expect("bind output fixture");
        fs::write(out.path(), b"behind the session's back").unwrap();
        let err = out.publish().unwrap_err();
        assert!(matches!(output_error(&err), OutputError::Unfinished { .. }));
        assert!(!dest.exists());
        assert!(others(dir.path(), &[]).is_empty());

        let out = Output::new(&dest, Overwrite::Refuse, &discard()).unwrap();
        let out = out.bind(&run.invocation).expect("bind output fixture");
        stage(&out, b"").unwrap();
        out.publish().unwrap();
        assert_eq!(fs::read(&dest).unwrap(), b"");

        let index = dir.path().join("index");
        let out = OutputDir::new(&index, Overwrite::Refuse, None, &discard()).unwrap();
        let out = out.bind(&run.invocation).expect("bind output fixture");
        let writer = out.writer().unwrap();
        fs::write(writer.path().join("f"), b"x").unwrap();
        drop(writer);
        let err = out.publish().unwrap_err();
        assert!(matches!(output_error(&err), OutputError::Unfinished { .. }));
        assert!(!index.exists());
        let out = OutputDir::new(&index, Overwrite::Refuse, None, &discard()).unwrap();
        let out = out.bind(&run.invocation).expect("bind output fixture");
        let err = out.publish().unwrap_err();
        assert!(matches!(output_error(&err), OutputError::Unfinished { .. }));
        assert!(others(dir.path(), &["empty"]).is_empty());
    }

    /// A failed write fails the session for good: the caller cannot carry
    /// on past a lost write and certify the output with a later finish.
    #[test]
    fn a_failed_write_fails_the_session() {
        let run = crate::host::Host::for_tests();
        let dir = scratch();
        let host = run.entered();
        let header = crate::write::HeaderBuilder::new().build().unwrap();
        let out = Output::new(
            dir.path().join("out.osm.pbf"),
            Overwrite::Refuse,
            &discard(),
        )
        .unwrap();
        let out = out.bind(&run.invocation).expect("bind output fixture");
        let mut writer = out
            .pbf_writer(
                crate::write::compression::Compression::None,
                &header,
                crate::write::OutputBackend::Buffered,
                &host,
            )
            .unwrap();
        // A raw frame that is not a frame is still bytes to the writer; a
        // write after the end of stream is the error every backend reports.
        writer.flush().unwrap();
        crate::test_support::assert_err_kind!(
            writer.write_raw(b"late"),
            crate::ErrorKind::InvalidArgument { msg, .. } if msg.contains("no further writes are possible"),
        );
        let err = out.publish().unwrap_err();
        assert!(matches!(output_error(&err), OutputError::Unfinished { .. }));

        // The synchronous path: a framing error before anything was written.
        let out = Output::new(
            dir.path().join("sync.osm.pbf"),
            Overwrite::Refuse,
            &discard(),
        )
        .unwrap();
        let out = out.bind(&run.invocation).expect("bind output fixture");
        let completion = out.output.begin_write().unwrap();
        let mut writer = crate::write::writer::PbfWriter::to_staged_file(
            out.path(),
            Default::default(),
            &run.invocation,
        )
        .unwrap()
        .with_completion(completion);
        crate::test_support::assert_err_kind!(
            writer.write_primitive_block(b"\xff\xff\xff"),
            crate::ErrorKind::WireFormat {
                msg: "truncated varint"
            }
        );
        writer.flush().unwrap();
        let err = out.publish().unwrap_err();
        assert!(matches!(output_error(&err), OutputError::Unfinished { .. }));
    }

    /// So does a write that a tripped token refused, and a flush after it, which
    /// ends the file without the refused block, does not finish the session.
    #[test]
    fn a_cancelled_write_fails_the_session() {
        let run = crate::host::Host::for_tests();
        let dir = scratch();
        let header = crate::write::HeaderBuilder::new().build().unwrap();
        let path = dir.path().join("out.osm.pbf");
        let out = Output::new(path, Overwrite::Refuse, &discard()).unwrap();
        let out = out.bind(&run.invocation).expect("bind output fixture");
        let mut writer = out
            .pbf_writer(
                crate::write::compression::Compression::None,
                &header,
                crate::write::OutputBackend::Buffered,
                &run,
            )
            .unwrap();
        assert_eq!(out.output.target.session.state(), Session::Writing);
        run.invocation.cancel();
        let err = writer.write_primitive_block(&[]).unwrap_err();
        assert!(err.is_cancelled(), "{err}");
        assert_eq!(out.output.target.session.state(), Session::Failed);
        writer.flush().unwrap();
        assert_eq!(out.output.target.session.state(), Session::Failed);
    }

    #[test]
    fn a_reserved_name_is_refused_as_or_above_the_destination() {
        let dir = scratch();
        for name in [
            ".pbfhogg-tmp-1-0.out.pbf",
            ".pbfhogg-backup-1-0.out.pbf",
            ".pbfhogg-run-1-ab",
            ".geocode-build-3",
            "derive-creates-1.xml.tmp",
        ] {
            let err =
                Output::new(dir.path().join(name), Overwrite::Replace, &discard()).unwrap_err();
            assert!(
                matches!(output_error(&err), OutputError::ReservedName { .. }),
                "{name}: {err}"
            );
        }
        let backup = dir.path().join(".pbfhogg-backup-1-0.out.pbf");
        fs::create_dir(&backup).unwrap();
        fs::write(backup.join("out.pbf"), b"only copy").unwrap();
        let err = Output::new(backup.join("out.pbf"), Overwrite::Replace, &discard()).unwrap_err();
        assert!(matches!(
            output_error(&err),
            OutputError::ReservedName { .. }
        ));
        let err =
            OutputDir::new(backup.join("index"), Overwrite::Replace, None, &discard()).unwrap_err();
        assert!(matches!(
            output_error(&err),
            OutputError::ReservedName { .. }
        ));
        // Through a symlinked parent too.
        let link = dir.path().join("plain");
        std::os::unix::fs::symlink(&backup, &link).unwrap();
        let err = Output::new(link.join("out.pbf"), Overwrite::Replace, &discard()).unwrap_err();
        assert!(matches!(
            output_error(&err),
            OutputError::ReservedName { .. }
        ));
        assert_eq!(fs::read(backup.join("out.pbf")).unwrap(), b"only copy");
    }

    /// A directory to be replaced is refused, before any work and again
    /// before the swap, while it holds anything pbfhogg never deletes.
    #[test]
    fn a_directory_holding_leftovers_is_not_replaced() {
        let run = crate::host::Host::for_tests();
        use std::os::unix::ffi::OsStrExt;
        let dir = scratch();
        let index = dir.path().join("index");
        fs::create_dir_all(index.join("sub")).unwrap();
        fs::write(index.join("header"), b"index").unwrap();
        // Index scratch may go with it, but not what is inside it.
        let buckets = index.join(".buckets-level17");
        fs::create_dir_all(&buckets).unwrap();
        fs::write(buckets.join("000"), b"bucket").unwrap();
        let out = OutputDir::new(&index, Overwrite::Replace, None, &discard()).unwrap();
        drop(out);
        let nested = buckets.join(".pbfhogg-backup-123-0.previous");
        fs::create_dir(&nested).unwrap();
        let err = OutputDir::new(&index, Overwrite::Replace, None, &discard()).unwrap_err();
        let OutputError::HoldsLeftovers { entries, .. } = output_error(&err) else {
            panic!("expected a leftover refusal, got {err}");
        };
        assert_eq!(entries, std::slice::from_ref(&nested));
        fs::remove_dir(&nested).unwrap();
        // A backup deep inside, with a name that is not UTF-8.
        let mut name = b".pbfhogg-backup-1-0.".to_vec();
        name.push(0xff);
        let backup = index.join("sub").join(std::ffi::OsStr::from_bytes(&name));
        fs::create_dir(&backup).unwrap();
        fs::write(backup.join("previous"), b"only copy").unwrap();
        let err = OutputDir::new(&index, Overwrite::Replace, None, &discard()).unwrap_err();
        let OutputError::HoldsLeftovers { entries, .. } = output_error(&err) else {
            panic!("expected a leftover refusal, got {err}");
        };
        assert_eq!(entries, std::slice::from_ref(&backup));
        fs::remove_dir_all(&backup).unwrap();

        // Planted after construction: refused at publication, untouched.
        let out = OutputDir::new(&index, Overwrite::Replace, None, &discard()).unwrap();
        let out = out.bind(&run.invocation).expect("bind output fixture");
        stage_dir(&out, "header", b"new");
        let run = index.join(".pbfhogg-run-1-cd");
        fs::create_dir(&run).unwrap();
        let err = out.publish().unwrap_err();
        assert!(matches!(
            output_error(&err),
            OutputError::HoldsLeftovers { .. }
        ));
        assert!(run.exists());
        assert_eq!(fs::read(index.join("header")).unwrap(), b"index");
        assert!(others(dir.path(), &["index"]).is_empty());
    }

    /// Dropping a directory output never deletes something pbfhogg never
    /// deletes that ended up in its staging: it keeps the staging and warns.
    #[test]
    fn dropped_directory_staging_keeps_protected_entries() {
        let run = crate::host::Host::for_tests();
        let dir = scratch();
        let (sink, diagnostics) = recording();
        let out = OutputDir::new(
            dir.path().join("index"),
            Overwrite::Refuse,
            None,
            &diagnostics,
        )
        .unwrap();
        let out = out.bind(&run.invocation).expect("bind output fixture");
        let writer = out.writer().unwrap();
        let inner = writer.path().join(".pbfhogg-backup-1-0.x");
        fs::create_dir(&inner).unwrap();
        drop(writer);
        drop(out);
        assert!(inner.exists());
        let events = sink.0.lock().unwrap();
        assert_eq!(events.len(), 1, "{events:?}");
        assert_eq!(events[0].0, "output.cleanup");
        assert!(events[0].1.contains("is kept"), "{events:?}");
    }

    /// Cleanup trouble is reported while a panic unwinds, and a sink that
    /// panics then is contained instead of aborting the process: the
    /// original payload survives, the protected entry stays, and the
    /// handle reports the sink switched off.
    #[test]
    fn cleanup_reports_during_unwinding_and_contains_a_panicking_sink() {
        struct PanicsWhileUnwinding(Mutex<Vec<(&'static str, bool)>>);
        impl crate::host::DiagnosticSink for PanicsWhileUnwinding {
            fn event(&self, event: &crate::host::Event<'_>) {
                let unwinding = std::thread::panicking();
                self.0.lock().unwrap().push((event.key, unwinding));
                if unwinding {
                    std::panic::resume_unwind(Box::new("sink"));
                }
            }
        }
        let run = crate::host::Host::for_tests();
        let dir = scratch();
        let sink = Arc::new(PanicsWhileUnwinding(Mutex::new(Vec::new())));
        let diagnostics =
            Diagnostics::new(Arc::clone(&sink) as Arc<dyn crate::host::DiagnosticSink>);
        let out = OutputDir::new(
            dir.path().join("index"),
            Overwrite::Refuse,
            None,
            &diagnostics,
        )
        .unwrap();
        let out = out.bind(&run.invocation).expect("bind output fixture");
        let writer = out.writer().unwrap();
        let inner = writer.path().join(".pbfhogg-backup-1-0.x");
        fs::create_dir(&inner).unwrap();
        drop(writer);
        let caught = std::panic::catch_unwind(std::panic::AssertUnwindSafe(move || {
            let _out = out;
            std::panic::resume_unwind(Box::new("original"));
        }));
        let payload = match caught {
            Err(payload) => payload,
            Ok(()) => panic!("the closure unwinds"),
        };
        assert_eq!(payload.downcast_ref::<&str>(), Some(&"original"));
        assert!(inner.exists());
        assert_eq!(*sink.0.lock().unwrap(), [("output.cleanup", true)]);
        assert!(diagnostics.sink_failed());
    }

    /// A staging entry that cannot be removed is reported, not lost.
    #[test]
    fn a_staging_file_that_cannot_be_removed_is_reported() {
        let dir = scratch();
        let sub = dir.path().join("sub");
        fs::create_dir(&sub).unwrap();
        let (sink, diagnostics) = recording();
        let out = Output::new(sub.join("out"), Overwrite::Refuse, &diagnostics).unwrap();
        let staging = out.path().to_path_buf();
        let denial = match dir.deny_write(&sub) {
            Ok(guard) => guard,
            Err(reason) => {
                crate::test_support::skip(reason);
                return;
            }
        };
        drop(out);
        drop(denial);
        let events = sink.0.lock().unwrap();
        assert_eq!(events.len(), 1, "{events:?}");
        assert!(
            events[0].1.contains(&staging.display().to_string()),
            "{events:?}"
        );
    }

    /// A PBF writer's lease only finishes on a successful flush: a writer
    /// that was written to and never flushed cannot be published past.
    #[cfg(any(feature = "changes", feature = "subset", feature = "transform"))]
    #[test]
    fn a_pbf_writer_that_was_not_flushed_blocks_publication() {
        let run = crate::host::Host::for_tests();
        let dir = scratch();
        let dest = dir.path().join("out.osm.pbf");
        let host = run.entered();
        let header = crate::write::HeaderBuilder::new().build().unwrap();

        // A writer was started and has not reached a successful flush (a
        // `PbfWriter` dropped unflushed would trip its own test assertion, so
        // the bare lease stands in for it).
        let out = Output::new(&dest, Overwrite::Refuse, &discard()).unwrap();
        let out = out.bind(&run.invocation).expect("bind output fixture");
        let lease = out.output.begin_write().unwrap();
        let err = out.publish().unwrap_err();
        assert!(matches!(output_error(&err), OutputError::Unfinished { .. }));
        drop(lease);
        assert!(!dest.exists());

        let out = Output::new(&dest, Overwrite::Refuse, &discard())
            .unwrap()
            .bind(&run.invocation)
            .unwrap();
        let mut writer = crate::commands::pbf_output::writer_from_header_bytes(
            &out,
            crate::write::compression::Compression::None,
            &header,
            crate::write::OutputBackend::Buffered,
            &host,
        )
        .unwrap();
        writer.flush().unwrap();
        out.publish().unwrap();
        assert!(dest.exists());
        // Finishing is terminal: a flush that already failed is never
        // certified by a second one.
        let out = Output::new(
            dir.path().join("second.osm.pbf"),
            Overwrite::Refuse,
            &discard(),
        )
        .unwrap()
        .bind(&run.invocation)
        .unwrap();
        let mut writer = crate::commands::pbf_output::writer_from_header_bytes(
            &out,
            crate::write::compression::Compression::None,
            &header,
            crate::write::OutputBackend::Buffered,
            &host,
        )
        .unwrap();
        out.output.target.session.fail();
        writer.flush().unwrap();
        let err = out.publish().unwrap_err();
        assert!(matches!(output_error(&err), OutputError::Unfinished { .. }));
    }

    #[test]
    fn a_replaced_staging_file_is_refused() {
        let run = crate::host::Host::for_tests();
        let dir = scratch();
        let dest = dir.path().join("out");
        let out = Output::new(&dest, Overwrite::Refuse, &discard()).unwrap();
        let out = out.bind(&run.invocation).expect("bind output fixture");
        stage(&out, b"ours").unwrap();
        let staging = out.path().to_path_buf();
        fs::remove_file(&staging).unwrap();
        fs::write(&staging, b"someone else").unwrap();
        let err = out.publish().unwrap_err();
        assert!(matches!(
            output_error(&err),
            OutputError::StagingReplaced { .. }
        ));
        assert!(!dest.exists());
    }

    /// A directory output's staging root swapped for a symlink is refused,
    /// not followed, synced and installed as a link.
    #[test]
    fn a_replaced_staging_directory_is_refused() {
        let run = crate::host::Host::for_tests();
        let dir = scratch();
        let dest = dir.path().join("index");
        let elsewhere = dir.path().join("elsewhere");
        fs::create_dir(&elsewhere).unwrap();
        let out = OutputDir::new(&dest, Overwrite::Refuse, None, &discard()).unwrap();
        let out = out.bind(&run.invocation).expect("bind output fixture");
        let writer = out.writer().unwrap();
        fs::remove_dir(writer.path()).unwrap();
        std::os::unix::fs::symlink(&elsewhere, writer.path()).unwrap();
        writer.finish();
        let err = out.publish().unwrap_err();
        assert!(matches!(
            output_error(&err),
            OutputError::StagingReplaced { .. }
        ));
        assert_eq!(
            fs::symlink_metadata(&dest).map_err(|e| e.kind()).err(),
            Some(io::ErrorKind::NotFound)
        );
        assert!(elsewhere.is_dir());
    }

    /// A hook that fails a session (here: a write after the end of stream)
    /// stops the publication, though the session was finished when it began.
    #[test]
    fn a_session_failed_by_a_hook_is_not_published() {
        let run = crate::host::Host::for_tests();
        let dir = scratch();
        let dest = dir.path().join("out.osm.pbf");
        let host = run.entered();
        let header = crate::write::HeaderBuilder::new().build().unwrap();
        let out = Output::new(&dest, Overwrite::Refuse, &discard()).unwrap();
        let out = out.bind(&run.invocation).expect("bind output fixture");
        let mut writer = out
            .pbf_writer(
                crate::write::compression::Compression::None,
                &header,
                crate::write::OutputBackend::Buffered,
                &host,
            )
            .unwrap();
        writer.flush().unwrap();
        let writer = Mutex::new(writer);
        let out = out.before_publish(move || {
            crate::test_support::assert_err_kind!(
                writer.lock().unwrap().write_raw(b"late"),
                crate::ErrorKind::InvalidArgument { msg, .. } if msg.contains("no further writes are possible")
            );
        });
        let err = out.publish().unwrap_err();
        assert!(matches!(output_error(&err), OutputError::Unfinished { .. }));
        assert!(!dest.exists());
    }

    /// The hook runs when publication starts: nothing is installed yet and
    /// the staged bytes are all there. It is the point a timer stops at.
    #[test]
    fn before_publish_hooks_run_before_anything_is_installed() {
        let run = crate::host::Host::for_tests();
        let dir = scratch();
        let dest = dir.path().join("out");
        let seen = Arc::new(Mutex::new(Vec::new()));
        let out = Output::new(&dest, Overwrite::Refuse, &discard()).unwrap();
        let out = out.bind(&run.invocation).expect("bind output fixture");
        let mut writer = out.writer().unwrap();
        writer.write_all(b"data").unwrap();
        writer.finish().unwrap();
        let (probe_dest, probe_staging, log) =
            (dest.clone(), out.path().to_path_buf(), Arc::clone(&seen));
        let out = out.before_publish(move || {
            log.lock().unwrap().push((
                probe_dest.exists(),
                fs::read(&probe_staging).unwrap_or_default(),
            ));
        });
        out.publish().unwrap();
        assert_eq!(*seen.lock().unwrap(), vec![(false, b"data".to_vec())]);
        assert_eq!(fs::read(&dest).unwrap(), b"data");
    }

    /// A refused publication runs no hooks: the timer is not stopped for a
    /// publication that never starts.
    #[test]
    fn a_refused_publication_runs_no_hooks() {
        let run = crate::host::Host::for_tests();
        let dir = scratch();
        let out = Output::new(dir.path().join("out"), Overwrite::Refuse, &discard()).unwrap();
        let out = out.bind(&run.invocation).expect("bind output fixture");
        let _writer = out.writer().unwrap();
        let ran = Arc::new(Mutex::new(false));
        let flag = Arc::clone(&ran);
        let out = out.before_publish(move || *flag.lock().unwrap() = true);
        crate::test_support::assert_err_kind!(
            out.publish(),
            crate::ErrorKind::Output(OutputError::Unfinished { .. })
        );
        assert!(!*ran.lock().unwrap());
    }

    /// Counted on the run's own invocation, so exact: publication syncs the
    /// staged file and its directory (Unix only: elsewhere `sync_dir` is a
    /// no-op).
    #[cfg(unix)]
    #[test]
    fn publication_syncs_through_the_writer_metrics_funnel() {
        use std::sync::atomic::Ordering::Relaxed;
        let dir = scratch();
        let token = crate::host::Invocation::new();
        let out = Output::new(dir.path().join("out"), Overwrite::Refuse, &discard()).unwrap();
        let out = out.bind(&token).expect("bind output fixture");
        let mut writer = out.writer().unwrap();
        writer.write_all(b"data").unwrap();
        writer.finish().unwrap();
        out.publish().unwrap();
        assert_eq!(
            token
                .call()
                .unwrap()
                .metrics()
                .writer
                .sync_all_calls
                .load(Relaxed),
            2
        );
    }

    /// The walk before a backup's recursive removal: something pbfhogg
    /// never deletes that appeared in the old output after the last check
    /// keeps the backup whole, and the warning says why.
    #[test]
    fn a_backup_holding_protected_entries_is_kept() {
        let host = crate::host::Host::for_tests();
        let dir = scratch();
        let (sink, diagnostics) = recording();
        let mut target = Target::prepare(
            &dir.path().join("index"),
            Shape::Dir,
            Overwrite::Refuse,
            None,
            Staging::Beside,
            &diagnostics,
        )
        .unwrap();
        let container = dir.path().join(".pbfhogg-backup-1-0.index");
        let entry = container.join("index");
        let run = entry.join(".pbfhogg-run-1-ab");
        fs::create_dir_all(&run).unwrap();
        fs::write(entry.join("old-file"), b"old").unwrap();
        let backup = Backup { container, entry };
        target.remove_backup(0, &backup, &Faults::of(&host.invocation.call().unwrap()));
        drop(target);
        assert!(run.exists());
        assert_eq!(fs::read(backup.entry.join("old-file")).unwrap(), b"old");
        let events = sink.0.lock().unwrap();
        assert_eq!(events.len(), 1, "{events:?}");
        assert!(events[0].1.contains("is kept"), "{events:?}");
        assert!(
            events[0].1.contains(&run.display().to_string()),
            "{events:?}"
        );
    }

    /// The names in `dir` that pbfhogg leaves behind.
    fn leftovers(dir: &Path) -> Vec<String> {
        others(dir, &[])
            .into_iter()
            .filter(|name| crate::scratch::is_leftover_name(OsStr::new(name)))
            .collect()
    }

    /// With a staging directory the staging file lives there for the whole
    /// run, and nowhere beside the destination; publication empties it.
    #[test]
    fn a_staging_directory_holds_the_staging_file_and_nothing_beside_the_output() {
        let run = crate::host::Host::for_tests();
        let dir = scratch();
        let (stage_dir_path, out_dir) = (dir.path().join("stage"), dir.path().join("out"));
        fs::create_dir(&stage_dir_path).unwrap();
        fs::create_dir(&out_dir).unwrap();
        let dest = out_dir.join("out.osm.pbf");
        let out = Output::with_staging(
            &dest,
            Overwrite::Refuse,
            Staging::Dir(&stage_dir_path),
            &discard(),
        )
        .unwrap();
        let out = out.bind(&run.invocation).expect("bind output fixture");
        assert_eq!(out.path().parent(), Some(stage_dir_path.as_path()));
        assert!(
            out.path()
                .file_name()
                .unwrap()
                .to_string_lossy()
                .ends_with(".out.osm.pbf")
        );
        assert!(
            others(&out_dir, &[]).is_empty(),
            "nothing beside the output"
        );
        stage(&out, b"new").unwrap();
        out.publish().unwrap();
        assert_eq!(fs::read(&dest).unwrap(), b"new");
        assert!(others(&out_dir, &["out.osm.pbf"]).is_empty());
        assert!(others(&stage_dir_path, &[]).is_empty());
    }

    /// A run that fails or is dropped before publication removes its staging
    /// file from the staging directory, as it would beside the output.
    #[test]
    fn a_dropped_output_removes_its_entry_from_the_staging_directory() {
        let run = crate::host::Host::for_tests();
        let dir = scratch();
        let stage_dir_path = dir.path().join("stage");
        fs::create_dir(&stage_dir_path).unwrap();
        let out_dir = dir.path().join("out");
        fs::create_dir(&out_dir).unwrap();
        let out = Output::with_staging(
            out_dir.join("o.pbf"),
            Overwrite::Refuse,
            Staging::Dir(&stage_dir_path),
            &discard(),
        )
        .unwrap();
        let out = out.bind(&run.invocation).expect("bind output fixture");
        stage(&out, b"partial").unwrap();
        assert_eq!(leftovers(&stage_dir_path).len(), 1);
        drop(out);
        assert!(others(&stage_dir_path, &[]).is_empty());
        assert!(others(&out_dir, &[]).is_empty());
    }

    /// A directory output's staging container goes in the staging
    /// directory; replacing an existing index keeps its backup beside the
    /// index, never in the staging directory, and both are gone after a
    /// successful replacement.
    #[test]
    fn a_directory_output_stages_in_the_staging_directory_and_backs_up_beside_itself() {
        let run = crate::host::Host::for_tests();
        let dir = scratch();
        let stage_dir_path = dir.path().join("stage");
        fs::create_dir(&stage_dir_path).unwrap();
        let dest = dir.path().join("index");
        fs::create_dir(&dest).unwrap();
        fs::write(dest.join("old"), b"old").unwrap();
        let out = OutputDir::with_staging(
            &dest,
            Overwrite::Replace,
            None,
            Staging::Dir(&stage_dir_path),
            &discard(),
        )
        .unwrap();
        let out = out.bind(&run.invocation).expect("bind output fixture");
        assert_eq!(leftovers(&stage_dir_path).len(), 1);
        assert!(leftovers(dir.path()).is_empty());
        stage_dir(&out, "new", b"new");
        out.publish().unwrap();
        assert_eq!(fs::read(dest.join("new")).unwrap(), b"new");
        assert!(!dest.join("old").exists());
        assert!(others(&stage_dir_path, &[]).is_empty());
        assert!(others(dir.path(), &["index", "stage"]).is_empty());
    }

    /// Every refusal happens at construction and reserves nothing: a staging
    /// directory that is not a directory, is missing, is or contains the
    /// output's directory, or lies inside the directory output it stages.
    #[test]
    fn an_unusable_staging_directory_is_refused_before_anything_is_reserved() {
        let dir = scratch();
        let out_dir = dir.path().join("out");
        fs::create_dir(&out_dir).unwrap();
        let dest = out_dir.join("o.pbf");
        let problem = |err: &Error| match output_error(err) {
            OutputError::StagingDir { problem, .. } => *problem,
            other => panic!("expected a staging-directory refusal, got {other:?}"),
        };

        let file = dir.path().join("plain-file");
        fs::write(&file, b"x").unwrap();
        let err = Output::with_staging(&dest, Overwrite::Refuse, Staging::Dir(&file), &discard())
            .unwrap_err();
        assert_eq!(problem(&err), StagingProblem::NotADirectory);
        // The text names no front-end flag.
        assert!(!err.to_string().contains("--"), "{err}");

        let missing = dir.path().join("missing");
        let err =
            Output::with_staging(&dest, Overwrite::Refuse, Staging::Dir(&missing), &discard())
                .unwrap_err();
        assert_eq!(problem(&err), StagingProblem::Missing);
        assert!(err.to_string().contains("missing"), "{err}");
        let dangling = dir.path().join("dangling");
        std::os::unix::fs::symlink(&missing, &dangling).unwrap();
        let err = Output::with_staging(
            &dest,
            Overwrite::Refuse,
            Staging::Dir(&dangling),
            &discard(),
        )
        .unwrap_err();
        assert_eq!(problem(&err), StagingProblem::Missing);

        // The output's own directory, and any directory above it.
        for holder in [&out_dir, &dir.path().to_path_buf()] {
            let err =
                Output::with_staging(&dest, Overwrite::Refuse, Staging::Dir(holder), &discard())
                    .unwrap_err();
            assert_eq!(
                problem(&err),
                StagingProblem::HoldsDestination,
                "{holder:?}"
            );
        }
        // Through a symlink too.
        let link = dir.path().join("link-to-out");
        std::os::unix::fs::symlink(&out_dir, &link).unwrap();
        let err = Output::with_staging(&dest, Overwrite::Refuse, Staging::Dir(&link), &discard())
            .unwrap_err();
        assert_eq!(problem(&err), StagingProblem::HoldsDestination);

        // Inside a directory output, which publication replaces.
        let index = dir.path().join("index");
        fs::create_dir_all(index.join("sub")).unwrap();
        let err = OutputDir::with_staging(
            &index,
            Overwrite::Replace,
            None,
            Staging::Dir(&index.join("sub")),
            &discard(),
        )
        .unwrap_err();
        assert_eq!(problem(&err), StagingProblem::InsideDestination);

        assert!(others(&out_dir, &[]).is_empty());
        assert_eq!(others(&index, &[]), ["sub"]);
        assert!(others(&index.join("sub"), &[]).is_empty());
    }

    /// A staging directory below the output's directory is allowed: removing
    /// it deletes neither the output nor a backup beside it.
    #[test]
    fn a_staging_directory_below_the_output_directory_is_accepted() {
        let run = crate::host::Host::for_tests();
        let dir = scratch();
        let below = dir.path().join(".stage");
        fs::create_dir(&below).unwrap();
        let dest = dir.path().join("o.pbf");
        let out = Output::with_staging(&dest, Overwrite::Refuse, Staging::Dir(&below), &discard())
            .unwrap();
        let out = out.bind(&run.invocation).expect("bind output fixture");
        stage(&out, b"x").unwrap();
        out.publish().unwrap();
        assert_eq!(fs::read(&dest).unwrap(), b"x");
        assert!(others(&below, &[]).is_empty());
    }

    /// A set is checked against every member's directory before any member
    /// is reserved: one member the staging directory holds refuses the set
    /// and leaves nothing in the staging directory. The staging directory is
    /// made read-only for the refusal, so reserving the first member before
    /// the second is checked would fail with a permission error instead of
    /// the staging refusal: the error kind proves the order.
    #[test]
    fn a_set_checks_the_staging_directory_against_every_member_first() {
        let run = crate::host::Host::for_tests();
        let dir = scratch();
        let stage_dir_path = dir.path().join("stage");
        fs::create_dir_all(stage_dir_path.join("inner")).unwrap();
        let fine = dir.path().join("a.pbf");
        let held = stage_dir_path.join("inner").join("b.pbf");
        let denial = match dir.deny_write(&stage_dir_path) {
            Ok(guard) => guard,
            Err(reason) => {
                crate::test_support::skip(reason);
                return;
            }
        };
        let err = OutputSet::files_with_staging(
            [&fine, &held],
            Overwrite::Refuse,
            Staging::Dir(&stage_dir_path),
            &discard(),
        )
        .unwrap_err();
        drop(denial);
        let refused_by_check = matches!(
            output_error(&err),
            OutputError::StagingDir {
                problem: StagingProblem::HoldsDestination,
                ..
            }
        );
        assert!(refused_by_check, "{err}");
        assert_eq!(others(&stage_dir_path, &[]), ["inner"]);
        assert!(others(dir.path(), &["stage"]).is_empty());

        let other = dir.path().join("b.pbf");
        let set = OutputSet::files_with_staging(
            [&fine, &other],
            Overwrite::Refuse,
            Staging::Dir(&stage_dir_path),
            &discard(),
        )
        .unwrap();
        let set = set.bind(&run.invocation).expect("bind output fixture");
        assert_eq!(leftovers(&stage_dir_path).len(), 2);
        for member in set.iter() {
            stage(member, b"m").unwrap();
        }
        set.publish().unwrap();
        assert_eq!(others(&stage_dir_path, &[]), ["inner"]);
        assert_eq!(fs::read(&fine).unwrap(), b"m");
        assert_eq!(fs::read(&other).unwrap(), b"m");
    }

    /// The rename probe finds nothing to refuse between directories of one
    /// mount, spelled plainly, relatively or through a symlink, and renames
    /// nothing. Its bind-mount answer, the case it exists for, is pinned
    /// end to end by the CLI test that stages across a bind mount.
    #[test]
    fn the_rename_probe_passes_directories_of_one_mount_and_moves_nothing() {
        let dir = scratch();
        let (a, b) = (dir.path().join("a"), dir.path().join("b"));
        fs::create_dir(&a).unwrap();
        fs::create_dir(&b).unwrap();
        let link = dir.path().join("link-to-a");
        std::os::unix::fs::symlink(&a, &link).unwrap();
        assert!(!rename_refused_between(&a, &b));
        assert!(!rename_refused_between(&b, &a));
        assert!(!rename_refused_between(&link, &b));
        assert!(!rename_refused_between(&a, &a));
        assert!(!rename_refused_between(&a, dir.path()));
        assert_eq!(others(dir.path(), &[]), ["a", "b", "link-to-a"]);
        assert!(others(&a, &[]).is_empty() && others(&b, &[]).is_empty());
    }

    /// A directory on another mount is refused by the probe as well as by
    /// the device; `/proc` is one wherever this test can see it as such.
    #[cfg(target_os = "linux")]
    #[test]
    fn the_rename_probe_refuses_a_directory_on_another_mount() {
        let dir = scratch();
        let proc = Path::new("/proc");
        match (device_of(proc), device_of(dir.path())) {
            (Ok(p), Ok(d)) if p != d => {}
            _ => {
                crate::test_support::skip("/proc is unavailable or not on a different device");
                return;
            }
        }
        assert!(rename_refused_between(proc, dir.path()));
        assert!(rename_refused_between(dir.path(), proc));
    }

    #[cfg(pbfhogg_test_hooks)]
    mod faults {
        use super::*;
        use crate::host::Invocation;

        /// A token of the test's own with `faults` armed: publication faults
        /// ride the token, so every scenario gets one.
        fn armed(faults: &[PublishFault]) -> Invocation {
            let token = Invocation::new();
            for fault in faults {
                token.faults().arm_publish_fault(*fault);
            }
            token
        }

        /// The armed fault itself is what failed the publish. Its kind is
        /// `Internal` (`injected`) or the I/O error a sync fault fakes, so
        /// the bar is the fault's own text: every armed fault's report names
        /// itself injected.
        fn assert_injected<T>(result: Result<T>) {
            match result {
                Ok(_) => panic!("expected the injected publication fault, got Ok"),
                Err(err) => assert!(
                    err.report().contains("injected "),
                    "expected the injected publication fault, got: {err}"
                ),
            }
        }

        /// A group that fails after one member was installed rolls it back
        /// out of the destination and into the staging directory, where
        /// dropping it removes it: nothing is left beside the outputs, and
        /// the staging directory is empty again.
        #[test]
        fn a_rolled_back_group_leaves_its_staging_only_in_the_staging_directory() {
            let dir = scratch();
            let stage_dir_path = dir.path().join("stage");
            fs::create_dir(&stage_dir_path).unwrap();
            let a = dir.path().join("a.pbf");
            let b = dir.path().join("b.pbf");
            let set = OutputSet::files_with_staging(
                [&a, &b],
                Overwrite::Refuse,
                Staging::Dir(&stage_dir_path),
                &discard(),
            )
            .unwrap();
            let token = armed(&[PublishFault::AfterInstalled(0)]);
            let set = set.bind(&token).expect("bind output fixture");
            for member in set.iter() {
                stage(member, b"m").unwrap();
            }
            assert_injected(set.publish());
            assert!(!a.exists() && !b.exists());
            assert!(others(dir.path(), &["stage"]).is_empty());
            assert!(others(&stage_dir_path, &[]).is_empty());
        }

        /// A cross-mount refusal at publication, as the typed staging-directory
        /// error carrying the kernel's answer.
        fn assert_cross_mount_refusal(err: &Error, stage_dir_path: &Path, dest: &Path) {
            let OutputError::StagingDir {
                dir,
                destination,
                problem,
                source,
            } = output_error(err)
            else {
                panic!("expected a staging-directory refusal, got {err}");
            };
            assert_eq!(*problem, StagingProblem::OtherMount);
            assert_eq!(dir, stage_dir_path);
            assert_eq!(destination, dest);
            assert_eq!(
                source.as_ref().and_then(io::Error::raw_os_error),
                Some(libc::EXDEV)
            );
            let report = err.report();
            assert!(
                report.contains(&stage_dir_path.display().to_string()),
                "{report}"
            );
            assert!(!report.contains("--"), "names no front-end flag: {report}");
        }

        /// A rename out of a staging directory refused as crossing a mount
        /// at publication, which the construction check missed, is the typed
        /// staging-directory refusal naming the directory, on the exclusive
        /// rename and on the link fallback alike (never "the filesystem has
        /// no hard links"); nothing is published and nothing is left.
        #[test]
        fn a_cross_mount_refusal_at_publication_names_the_staging_directory() {
            for link_fallback in [false, true] {
                let dir = scratch();
                let stage_dir_path = dir.path().join("stage");
                fs::create_dir(&stage_dir_path).unwrap();
                let dest = dir.path().join("out.osm.pbf");
                let out = Output::with_staging(
                    &dest,
                    Overwrite::Refuse,
                    Staging::Dir(&stage_dir_path),
                    &discard(),
                )
                .unwrap();
                let token = if link_fallback {
                    armed(&[PublishFault::ForceLinkFallback, PublishFault::CrossMount(0)])
                } else {
                    armed(&[PublishFault::CrossMount(0)])
                };
                let out = out.bind(&token).expect("bind output fixture");
                stage(&out, b"new").unwrap();
                let err = out.publish().unwrap_err();
                assert_cross_mount_refusal(&err, &stage_dir_path, &dest);
                assert!(!dest.exists());
                assert!(others(dir.path(), &["stage"]).is_empty());
                assert!(others(&stage_dir_path, &[]).is_empty());
            }
        }

        /// Without a staging directory the same answer keeps its old
        /// classification: a plain publication failure from the rename, and
        /// a filesystem without exclusive publication from the link.
        #[test]
        fn a_cross_mount_answer_without_a_staging_directory_is_not_attributed_to_one() {
            let dir = scratch();
            let dest = dir.path().join("out.osm.pbf");
            let out = Output::new(&dest, Overwrite::Refuse, &discard()).unwrap();
            let token = armed(&[PublishFault::CrossMount(0)]);
            let out = out.bind(&token).expect("bind output fixture");
            stage(&out, b"new").unwrap();
            let err = out.publish().unwrap_err();
            assert!(!matches!(err.kind(), crate::ErrorKind::Output(_)), "{err}");
            assert!(err.report().contains("cannot publish"), "{err}");

            let out = Output::new(&dest, Overwrite::Refuse, &discard()).unwrap();
            let token = armed(&[PublishFault::ForceLinkFallback, PublishFault::CrossMount(0)]);
            let out = out.bind(&token).expect("bind output fixture");
            stage(&out, b"new").unwrap();
            let err = out.publish().unwrap_err();
            assert!(matches!(
                output_error(&err),
                OutputError::ExclusivePublishUnsupported { .. }
            ));
            assert!(!dest.exists());
            assert!(others(dir.path(), &[]).is_empty());
        }

        /// A replaced directory output whose install is refused after the
        /// previous index was moved to its backup: the previous index is
        /// restored, the backup removed, and the refusal is the typed one.
        #[test]
        fn a_cross_mount_refusal_after_the_backup_restores_the_previous_output() {
            let dir = scratch();
            let stage_dir_path = dir.path().join("stage");
            fs::create_dir(&stage_dir_path).unwrap();
            let dest = dir.path().join("index");
            fs::create_dir(&dest).unwrap();
            fs::write(dest.join("old"), b"old").unwrap();
            let out = OutputDir::with_staging(
                &dest,
                Overwrite::Replace,
                None,
                Staging::Dir(&stage_dir_path),
                &discard(),
            )
            .unwrap();
            let token = armed(&[PublishFault::CrossMount(0)]);
            let out = out.bind(&token).expect("bind output fixture");
            stage_dir(&out, "new", b"new");
            let err = out.publish().unwrap_err();
            assert_cross_mount_refusal(&err, &stage_dir_path, &dest);
            assert_eq!(fs::read(dest.join("old")).unwrap(), b"old");
            assert!(!dest.join("new").exists());
            assert!(others(dir.path(), &["index", "stage"]).is_empty());
            assert!(others(&stage_dir_path, &[]).is_empty());
        }

        /// A group whose later member is refused rolls the earlier member
        /// back to the previous output; when the rollback cannot restore it,
        /// the incomplete rollback is reported with the typed refusal as its
        /// cause and the previous output kept in its backup.
        #[test]
        fn a_cross_mount_refusal_in_a_group_rolls_back_or_reports_what_is_kept() {
            for restore_fails in [false, true] {
                let dir = scratch();
                let stage_dir_path = dir.path().join("stage");
                fs::create_dir(&stage_dir_path).unwrap();
                let a = dir.path().join("a.pbf");
                let b = dir.path().join("b.pbf");
                fs::write(&a, b"old a").unwrap();
                fs::write(&b, b"old b").unwrap();
                let set = OutputSet::files_with_staging(
                    [&a, &b],
                    Overwrite::Replace,
                    Staging::Dir(&stage_dir_path),
                    &discard(),
                )
                .unwrap();
                let token = if restore_fails {
                    armed(&[PublishFault::CrossMount(1), PublishFault::Restore])
                } else {
                    armed(&[PublishFault::CrossMount(1)])
                };
                let set = set.bind(&token).expect("bind output fixture");
                for member in set.iter() {
                    stage(member, b"new").unwrap();
                }
                let err = set.publish().unwrap_err();
                if restore_fails {
                    let OutputError::RollbackIncomplete { unresolved, source } = output_error(&err)
                    else {
                        panic!("expected an incomplete rollback, got {err}");
                    };
                    assert_cross_mount_refusal(source, &stage_dir_path, &b);
                    // Neither previous output could be put back: each is
                    // kept in its own backup, named in the error.
                    let kept = others(dir.path(), &["a.pbf", "b.pbf", "stage"]);
                    assert_eq!(kept.len(), 2, "{kept:?}");
                    let mut previous = Vec::new();
                    for name in &kept {
                        assert!(name.starts_with(".pbfhogg-backup-"), "{kept:?}");
                        assert!(
                            unresolved.iter().any(|u| u.contains(name)),
                            "{unresolved:?}"
                        );
                        for inner in others(&dir.path().join(name), &[]) {
                            previous.push(fs::read(dir.path().join(name).join(inner)).unwrap());
                        }
                    }
                    previous.sort();
                    assert_eq!(previous, [b"old a".to_vec(), b"old b".to_vec()]);
                } else {
                    assert_cross_mount_refusal(&err, &stage_dir_path, &b);
                    assert_eq!(fs::read(&a).unwrap(), b"old a");
                    assert_eq!(fs::read(&b).unwrap(), b"old b");
                    assert!(others(dir.path(), &["a.pbf", "b.pbf", "stage"]).is_empty());
                }
                assert!(others(&stage_dir_path, &[]).is_empty());
            }
        }

        /// A replaced directory whose backup cannot be removed afterwards:
        /// the replacement still succeeds, and the warning names the backup.
        #[test]
        fn a_backup_that_cannot_be_removed_is_reported_not_fatal() {
            let dir = scratch();
            let dest = dir.path().join("index");
            fs::create_dir(&dest).unwrap();
            fs::write(dest.join("old-file"), b"old").unwrap();
            let (sink, diagnostics) = recording();
            let out = OutputDir::new(&dest, Overwrite::Replace, None, &diagnostics).unwrap();
            let token = armed(&[PublishFault::BackupRemoval]);
            let out = out.bind(&token).expect("bind output fixture");
            stage_dir(&out, "new-file", b"new");
            out.publish().unwrap();
            assert_eq!(fs::read(dest.join("new-file")).unwrap(), b"new");
            let events = sink.0.lock().unwrap();
            assert_eq!(events.len(), 1, "{events:?}");
            assert_eq!(events[0].0, "output.cleanup");
            assert!(events[0].1.contains("was published"), "{events:?}");
            let left = others(dir.path(), &["index"]);
            assert_eq!(left.len(), 1, "{left:?}");
            assert!(left[0].starts_with(".pbfhogg-backup-"), "{left:?}");
            assert!(events[0].1.contains(left[0].as_str()), "{events:?}");
            assert_eq!(
                fs::read(dir.path().join(&left[0]).join("index").join("old-file")).unwrap(),
                b"old",
                "the previous output is untouched"
            );
        }

        /// A failing parent sync means the replacement is not known to be
        /// durable, so the backup is not removed at all: it is kept, named in
        /// the error, and nothing is reported as a cleanup failure.
        #[test]
        fn an_unsynced_publication_keeps_and_names_the_backup() {
            let dir = scratch();
            let dest = dir.path().join("index");
            fs::create_dir(&dest).unwrap();
            fs::write(dest.join("old-file"), b"old").unwrap();
            let (sink, diagnostics) = recording();
            let out = OutputDir::new(&dest, Overwrite::Replace, None, &diagnostics).unwrap();
            let token = armed(&[PublishFault::DirSync]);
            let out = out.bind(&token).expect("bind output fixture");
            stage_dir(&out, "new-file", b"new");
            let err = out.publish().unwrap_err();
            let OutputError::Unsynced {
                kept, kept_synced, ..
            } = output_error(&err)
            else {
                panic!("expected an unsynced publication, got {err}");
            };
            assert!(kept_synced);
            let left = others(dir.path(), &["index"]);
            assert_eq!(left.len(), 1, "{left:?}");
            assert!(left[0].starts_with(".pbfhogg-backup-"), "{left:?}");
            assert_eq!(kept, &[dir.path().join(&left[0])]);
            assert!(err.to_string().contains(left[0].as_str()), "{err}");
            assert_eq!(
                fs::read(dir.path().join(&left[0]).join("index").join("old-file")).unwrap(),
                b"old",
                "the previous output is kept whole"
            );
            assert_eq!(fs::read(dest.join("new-file")).unwrap(), b"new");
            assert!(sink.0.lock().unwrap().is_empty());
        }

        /// A backup whose sync fails before the swap is an install failure:
        /// the previous output is put back and nothing new is installed.
        #[test]
        fn a_backup_that_cannot_be_made_durable_is_restored() {
            let dir = scratch();
            let dest = dir.path().join("index");
            fs::create_dir(&dest).unwrap();
            fs::write(dest.join("old-file"), b"old").unwrap();
            let out = OutputDir::new(&dest, Overwrite::Replace, None, &discard()).unwrap();
            let token = armed(&[PublishFault::BackupSync]);
            let out = out.bind(&token).expect("bind output fixture");
            stage_dir(&out, "new-file", b"new");
            assert_injected(out.publish());
            assert_eq!(fs::read(dest.join("old-file")).unwrap(), b"old");
            assert!(!dest.join("new-file").exists());
            assert!(others(dir.path(), &["index"]).is_empty());
        }

        fn staged_set(
            dir: &Path,
            overwrite: Overwrite,
            token: &crate::host::Invocation,
        ) -> (BoundOutputSet, PathBuf, PathBuf) {
            let a = dir.join("a.osm.pbf");
            let b = dir.join("b.osm.pbf");
            let set = OutputSet::files([&a, &b], overwrite, &discard()).unwrap();
            let set = set.bind(token).expect("bind output fixture");
            for member in set.iter() {
                stage(member, b"new").unwrap();
            }
            (set, a, b)
        }

        /// The latest failure a run can have - everything written, nothing
        /// installed - publishes nothing.
        #[test]
        fn a_failure_before_install_publishes_nothing() {
            let dir = scratch();
            let dest = dir.path().join("out.osm.pbf");
            fs::write(&dest, b"user data").unwrap();
            let out = Output::new(&dest, Overwrite::Replace, &discard()).unwrap();
            let token = armed(&[PublishFault::BeforeInstall]);
            let out = out.bind(&token).expect("bind output fixture");
            stage(&out, b"new").unwrap();
            assert_injected(out.publish());
            assert_eq!(fs::read(&dest).unwrap(), b"user data");
            assert!(others(dir.path(), &["out.osm.pbf"]).is_empty());
        }

        #[test]
        fn the_link_fallback_publishes_exclusively() {
            let dir = scratch();
            let dest = dir.path().join("out.osm.pbf");
            let out = Output::new(&dest, Overwrite::Refuse, &discard()).unwrap();
            let token = armed(&[PublishFault::ForceLinkFallback]);
            let out = out.bind(&token).expect("bind output fixture");
            stage(&out, b"new").unwrap();
            out.publish().unwrap();
            assert_eq!(fs::read(&dest).unwrap(), b"new");
            assert!(others(dir.path(), &["out.osm.pbf"]).is_empty());

            // Exclusive: an entry that appeared meanwhile is not replaced.
            let other = dir.path().join("other.osm.pbf");
            let out = Output::new(&other, Overwrite::Refuse, &discard()).unwrap();
            let token = armed(&[PublishFault::ForceLinkFallback]);
            let out = out.bind(&token).expect("bind output fixture");
            stage(&out, b"ours").unwrap();
            fs::write(&other, b"theirs").unwrap();
            let err = out.publish().unwrap_err();
            assert!(matches!(output_error(&err), OutputError::Exists { .. }));
            assert_eq!(fs::read(&other).unwrap(), b"theirs");
        }

        /// A failure after the link published the file rolls it back: the
        /// link committed it, so the rollback must remove it.
        #[test]
        fn a_failure_after_link_rolls_the_output_back() {
            let dir = scratch();
            let dest = dir.path().join("out.osm.pbf");
            let out = Output::new(&dest, Overwrite::Refuse, &discard()).unwrap();
            let token = armed(&[PublishFault::ForceLinkFallback, PublishFault::AfterLink]);
            let out = out.bind(&token).expect("bind output fixture");
            stage(&out, b"new").unwrap();
            assert_injected(out.publish());
            assert!(!dest.exists());
            assert!(others(dir.path(), &[]).is_empty());
        }

        /// A lone file renamed over its previous output has no backup, so
        /// that rename is a commit boundary: a failure after it keeps the
        /// new output, names it as what could not be undone, and leaves no
        /// backup or staging behind. Destroying it would destroy the only
        /// generation left.
        #[test]
        fn a_failure_after_an_unbacked_replacement_keeps_the_new_output() {
            let dir = scratch();
            let dest = dir.path().join("out.osm.pbf");
            fs::write(&dest, b"old").unwrap();
            let out = Output::new(&dest, Overwrite::Replace, &discard()).unwrap();
            let token = armed(&[PublishFault::AfterInstalled(0)]);
            let out = out.bind(&token).expect("bind output fixture");
            stage(&out, b"new").unwrap();
            let err = out.publish().unwrap_err();
            let OutputError::RollbackIncomplete { unresolved, .. } = output_error(&err) else {
                panic!("expected an incomplete rollback, got {err}");
            };
            assert_eq!(unresolved.len(), 1, "{unresolved:?}");
            assert!(
                unresolved[0].contains("remains published"),
                "{unresolved:?}"
            );
            assert!(!unresolved[0].contains("durability"), "{unresolved:?}");
            assert_eq!(fs::read(&dest).unwrap(), b"new");
            assert!(others(dir.path(), &["out.osm.pbf"]).is_empty());

            // A restore fault changes nothing: there is nothing to restore,
            // and the new output is never removed.
            let dir = scratch();
            let dest = dir.path().join("out.osm.pbf");
            fs::write(&dest, b"old").unwrap();
            let out = Output::new(&dest, Overwrite::Replace, &discard()).unwrap();
            let token = armed(&[PublishFault::AfterInstalled(0), PublishFault::Restore]);
            let out = out.bind(&token).expect("bind output fixture");
            stage(&out, b"new").unwrap();
            assert_injected(out.publish());
            assert_eq!(fs::read(&dest).unwrap(), b"new");
            assert!(others(dir.path(), &["out.osm.pbf"]).is_empty());
        }

        /// Replacing an absent destination displaced nothing, so a failure
        /// after the rename removes the new output and the error is the
        /// failure itself.
        #[test]
        fn a_failure_after_replacing_nothing_rolls_the_output_back() {
            let dir = scratch();
            let dest = dir.path().join("out.osm.pbf");
            let out = Output::new(&dest, Overwrite::Replace, &discard()).unwrap();
            let token = armed(&[PublishFault::AfterInstalled(0)]);
            let out = out.bind(&token).expect("bind output fixture");
            stage(&out, b"new").unwrap();
            let err = out.publish().unwrap_err();
            assert!(
                !matches!(
                    err.kind(),
                    crate::ErrorKind::Output(OutputError::RollbackIncomplete { .. })
                ),
                "{err}"
            );
            assert!(!dest.exists());
            assert!(others(dir.path(), &[]).is_empty());
        }

        #[test]
        fn a_group_failure_rolls_back_installed_members() {
            let dir = scratch();
            fs::write(dir.path().join("a.osm.pbf"), b"old a").unwrap();
            fs::write(dir.path().join("b.osm.pbf"), b"old b").unwrap();
            let token = armed(&[PublishFault::AfterInstalled(1)]);
            let (set, a, b) = staged_set(dir.path(), Overwrite::Replace, &token);
            assert_injected(set.publish());
            assert_eq!(fs::read(&a).unwrap(), b"old a");
            assert_eq!(fs::read(&b).unwrap(), b"old b");
            assert!(others(dir.path(), &["a.osm.pbf", "b.osm.pbf"]).is_empty());

            // Refuse: nothing existed, so a rolled-back group leaves nothing.
            let dir = scratch();
            let token = armed(&[PublishFault::AfterInstalled(0)]);
            let (set, a, b) = staged_set(dir.path(), Overwrite::Refuse, &token);
            assert_injected(set.publish());
            assert!(!a.exists() && !b.exists());
            assert!(others(dir.path(), &[]).is_empty());
        }

        /// The rules for a destination hold right before the rename, not
        /// only before the sync: a symlink put there meanwhile is refused and
        /// left alone, and the members already installed are rolled back. A
        /// previous output that cannot be put back is kept and named.
        #[test]
        fn a_symlink_that_appears_during_the_sync_is_refused() {
            for restore_fails in [false, true] {
                let dir = scratch();
                let target = dir.path().join("target");
                fs::write(&target, b"target").unwrap();
                fs::write(dir.path().join("a.osm.pbf"), b"old a").unwrap();
                fs::write(dir.path().join("b.osm.pbf"), b"old b").unwrap();
                let faults: &[PublishFault] = if restore_fails {
                    &[PublishFault::Restore]
                } else {
                    &[]
                };
                let token = armed(faults);
                let (set, a, b) = staged_set(dir.path(), Overwrite::Replace, &token);
                let (link, to) = (b.clone(), target.clone());
                token.faults().on_publish_step(move |step| {
                    if step == PublishStep::StagedSynced {
                        fs::remove_file(&link).unwrap();
                        std::os::unix::fs::symlink(&to, &link).unwrap();
                    }
                });
                let err = set.publish().unwrap_err();
                assert_eq!(fs::read_link(&b).unwrap(), target);
                assert_eq!(fs::read(&target).unwrap(), b"target");
                let left = others(dir.path(), &["a.osm.pbf", "b.osm.pbf", "target"]);
                if restore_fails {
                    let OutputError::RollbackIncomplete { unresolved, .. } = output_error(&err)
                    else {
                        panic!("expected an incomplete rollback, got {err}");
                    };
                    assert_eq!(unresolved.len(), 1, "{unresolved:?}");
                    assert_eq!(left.len(), 1, "{left:?}");
                    assert!(unresolved[0].contains(left[0].as_str()), "{unresolved:?}");
                } else {
                    assert!(matches!(output_error(&err), OutputError::Symlink { .. }));
                    assert_eq!(fs::read(&a).unwrap(), b"old a");
                    assert!(left.is_empty(), "{left:?}");
                }
            }
        }

        /// A failure between moving the old output aside and installing the
        /// new one puts the old one back.
        #[test]
        fn a_failure_after_backup_restores_the_old_output() {
            let dir = scratch();
            let dest = dir.path().join("index");
            fs::create_dir(&dest).unwrap();
            fs::write(dest.join("old.bin"), b"old").unwrap();
            let out = OutputDir::new(&dest, Overwrite::Replace, None, &discard()).unwrap();
            let token = armed(&[PublishFault::AfterBackup]);
            let out = out.bind(&token).expect("bind output fixture");
            stage_dir(&out, "new.bin", b"new");
            assert_injected(out.publish());
            assert_eq!(fs::read(dest.join("old.bin")).unwrap(), b"old");
            assert!(!dest.join("new.bin").exists());
            assert!(others(dir.path(), &["index"]).is_empty());
        }

        /// When the rollback itself fails, the old output is kept - never
        /// deleted - and the error says where.
        #[test]
        fn a_failed_rollback_retains_the_old_output_and_names_it() {
            let dir = scratch();
            let a = dir.path().join("a.osm.pbf");
            let b = dir.path().join("b.osm.pbf");
            fs::write(&a, b"old a").unwrap();
            fs::write(&b, b"old b").unwrap();
            let token = armed(&[PublishFault::AfterInstalled(1), PublishFault::Restore]);
            let (set, _, _) = staged_set(dir.path(), Overwrite::Replace, &token);
            let err = set.publish().unwrap_err();
            let OutputError::RollbackIncomplete { unresolved, .. } = output_error(&err) else {
                panic!("expected an incomplete rollback, got {err}");
            };
            assert_eq!(unresolved.len(), 2, "{unresolved:?}");
            let backups: Vec<String> = others(dir.path(), &["a.osm.pbf", "b.osm.pbf"]);
            assert_eq!(backups.len(), 2, "{backups:?}");
            for backup in &backups {
                assert!(backup.starts_with(".pbfhogg-backup-"), "{backup}");
                assert!(err.to_string().contains(backup.as_str()), "{err}");
                let old: Vec<u8> = fs::read_dir(dir.path().join(backup))
                    .unwrap()
                    .map(|e| fs::read(e.unwrap().path()).unwrap())
                    .next()
                    .unwrap();
                assert!(old.starts_with(b"old "), "the old output survives");
            }
        }

        /// A directory whose swap fails and whose old generation cannot be
        /// put back keeps that old generation in its backup, and leaks no
        /// staging tree beside it.
        #[test]
        fn a_failed_directory_restore_keeps_the_backup_and_nothing_else() {
            let dir = scratch();
            let dest = dir.path().join("index");
            fs::create_dir(&dest).unwrap();
            fs::write(dest.join("old.bin"), b"old").unwrap();
            let out = OutputDir::new(&dest, Overwrite::Replace, None, &discard()).unwrap();
            let token = armed(&[PublishFault::AfterBackup, PublishFault::Restore]);
            let out = out.bind(&token).expect("bind output fixture");
            stage_dir(&out, "new.bin", b"new");
            let err = out.publish().unwrap_err();
            assert!(matches!(
                output_error(&err),
                OutputError::RollbackIncomplete { .. }
            ));
            let left = others(dir.path(), &[]);
            assert_eq!(left.len(), 1, "{left:?}");
            assert!(left[0].starts_with(".pbfhogg-backup-"), "{left:?}");
            assert!(err.to_string().contains(left[0].as_str()), "{err}");
        }

        /// A directory sync failure after the rename reports the output as
        /// published, and the output stays published.
        #[test]
        fn a_sync_failure_reports_a_published_output() {
            let dir = scratch();
            let dest = dir.path().join("out.osm.pbf");
            let out = Output::new(&dest, Overwrite::Refuse, &discard()).unwrap();
            let token = armed(&[PublishFault::DirSync]);
            let out = out.bind(&token).expect("bind output fixture");
            stage(&out, b"new").unwrap();
            let err = out.publish().unwrap_err();
            assert!(matches!(output_error(&err), OutputError::Unsynced { .. }));
            assert!(err.to_string().contains("was published"), "{err}");
            assert_eq!(fs::read(&dest).unwrap(), b"new");
        }

        /// The error of an output that is in place holds the operation's result,
        /// in its own type and whatever the error went through. No other failure of
        /// the publication does, nor an error that such a one only caused.
        #[test]
        fn an_unsynced_output_keeps_the_result() {
            let publish = |name: &str, fault| {
                let dir = scratch();
                let out = Output::new(dir.path().join(name), Overwrite::Refuse, &discard())
                    .unwrap()
                    .bind(&armed(&[fault]))
                    .unwrap();
                stage(&out, b"new").unwrap();
                out.publish_with(vec![7_u64, 8]).unwrap_err()
            };
            let err = publish("a", PublishFault::DirSync);
            assert_eq!(err.published_result::<Vec<u64>>(), Some(&vec![7, 8]));
            assert_eq!(err.published_result::<u64>(), None);
            let carried = Error::from(io::Error::from(err.clone().context("while testing")));
            assert_eq!(carried.published_result::<Vec<u64>>(), Some(&vec![7, 8]));
            let nested = Error::from(io::Error::new(
                io::ErrorKind::StorageFull,
                io::Error::from(err.clone()),
            ));
            assert_eq!(nested.published_result::<Vec<u64>>(), Some(&vec![7, 8]));
            let caused = Error::external(err);
            assert_eq!(caused.published_result::<Vec<u64>>(), None);

            let err = publish("b", PublishFault::BeforeInstall);
            assert_eq!(err.published_result::<Vec<u64>>(), None);
        }

        /// A directory taken back out of its destination whose previous
        /// generation then cannot be renamed back: the destination is empty,
        /// the previous generation is kept in its backup and named as such,
        /// and the new generation goes with the staging, so nothing else is
        /// left anywhere.
        #[test]
        fn a_directory_taken_out_but_not_restored_names_the_kept_previous_output() {
            let dir = scratch();
            let stage_dir_path = dir.path().join("stage");
            fs::create_dir(&stage_dir_path).unwrap();
            let dest = dir.path().join("index");
            fs::create_dir(&dest).unwrap();
            fs::write(dest.join("old.bin"), b"old").unwrap();
            let out = OutputDir::with_staging(
                &dest,
                Overwrite::Replace,
                None,
                Staging::Dir(&stage_dir_path),
                &discard(),
            )
            .unwrap();
            let token = armed(&[PublishFault::AfterInstalled(0), PublishFault::RestoreRename]);
            let out = out.bind(&token).expect("bind output fixture");
            stage_dir(&out, "new.bin", b"new");
            let err = out.publish().unwrap_err();
            let OutputError::RollbackIncomplete { unresolved, .. } = output_error(&err) else {
                panic!("expected an incomplete rollback, got {err}");
            };
            assert!(!dest.exists(), "the new generation was taken out");
            let left = others(dir.path(), &["stage"]);
            assert_eq!(left.len(), 1, "{left:?}");
            assert!(left[0].starts_with(".pbfhogg-backup-"), "{left:?}");
            assert_eq!(
                fs::read(dir.path().join(&left[0]).join("index").join("old.bin")).unwrap(),
                b"old"
            );
            assert_eq!(unresolved.len(), 1, "{unresolved:?}");
            assert!(
                unresolved[0].contains("previous output could not be restored"),
                "{unresolved:?}"
            );
            assert!(others(&stage_dir_path, &[]).is_empty());
        }

        /// The outcome of one replacing publication under
        /// [`Staging::DirWithBackups`]: what each destination's directory
        /// held at every announced step, and what is left.
        struct WithBackups {
            /// Entries other than a destination name seen in a destination's
            /// directory, with the step they were seen at.
            beside: Vec<String>,
            result: Result<()>,
            /// Every entry left in the staging directory.
            staged: Vec<String>,
            /// The diagnostics text.
            warnings: Vec<String>,
            stage_dir: PathBuf,
            /// Every announced step, with the entry count of each backup in
            /// the staging directory at that step (`moved-aside:0 [1]`).
            steps: Vec<String>,
            /// The syncs the publication made (`writer_sync_all_calls`).
            syncs: u64,
            /// What each destination holds afterwards: the new contents, the
            /// previous ones, or nothing.
            destinations: Vec<Option<Vec<u8>>>,
            /// Kept alive for the paths above.
            _dir: pbfhogg_test_scratch::TestScratch,
        }

        /// Replace either a directory output, or a two-member group whose
        /// members share a file name in two different directories (each
        /// with its own previous contents), with `faults` armed and the
        /// staging directory taking the backups. The destination
        /// directories are listed at every step publication announces.
        fn replace_with_backups(group: bool, faults: &[PublishFault]) -> WithBackups {
            replace_staged(group, faults, true)
        }

        /// [`replace_with_backups`], or with `backups_staged` false the same
        /// publication under `Staging::Dir` (whose backups go beside the
        /// destinations, so `beside` is not meaningful).
        #[allow(clippy::too_many_lines)]
        fn replace_staged(
            group: bool,
            faults: &[PublishFault],
            backups_staged: bool,
        ) -> WithBackups {
            let dir = scratch();
            let stage_root = dir.path().join("stage");
            fs::create_dir(&stage_root).unwrap();
            let name = if group { "out.osm.pbf" } else { "index" };
            let parents: Vec<PathBuf> = if group {
                vec![dir.path().join("p0"), dir.path().join("p1")]
            } else {
                vec![dir.path().join("p0")]
            };
            for (k, parent) in parents.iter().enumerate() {
                fs::create_dir(parent).unwrap();
                let dest = parent.join(name);
                if group {
                    fs::write(&dest, format!("old {k}")).unwrap();
                } else {
                    fs::create_dir(&dest).unwrap();
                    fs::write(dest.join("old.bin"), b"old").unwrap();
                }
            }
            let token = armed(faults);
            let beside = Arc::new(Mutex::new(Vec::new()));
            let heard = Arc::clone(&beside);
            let steps = Arc::new(Mutex::new(Vec::new()));
            let stepped = Arc::clone(&steps);
            let watched = parents.clone();
            let watched_stage = stage_root.clone();
            token.faults().on_publish_step(move |step| {
                for parent in &watched {
                    for entry in others(parent, &[name]) {
                        heard.lock().unwrap().push(format!("{step}: {entry}"));
                    }
                }
                // Each step with what the staging directory then holds: its
                // backups, each with how many entries are inside it.
                let mut backups: Vec<String> = others(&watched_stage, &[])
                    .into_iter()
                    .filter(|e| e.starts_with(".pbfhogg-backup-"))
                    .map(|e| others(&watched_stage.join(&e), &[]).len().to_string())
                    .collect();
                backups.sort();
                stepped
                    .lock()
                    .unwrap()
                    .push(format!("{step} [{}]", backups.join(",")));
            });
            let (sink, diagnostics) = recording();
            let staging = if backups_staged {
                Staging::DirWithBackups(&stage_root)
            } else {
                Staging::Dir(&stage_root)
            };
            let result = if group {
                let set = OutputSet::files_with_staging(
                    parents.iter().map(|p| p.join(name)),
                    Overwrite::Replace,
                    staging,
                    &diagnostics,
                )
                .unwrap();
                let set = set.bind(&token).expect("bind output fixture");
                for member in set.iter() {
                    stage(member, b"new").unwrap();
                }
                set.publish()
            } else {
                let out = OutputDir::with_staging(
                    parents[0].join(name),
                    Overwrite::Replace,
                    None,
                    staging,
                    &diagnostics,
                )
                .unwrap();
                let out = out.bind(&token).expect("bind output fixture");
                stage_dir(&out, "new.bin", b"new");
                out.publish()
            };
            let mut beside = beside.lock().unwrap().clone();
            for parent in &parents {
                for entry in others(parent, &[name]) {
                    beside.push(format!("after: {entry}"));
                }
            }
            let staged = others(&stage_root, &[]);
            let warnings = sink
                .0
                .lock()
                .unwrap()
                .iter()
                .map(|(_, m)| m.clone())
                .collect();
            let mut syncs = 0;
            token.for_each_counter(|counter, value| {
                if counter == "writer_sync_all_calls" {
                    syncs = value;
                }
            });
            let destinations = parents
                .iter()
                .map(|parent| {
                    let dest = parent.join(name);
                    if group {
                        fs::read(&dest).ok()
                    } else if dest.exists() {
                        let file = if dest.join("new.bin").exists() {
                            "new.bin"
                        } else {
                            "old.bin"
                        };
                        Some(fs::read(dest.join(file)).unwrap())
                    } else {
                        None
                    }
                })
                .collect();
            let steps = steps.lock().unwrap().clone();
            WithBackups {
                beside,
                result,
                staged,
                warnings,
                stage_dir: stage_root,
                steps,
                syncs,
                destinations,
                _dir: dir,
            }
        }

        /// With the staging directory taking backups, a replacing
        /// publication creates nothing beside a destination at any step, on
        /// success and on every failure path; whatever it keeps is in the
        /// staging directory, holds a previous generation whole, and is named
        /// by the error or a warning. A process killed at any step leaves
        /// exactly that step's state, so nothing beside a destination either.
        #[test]
        #[allow(clippy::type_complexity, clippy::too_many_lines)]
        fn backups_in_the_staging_directory_leave_nothing_beside_a_destination() {
            use PublishFault as F;
            const NEW: Option<&[u8]> = Some(b"new");
            const OLD: Option<&[u8]> = Some(b"old");
            const OLD0: Option<&[u8]> = Some(b"old 0");
            const OLD1: Option<&[u8]> = Some(b"old 1");
            // (form is a group, faults, succeeds, backups kept, what each
            // destination holds afterwards)
            let cases: Vec<(bool, Vec<F>, bool, usize, Vec<Option<&[u8]>>)> = vec![
                (false, vec![], true, 0, vec![NEW]),
                (true, vec![], true, 0, vec![NEW, NEW]),
                (false, vec![F::AfterBackup], false, 0, vec![OLD]),
                (false, vec![F::MoveAside], false, 0, vec![OLD]),
                (false, vec![F::BackupSync], false, 0, vec![OLD]),
                (false, vec![F::BackupLinkSync], false, 0, vec![OLD]),
                (true, vec![F::BackupLinkSync], false, 0, vec![OLD0, OLD1]),
                (
                    false,
                    vec![F::BackupLinkSync, F::Restore],
                    false,
                    1,
                    vec![None],
                ),
                (false, vec![F::CrossMount(0)], false, 0, vec![OLD]),
                (false, vec![F::AfterInstalled(0)], false, 0, vec![OLD]),
                (
                    false,
                    vec![F::AfterInstalled(0), F::RestoreRename],
                    false,
                    1,
                    vec![None],
                ),
                (true, vec![F::AfterInstalled(1)], false, 0, vec![OLD0, OLD1]),
                (
                    true,
                    vec![F::AfterInstalled(1), F::Restore],
                    false,
                    2,
                    vec![NEW, NEW],
                ),
                (
                    true,
                    vec![F::CrossMount(1), F::Restore],
                    false,
                    2,
                    vec![NEW, None],
                ),
                (false, vec![F::DirSync], false, 1, vec![NEW]),
                (true, vec![F::DirSync], false, 2, vec![NEW, NEW]),
                (false, vec![F::BackupRemoval], true, 1, vec![NEW]),
                (true, vec![F::BackupRemoval], true, 2, vec![NEW, NEW]),
            ];
            for (group, faults, succeeds, kept, holds) in cases {
                let name = format!("group {group}, {faults:?}");
                let run = replace_with_backups(group, &faults);
                assert!(run.beside.is_empty(), "{name}: {:?}", run.beside);
                assert_eq!(run.result.is_ok(), succeeds, "{name}: {:?}", run.result);
                let holds: Vec<Option<Vec<u8>>> =
                    holds.iter().map(|h| h.map(<[u8]>::to_vec)).collect();
                assert_eq!(run.destinations, holds, "{name}");
                // The steps were heard, and the backups they describe were in
                // the staging directory as they happened: empty when reserved
                // and once restored, holding the previous output once moved.
                let moved = !faults.contains(&F::MoveAside);
                assert_eq!(
                    run.steps.iter().any(|s| s.starts_with("moved-aside:")),
                    moved,
                    "{name}: {:?}",
                    run.steps
                );
                for step in &run.steps {
                    let (label, counts) = step.split_once(" [").unwrap();
                    let counts: Vec<&str> = counts.trim_end_matches(']').split(',').collect();
                    let expect = if label.starts_with("moved-aside:") {
                        Some("1")
                    } else if label.starts_with("backup-reserved:")
                        || label.starts_with("restored:")
                    {
                        Some("0")
                    } else {
                        None
                    };
                    if let Some(expect) = expect {
                        assert!(counts.contains(&expect), "{name}: {step}");
                    }
                }
                let backups: Vec<&String> = run
                    .staged
                    .iter()
                    .filter(|e| e.starts_with(".pbfhogg-backup-"))
                    .collect();
                assert_eq!(backups.len(), kept, "{name}: {:?}", run.staged);
                assert_eq!(
                    run.staged.len(),
                    kept,
                    "{name}: only kept backups stay: {:?}",
                    run.staged
                );
                let told = match &run.result {
                    Ok(()) => run.warnings.join("\n"),
                    Err(err) => err.report(),
                };
                let mut previous = Vec::new();
                for backup in backups {
                    assert!(told.contains(backup.as_str()), "{name}: {told}");
                    for entry in others(&run.stage_dir.join(backup), &[]) {
                        let path = run.stage_dir.join(backup).join(entry);
                        previous.push(if group {
                            fs::read(path).unwrap()
                        } else {
                            fs::read(path.join("old.bin")).unwrap()
                        });
                    }
                }
                previous.sort();
                let whole: Vec<Vec<u8>> = match (group, kept) {
                    (_, 0) => vec![],
                    (false, _) => vec![b"old".to_vec()],
                    (true, _) => vec![b"old 0".to_vec(), b"old 1".to_vec()],
                };
                assert_eq!(previous, whole, "{name}: kept generations whole");
            }
        }

        /// A backup in the staging directory costs exactly one more sync
        /// than one beside its destination: the staging directory, after the
        /// container and before the destination's directory, once for every
        /// backup made (a second member's backup needs it again), and once
        /// more after a failed install whose restore failed, for the
        /// directory holding the kept backup. Under `Staging::Dir` that
        /// directory is the destination's, synced either way. Removing
        /// either sync, or the syncs after a failed install, makes the two
        /// placements' counts meet.
        #[test]
        fn a_backup_in_the_staging_directory_syncs_the_staging_directory() {
            use PublishFault as F;
            let cases: Vec<(bool, Vec<F>, u64)> = vec![
                (false, vec![], 1),
                (true, vec![], 2),
                (false, vec![F::BackupSync, F::Restore], 1),
                // Restored: no backup kept, nothing more to sync.
                (false, vec![F::BackupSync], 0),
            ];
            for (group, faults, extra) in cases {
                let beside = replace_staged(group, &faults, false);
                let staged = replace_staged(group, &faults, true);
                assert_eq!(
                    staged.syncs,
                    beside.syncs + extra,
                    "group {group}, {faults:?}: {} beside, {} staged",
                    beside.syncs,
                    staged.syncs
                );
            }
        }

        /// The new sync of the staging directory holding a backup is made
        /// only when the backup lives there: under `Staging::Dir` the fault
        /// that fails it never fires, and the replacement succeeds with its
        /// backup beside the destination, then removed.
        #[test]
        fn the_backup_link_sync_is_only_for_backups_in_the_staging_directory() {
            let dir = scratch();
            let stage_dir_path = dir.path().join("stage");
            fs::create_dir(&stage_dir_path).unwrap();
            let dest = dir.path().join("index");
            fs::create_dir(&dest).unwrap();
            fs::write(dest.join("old"), b"old").unwrap();
            let out = OutputDir::with_staging(
                &dest,
                Overwrite::Replace,
                None,
                Staging::Dir(&stage_dir_path),
                &discard(),
            )
            .unwrap();
            let token = armed(&[PublishFault::BackupLinkSync]);
            let out = out.bind(&token).expect("bind output fixture");
            stage_dir(&out, "new", b"new");
            out.publish().unwrap();
            assert_eq!(fs::read(dest.join("new")).unwrap(), b"new");
            assert!(others(dir.path(), &["index", "stage"]).is_empty());
            assert!(others(&stage_dir_path, &[]).is_empty());
        }

        /// A move into a backup in the staging directory refused as
        /// crossing a mount is the staging directory's refusal, typed as an
        /// install's; the previous output never moved. With the backup
        /// beside the destination the same answer stays a plain failure to
        /// move it aside.
        #[test]
        fn a_cross_mount_move_into_a_staged_backup_is_the_staging_directorys() {
            for with_backups in [true, false] {
                let dir = scratch();
                let stage_dir_path = dir.path().join("stage");
                fs::create_dir(&stage_dir_path).unwrap();
                let dest = dir.path().join("index");
                fs::create_dir(&dest).unwrap();
                fs::write(dest.join("old"), b"old").unwrap();
                let staging = if with_backups {
                    Staging::DirWithBackups(&stage_dir_path)
                } else {
                    Staging::Dir(&stage_dir_path)
                };
                let out =
                    OutputDir::with_staging(&dest, Overwrite::Replace, None, staging, &discard())
                        .unwrap();
                let token = armed(&[PublishFault::MoveAsideCrossMount]);
                let out = out.bind(&token).expect("bind output fixture");
                stage_dir(&out, "new", b"new");
                let err = out.publish().unwrap_err();
                if with_backups {
                    assert_cross_mount_refusal(&err, &stage_dir_path, &dest);
                } else {
                    assert!(!matches!(err.kind(), crate::ErrorKind::Output(_)), "{err}");
                    assert!(err.report().contains("aside"), "{err}");
                }
                assert_eq!(fs::read(dest.join("old")).unwrap(), b"old");
                assert!(others(dir.path(), &["index", "stage"]).is_empty());
                assert!(others(&stage_dir_path, &[]).is_empty());
            }
        }

        #[derive(Clone, Copy)]
        enum Form {
            File,
            Set,
            Dir,
        }

        /// Publish one output form with the given members already present
        /// and `faults` armed, recording every step the publication
        /// announces.
        fn trace(
            form: Form,
            overwrite: Overwrite,
            present: &[bool],
            faults: &[PublishFault],
        ) -> (Vec<String>, Result<()>) {
            let dir = scratch();
            let token = armed(faults);
            let steps = Arc::new(Mutex::new(Vec::new()));
            let heard = Arc::clone(&steps);
            token
                .faults()
                .on_publish_step(move |step| heard.lock().unwrap().push(step.to_string()));
            let names = ["a.osm.pbf", "b.osm.pbf"];
            let result = match form {
                Form::File | Form::Set => {
                    let count = if matches!(form, Form::File) { 1 } else { 2 };
                    let paths: Vec<PathBuf> =
                        names[..count].iter().map(|n| dir.path().join(n)).collect();
                    for (path, &here) in paths.iter().zip(present) {
                        if here {
                            fs::write(path, b"old").unwrap();
                        }
                    }
                    if count == 1 {
                        let out = Output::new(&paths[0], overwrite, &discard()).unwrap();
                        let out = out.bind(&token).expect("bind output fixture");
                        stage(&out, b"new").unwrap();
                        out.publish()
                    } else {
                        let set = OutputSet::files(&paths, overwrite, &discard()).unwrap();
                        let set = set.bind(&token).expect("bind output fixture");
                        for member in set.iter() {
                            stage(member, b"new").unwrap();
                        }
                        set.publish()
                    }
                }
                Form::Dir => {
                    let dest = dir.path().join("index");
                    if present[0] {
                        fs::create_dir(&dest).unwrap();
                        fs::write(dest.join("old.bin"), b"old").unwrap();
                    }
                    let out = OutputDir::new(&dest, overwrite, None, &discard()).unwrap();
                    let out = out.bind(&token).expect("bind output fixture");
                    stage_dir(&out, "new.bin", b"new");
                    out.publish()
                }
            };
            let steps = steps.lock().unwrap().clone();
            (steps, result)
        }

        /// The steps every output form announces, in order, on success and
        /// on each rollback path: the states a killed publication can leave
        /// are exactly the prefixes of these traces, which the CLI's
        /// in-publication kill tests walk.
        #[test]
        #[allow(clippy::too_many_lines, clippy::type_complexity)]
        fn every_publication_announces_its_namespace_steps_in_order() {
            use Form::{Dir, File, Set};
            use Overwrite::{Refuse, Replace};
            use PublishFault as F;
            let backed_up = |k: usize| {
                [
                    format!("backup-reserved:{k}"),
                    format!("moved-aside:{k}"),
                    format!("backup-synced:{k}"),
                ]
            };
            let swap = |k: usize| {
                let mut v = backed_up(k).to_vec();
                v.push(format!("installed:{k}"));
                v
            };
            let cases: Vec<(&str, Form, Overwrite, Vec<bool>, Vec<F>, bool, Vec<String>)> = vec![
                (
                    "file, refuse",
                    File,
                    Refuse,
                    vec![false],
                    vec![],
                    true,
                    s(&["staged-synced", "installed:0", "dirs-synced"]),
                ),
                (
                    "file, link fallback",
                    File,
                    Refuse,
                    vec![false],
                    vec![F::ForceLinkFallback],
                    true,
                    s(&[
                        "staged-synced",
                        "linked:0",
                        "staging-unlinked:0",
                        "dirs-synced",
                    ]),
                ),
                (
                    "file, link fallback, failure after link",
                    File,
                    Refuse,
                    vec![false],
                    vec![F::ForceLinkFallback, F::AfterLink],
                    false,
                    s(&["staged-synced", "linked:0", "uninstalled:0"]),
                ),
                (
                    "file, replace",
                    File,
                    Replace,
                    vec![true],
                    vec![],
                    true,
                    s(&["staged-synced", "installed:0", "dirs-synced"]),
                ),
                (
                    "file, replace, failure after install",
                    File,
                    Replace,
                    vec![true],
                    vec![F::AfterInstalled(0)],
                    false,
                    s(&["staged-synced", "installed:0"]),
                ),
                (
                    "file, replace nothing, failure after install",
                    File,
                    Replace,
                    vec![false],
                    vec![F::AfterInstalled(0)],
                    false,
                    s(&["staged-synced", "installed:0", "uninstalled:0"]),
                ),
                (
                    "set, replace",
                    Set,
                    Replace,
                    vec![true, true],
                    vec![],
                    true,
                    [
                        s(&["staged-synced"]),
                        swap(0),
                        swap(1),
                        s(&["dirs-synced", "backup-removed:0", "backup-removed:1"]),
                    ]
                    .concat(),
                ),
                (
                    "set, replace, only the second present",
                    Set,
                    Replace,
                    vec![false, true],
                    vec![],
                    true,
                    [
                        s(&["staged-synced", "installed:0"]),
                        swap(1),
                        s(&["dirs-synced", "backup-removed:1"]),
                    ]
                    .concat(),
                ),
                (
                    "set, replace, rolled back",
                    Set,
                    Replace,
                    vec![true, true],
                    vec![F::AfterInstalled(1)],
                    false,
                    [
                        s(&["staged-synced"]),
                        swap(0),
                        swap(1),
                        s(&[
                            "restored:1",
                            "backup-removed:1",
                            "restored:0",
                            "backup-removed:0",
                        ]),
                    ]
                    .concat(),
                ),
                (
                    "set, refuse, rolled back",
                    Set,
                    Refuse,
                    vec![false, false],
                    vec![F::AfterInstalled(1)],
                    false,
                    s(&[
                        "staged-synced",
                        "installed:0",
                        "installed:1",
                        "uninstalled:1",
                        "uninstalled:0",
                    ]),
                ),
                (
                    "dir, refuse",
                    Dir,
                    Refuse,
                    vec![false],
                    vec![],
                    true,
                    s(&[
                        "staged-synced",
                        "installed:0",
                        "dirs-synced",
                        "staging-removed:0",
                    ]),
                ),
                (
                    "dir, replace",
                    Dir,
                    Replace,
                    vec![true],
                    vec![],
                    true,
                    [
                        s(&["staged-synced"]),
                        swap(0),
                        s(&["dirs-synced", "backup-removed:0", "staging-removed:0"]),
                    ]
                    .concat(),
                ),
                (
                    "dir, replace, unsynced",
                    Dir,
                    Replace,
                    vec![true],
                    vec![F::DirSync],
                    false,
                    [
                        s(&["staged-synced"]),
                        swap(0),
                        s(&["dirs-synced", "staging-removed:0"]),
                    ]
                    .concat(),
                ),
                (
                    "dir, replace, failure after the backup",
                    Dir,
                    Replace,
                    vec![true],
                    vec![F::AfterBackup],
                    false,
                    s(&[
                        "staged-synced",
                        "backup-reserved:0",
                        "moved-aside:0",
                        "restored:0",
                        "backup-removed:0",
                    ]),
                ),
                (
                    "dir, replace, move aside fails",
                    Dir,
                    Replace,
                    vec![true],
                    vec![F::MoveAside],
                    false,
                    s(&["staged-synced", "backup-reserved:0", "backup-removed:0"]),
                ),
                (
                    "set, replace, second move aside fails",
                    Set,
                    Replace,
                    vec![false, true],
                    vec![F::MoveAside],
                    false,
                    s(&[
                        "staged-synced",
                        "installed:0",
                        "backup-reserved:1",
                        "backup-removed:1",
                        "uninstalled:0",
                    ]),
                ),
                (
                    "dir, replace, install refused",
                    Dir,
                    Replace,
                    vec![true],
                    vec![F::CrossMount(0)],
                    false,
                    [
                        s(&["staged-synced"]),
                        backed_up(0).to_vec(),
                        s(&["restored:0", "backup-removed:0"]),
                    ]
                    .concat(),
                ),
                (
                    "dir, replace, rolled back",
                    Dir,
                    Replace,
                    vec![true],
                    vec![F::AfterInstalled(0)],
                    false,
                    [
                        s(&["staged-synced"]),
                        swap(0),
                        s(&["uninstalled:0", "restored:0", "backup-removed:0"]),
                    ]
                    .concat(),
                ),
                (
                    "dir, replace, rolled back, restore rename fails",
                    Dir,
                    Replace,
                    vec![true],
                    vec![F::AfterInstalled(0), F::RestoreRename],
                    false,
                    [s(&["staged-synced"]), swap(0), s(&["uninstalled:0"])].concat(),
                ),
            ];
            for (name, form, overwrite, present, faults, succeeds, expected) in cases {
                let (steps, result) = trace(form, overwrite, &present, &faults);
                assert_eq!(result.is_ok(), succeeds, "{name}: {result:?}");
                assert_eq!(steps, expected, "{name}");
                for step in &steps {
                    let parsed: PublishStep = step.parse().unwrap();
                    assert_eq!(&parsed.to_string(), step, "{name}: spelling round trip");
                }
            }
        }

        fn s(steps: &[&str]) -> Vec<String> {
            steps.iter().map(|step| (*step).to_owned()).collect()
        }

        /// Every fault has one spelling, which the CLI's test hooks read.
        #[test]
        fn publication_faults_parse_from_their_spellings() {
            assert_eq!(
                "after-installed:1".parse::<PublishFault>().ok(),
                Some(PublishFault::AfterInstalled(1))
            );
            assert_eq!(
                "force-link-fallback".parse::<PublishFault>().ok(),
                Some(PublishFault::ForceLinkFallback)
            );
            crate::test_support::assert_err_kind!(
                "after-installed".parse::<PublishFault>(),
                crate::ErrorKind::InvalidArgument { msg, .. } if msg.contains("not a publication fault: after-installed"),
            );
            crate::test_support::assert_err_kind!(
                "restore:1".parse::<PublishFault>(),
                crate::ErrorKind::InvalidArgument { msg, .. } if msg.contains("not a publication fault: restore:1"),
            );
        }
    }
}
