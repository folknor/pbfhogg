//! Named inputs: an open file together with the path it was opened from, so
//! every error about it can say which file, and the one set of opens that
//! name the path when they fail.
//!
//! An `io::Error` from `open(2)` or `read(2)` carries no path. Reaching the
//! operator as a bare "Permission denied" or "No such file or directory" on
//! a command with several inputs (a config naming thirty region files, an ID
//! list, an expressions file, a geocode index's dozen data files) it says
//! nothing usable. Every library open of a caller-named input goes through
//! here (`clippy.toml` refuses the bare `std` calls across the library and
//! the CLI; the CLI's few direct reads of its own name the path in their
//! errors themselves), and
//! every pool that preads blobs a schedule names holds an [`InputFile`], so a
//! failure is located with the file, the blob ordinal and the byte offset.
//!
//! Locating is cold: nothing here runs per blob on success.
//!
//! # One input, one file, however many opens
//!
//! A command that reads its input in several passes opens it several times,
//! and on purpose: `posix_fadvise` advice and readahead state belong to an
//! open file description, so the header walker's `FADV_RANDOM`, a buffered
//! pass's `FADV_SEQUENTIAL` and a worker pool's plain body preads each keep
//! their own. Which advice a pool wants follows how its readers walk the
//! file, not which blobs it reads: a reader of contiguous runs needs plain
//! readahead, a per-blob dispatched pool is indifferent, and a pool handed
//! the walker's description reads under `RANDOM`
//! (`InputSource::open_random_access` has the measurements). Opening the path each time, though, resolves it each time, so
//! a file renamed over the input mid-run (an atomic replace by a downloader)
//! would be read partly from each file, with no error. A [`PinnedInput`]
//! closes that gap without merging any descriptions: it is taken once, at
//! the command's start, and every later open of that input is an
//! [`InputSource::Pinned`] open derived from it - a fresh description of the
//! pinned file, verified against it before use. See [`PinnedInput`] for what
//! it does and does not catch. A one-shot [`InputSource::Path`] open is what
//! a single-pass reader and a library entry point handed a bare path use.
//!
//! Scratch is not an input and does not open here: a run's own files are
//! created and read back through `crate::scratch`, whose `ScratchFile` is the
//! proof scratch eviction requires (those opens resolve their path too).

use std::fs::File;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use crate::error::{Error, Location, Result};

/// `failed to <what> <path>` context on a failed filesystem call, keeping
/// the original `io::Error` (its kind and OS error) as the cause.
#[cold]
fn named(what: &str, path: &Path, err: std::io::Error) -> Error {
    Error::from(err).context(format!("failed to {what} {}", path.display()))
}

/// `File::open`, naming `path` in the error.
#[allow(clippy::disallowed_methods)]
pub(crate) fn open(path: &Path) -> Result<File> {
    File::open(path).map_err(|e| named("open", path, e))
}

/// The refusal of an input that is not a regular file, for a reader that
/// needs one: a pin ([`PinnedInput::pin`]) and every reader opened from one.
#[cold]
fn not_regular(path: &Path) -> Error {
    Error::invalid_argument(format!(
        "{} is not a regular file: this read needs a regular file as input (a \
         FIFO, a socket or a device will not do); write the stream to a file \
         first and pass that",
        path.display()
    ))
}

/// `fs::read_to_string`, naming `path` in the error. Content that is not
/// UTF-8 is malformed input, not an I/O failure: every text input read here
/// (an expressions file, an ID list, an extract config or region file) has
/// to be text, so it is reported as invalid data, with the original error as
/// its cause.
#[allow(clippy::disallowed_methods)]
pub(crate) fn read_to_string(path: &Path) -> Result<String> {
    std::fs::read_to_string(path).map_err(|e| {
        if e.kind() == std::io::ErrorKind::InvalidData {
            Error::invalid_data_with(format!("failed to read {}", path.display()), e)
        } else {
            named("read", path, e)
        }
    })
}

/// `fs::metadata`, naming `path` in the error.
#[allow(clippy::disallowed_methods)]
pub(crate) fn metadata(path: &Path) -> Result<std::fs::Metadata> {
    std::fs::metadata(path).map_err(|e| named("stat", path, e))
}

/// Open the directory at `path` (following a symlink at `path` itself) as a
/// handle that [`open_at`] opens entries relative to, naming `path` in the
/// error.
#[cfg(unix)]
pub(crate) fn open_directory(path: &Path) -> Result<File> {
    use std::os::unix::fs::OpenOptionsExt;
    // A read-only open: `crate::read::input` is the one owner of these, and
    // the error names the path.
    #[allow(clippy::disallowed_methods)]
    std::fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_DIRECTORY)
        .open(path)
        .map_err(|e| named("open", path, e))
}

/// Open the entry `name` of the directory `dir` read-only, by `openat(2)`, so
/// the lookup resolves inside that directory inode whatever its path names
/// now. A symlink entry is refused (`O_NOFOLLOW`), so the file opened is the
/// directory's own entry. `label` names the entry in the error.
#[cfg(unix)]
pub(crate) fn open_at(dir: std::os::fd::BorrowedFd<'_>, name: &str, label: &Path) -> Result<File> {
    use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
    let c_name = std::ffi::CString::new(name).map_err(|_| {
        Error::invalid_data(format!("index entry name {name:?} contains a NUL byte"))
    })?;
    // SAFETY: `dir` is a live borrowed descriptor and `c_name` a
    // NUL-terminated string, both valid for the call.
    let fd = unsafe {
        libc::openat(
            dir.as_raw_fd(),
            c_name.as_ptr(),
            libc::O_RDONLY | libc::O_NOFOLLOW | libc::O_CLOEXEC,
        )
    };
    if fd < 0 {
        return Err(named("open", label, std::io::Error::last_os_error()));
    }
    // SAFETY: `openat` just returned `fd`, a new descriptor nothing else
    // owns; wrapping it makes this function its one owner. This is a
    // descriptor the library created, not an inherited one.
    Ok(File::from(unsafe { OwnedFd::from_raw_fd(fd) }))
}

/// Open `path` with exactly the kernel flags `flags` (`O_CLOEXEC` added), by
/// the raw `openat(2)` syscall. Not a reading open: it serves `O_PATH`
/// descriptors, which read nothing - `crate::scratch`'s mount-identity probe
/// (`O_PATH | O_NOFOLLOW` on a symlink) and the input pin's anchor. On musl
/// targets std's `OpenOptions` cannot ask for `O_PATH`: it masks custom flags
/// with `O_ACCMODE`, which there includes `O_PATH`, so the flag never reaches
/// the kernel. The probe then fails with `ELOOP` and the anchor becomes a
/// read open, which on a FIFO is a reader. `EINTR` is retried, as std does. It lives here because this module is the one owner of
/// adopting a descriptor `openat` just created.
#[cfg(target_os = "linux")]
pub(crate) fn open_raw(path: &Path, flags: libc::c_int) -> std::io::Result<std::os::fd::OwnedFd> {
    use std::os::fd::{FromRawFd, OwnedFd};
    use std::os::unix::ffi::OsStrExt;
    let c_path = std::ffi::CString::new(path.as_os_str().as_bytes())
        .map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidInput, e))?;
    let fd = loop {
        // SAFETY: `c_path` is a valid NUL-terminated string for the call.
        let fd = unsafe {
            libc::syscall(
                libc::SYS_openat,
                libc::AT_FDCWD,
                c_path.as_ptr(),
                flags | libc::O_CLOEXEC,
            )
        };
        if fd >= 0 {
            break fd;
        }
        let err = std::io::Error::last_os_error();
        if err.kind() != std::io::ErrorKind::Interrupted {
            return Err(err);
        }
    };
    // A nonnegative return is a descriptor, an int the syscall ABI widened.
    #[allow(clippy::cast_possible_truncation)]
    let fd = fd as libc::c_int;
    // SAFETY: `openat` just returned `fd`, a new descriptor nothing else
    // owns; wrapping it makes the caller its one owner.
    Ok(unsafe { OwnedFd::from_raw_fd(fd) })
}

/// Where an input is opened from: its path, resolved again by every open, or
/// a [`PinnedInput`] every open is derived from and verified against.
///
/// Deliberately not `AsRef<Path>`: a helper that took the path back out of a
/// pinned source and opened that would drop the pin without a trace.
/// [`Self::path`] is for naming the input, never for opening it.
#[derive(Clone, Copy, Debug)]
pub enum InputSource<'a> {
    /// The path, resolved again by every open: a single-pass reader, a
    /// library entry point handed a bare path.
    Path(&'a Path),
    /// A pinned input; see [`PinnedInput`].
    Pinned(&'a PinnedInput),
}

impl<'a> From<&'a Path> for InputSource<'a> {
    fn from(path: &'a Path) -> Self {
        Self::Path(path)
    }
}

impl<'a> From<&'a PathBuf> for InputSource<'a> {
    fn from(path: &'a PathBuf) -> Self {
        Self::Path(path.as_path())
    }
}

impl<'a> From<&'a Arc<Path>> for InputSource<'a> {
    fn from(path: &'a Arc<Path>) -> Self {
        Self::Path(path)
    }
}

impl<'a> From<&'a PinnedInput> for InputSource<'a> {
    fn from(pin: &'a PinnedInput) -> Self {
        Self::Pinned(pin)
    }
}

impl<'a> InputSource<'a> {
    /// The input's path, for naming it in diagnostics and errors.
    #[must_use]
    pub fn path(&self) -> &'a Path {
        match *self {
            Self::Path(path) => path,
            Self::Pinned(pin) => pin.path(),
        }
    }

    /// A new open file description of the input, for reading, with no
    /// advice applied. The error names the input.
    pub(crate) fn open(&self) -> Result<File> {
        match *self {
            Self::Path(path) => open(path),
            Self::Pinned(pin) => pin.open(),
        }
    }

    /// A new buffered open file description of the input for positional
    /// reads that skip, advised `posix_fadvise(RANDOM)` (attempted; a
    /// refusal is counted, not fatal) and given no other prefetch. The
    /// header walker opens here: it reads headers or windows with gaps, and
    /// kernel readahead would pull in the bodies it skips. The pools a walk
    /// hands its description to (`HeaderWalker::input`) read under this
    /// advice too, which keeps the scheduled file's identity for a
    /// [`Self::Path`] source; the generic `scan::classify` drivers add their
    /// own sliding `WILLNEED`, and custom consumers of a handed-off
    /// description may not.
    ///
    /// Not every scheduled read belongs here. A reader that walks a
    /// contiguous run of blobs is a sequential stream to the kernel, and
    /// this advice turns each of its reads into a synchronous demand read:
    /// advising altw external stage 2's per-bucket node-blob runs `RANDOM`
    /// tripled their summed pread time on europe (bygg, 2026-11-09, at
    /// `3d980bee`: 22.3 s to 68.1 s, stage 2 47.9 s to 53.0 s), so those
    /// pools keep a plain [`Self::open`]. Per-blob dispatched pools measured
    /// indifferent (reference/performance/read-pipeline.md, "Scheduled-read advice:
    /// RANDOM against plain").
    pub(crate) fn open_random_access(
        &self,
        invocation: &crate::host::Invocation,
    ) -> Result<BufferedInput> {
        let file = self.open()?;
        crate::fadvise::advise(&file, 0, 0, crate::fadvise::Hint::Random, invocation);
        Ok(BufferedInput(InputFile {
            file: Arc::new(file),
            path: Arc::from(self.path()),
            direct_align: None,
        }))
    }

    /// A new `O_DIRECT` open file description of the input and the
    /// alignment its reads must keep, as `crate::direct_io::open_for_read`
    /// returns them. Every failure names the input.
    #[cfg(feature = "linux-direct-io")]
    pub(crate) fn open_direct(
        &self,
        invocation: Option<&crate::host::Recorder>,
    ) -> Result<(File, usize)> {
        match *self {
            Self::Path(path) => crate::direct_io::open_for_read_verified(
                path,
                path,
                0,
                |_| Ok(()),
                |_| Ok(()),
                invocation,
            ),
            Self::Pinned(pin) => pin.open_direct(invocation),
        }
    }

    /// The input's metadata: of the pinned file for a pinned input, so a
    /// size or type read here describes the file the passes read.
    ///
    /// # Errors
    /// The `stat` failed; the error names the input.
    pub fn metadata(&self) -> Result<std::fs::Metadata> {
        match *self {
            Self::Path(path) => metadata(path),
            Self::Pinned(pin) => pin.metadata(),
        }
    }

    /// The input as a pin for a run under `host`: a path is pinned now (see
    /// [`PinnedInput::pin`]), a pinned input is shared as it is. A library
    /// entry point that opens its input more than once takes an
    /// `InputSource` and calls this, so a caller that composes several
    /// steps on one input (a CLI reading other inputs first) can pin it
    /// once, ahead of them, and hand the pin down.
    ///
    /// A shared pin is not taken again: it keeps the identity it was taken
    /// with and the host it was taken under (its fault plan, under
    /// `test-hooks`), whatever `host` says.
    ///
    /// # Errors
    /// As [`PinnedInput::pin`], for a path.
    pub fn pin(self, host: &crate::host::Host) -> Result<PinnedInput> {
        let host = &host.enter()?;
        match self {
            Self::Path(path) => PinnedInput::pin(path, host),
            Self::Pinned(pin) => Ok(pin.clone()),
        }
    }
}

/// One input of one run, pinned, so that every open of it during the run
/// reads the same file.
///
/// Taken once, at the start of a command that opens its input more than
/// once, before any other open of it; every later open goes through
/// [`InputSource::Pinned`] and yields a new open file description (its own
/// offset, flags, `posix_fadvise` advice and readahead state, exactly as an
/// open of the path would), of the pinned file. The pin itself holds one
/// descriptor for the run, which nothing reads or advises. Clones share it,
/// and it lives as long as the last clone.
///
/// How a later open reaches the pinned file:
///
/// - On Linux, when `/proc/self/fd` reopens the pin (checked once, with a
///   real open, when the pin is taken), every open goes through the pin's
///   `/proc/self/fd` entry, which names the pinned file itself whatever its
///   path names now. A file renamed over the input, or the input unlinked,
///   mid-run does not affect the run: it reads the file it started on.
/// - Otherwise (no usable procfs, another Unix) every open goes through the
///   path again, and an open that finds a different file there is refused
///   with [`ErrorKind::InputReplaced`](crate::ErrorKind::InputReplaced), so
///   the run stops rather than read some passes from each file. These opens
///   are non-blocking, so a FIFO put in the input's place cannot hang the
///   run, but the open itself still happens: a device put in its place
///   sees the open before it is refused. An `O_DIRECT` open that the
///   replacement makes fail (Linux refuses one on a FIFO, or on a
///   filesystem without direct I/O, with `EINVAL`) yields no file to check,
///   so the path is `stat`ed after the failure and another file there is
///   refused as `InputReplaced` too, not as direct I/O being unavailable.
///   That look comes after the failure and is best effort; an open failing
///   any other way (`EACCES`, say) is the ordinary I/O error it is.
///
/// Either way every descriptor is checked against the pin (`fstat`, device
/// and inode) before it is returned, and its `O_NONBLOCK` is cleared again.
///
/// What a pin does not catch: changes to the contents behind the same file
/// (an in-place rewrite or truncation), and a replacement before the pin was taken. A pin
/// identifies a file; it is not a snapshot of one. Where `std` reports no
/// device and inode (not Unix) nothing is verified: every open is a plain
/// open of the path. And a new description per open is what Linux gives:
/// where opening a path duplicates a description the caller already holds
/// (FreeBSD's `/dev/fd/N`, or a symlink to it), the pin and its opens alias
/// that description, and clearing `O_NONBLOCK` clears it on the caller's
/// too. Such a path is outside this contract.
///
/// Only a regular file can be pinned: a command that pins reads its input
/// more than once, and a FIFO, socket or character device does not serve
/// the same bytes twice. A block device is refused as well: its `st_size`
/// is zero, which the header walker would read as an empty file. On Linux the pin is an
/// `O_PATH` descriptor, so the pin itself runs no device open and needs no
/// read permission (the one-off procfs probe is a real read-only open of the
/// pinned file); an unreadable input fails at its first real open, naming
/// the path.
///
/// Off Unix a pin holds no descriptor, only the path: its opens and its
/// metadata go through the path, unverified.
#[derive(Clone, Debug)]
pub struct PinnedInput(Arc<Pin>);

struct Pin {
    path: Arc<Path>,
    #[cfg(unix)]
    anchor: File,
    #[cfg(unix)]
    identity: Identity,
    #[cfg(unix)]
    reopen: Reopen,
    /// Where the fault plan lives (see `crate::test_hooks`).
    #[cfg(pbfhogg_test_hooks)]
    cancel: crate::host::Invocation,
}

/// The path, never the anchor's descriptor (as `InputFile`'s `Debug`).
impl std::fmt::Debug for Pin {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Pin")
            .field("path", &self.path)
            .finish_non_exhaustive()
    }
}

/// `(st_dev, st_ino)`.
#[cfg(unix)]
type Identity = (u64, u64);

#[cfg(unix)]
fn identity_of(meta: &std::fs::Metadata) -> Identity {
    use std::os::unix::fs::MetadataExt;
    (meta.dev(), meta.ino())
}

/// How a pinned input's later opens reach the pinned file.
#[cfg(unix)]
#[derive(Clone, Debug, PartialEq, Eq)]
enum Reopen {
    /// Through `/proc/self/fd/<pin>`: the pinned file itself.
    Procfs,
    /// Through the path, verified.
    Path,
    /// A test-owned name of the pinned inode, independent of procfs.
    #[cfg(pbfhogg_test_hooks)]
    Injected(PathBuf),
}

/// A read-only, non-blocking open of `path` with `extra` flags; the caller
/// names the input in a failure.
#[cfg(unix)]
fn open_nonblocking(path: &Path, extra: i32) -> std::io::Result<File> {
    use std::os::unix::fs::OpenOptionsExt;
    // A read-only open: `crate::read::input` is the one owner of these, and
    // every caller names the input in the error.
    #[allow(clippy::disallowed_methods)]
    std::fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NONBLOCK | extra)
        .open(path)
}

/// Clear `O_NONBLOCK` on `file`'s description again, keeping every other
/// status flag (`O_DIRECT` among them) as the open set it.
#[cfg(unix)]
fn clear_nonblock(file: &File, path: &Path) -> Result<()> {
    use std::os::unix::io::AsRawFd;
    let fd = file.as_raw_fd();
    // SAFETY: `fd` stays open for the call (borrowed from `file`); F_GETFL
    // takes no argument.
    let flags = unsafe { libc::fcntl(fd, libc::F_GETFL) };
    if flags < 0 {
        return Err(named(
            "read the status flags of",
            path,
            std::io::Error::last_os_error(),
        ));
    }
    // SAFETY: as above; F_SETFL takes the new status flags as an int.
    if unsafe { libc::fcntl(fd, libc::F_SETFL, flags & !libc::O_NONBLOCK) } < 0 {
        return Err(named(
            "set the status flags of",
            path,
            std::io::Error::last_os_error(),
        ));
    }
    Ok(())
}

impl PinnedInput {
    /// Pin an input with a test-owned reopen name instead of probing procfs.
    /// `None` selects verified path reopening; `Some` must name the pinned
    /// inode (for example through a hard link kept alive by the test).
    /// Opens still create independent descriptions and verify identity,
    /// including direct opens. This does not simulate procfs availability.
    ///
    /// # Errors
    /// Pinning or opening the supplied name failed, or it names another file.
    #[cfg(all(unix, pbfhogg_test_hooks))]
    pub fn pin_with_reopen_path(
        path: &Path,
        reopen_path: Option<&Path>,
        host: &crate::host::Host,
    ) -> Result<Self> {
        let host = host.enter()?;
        let mut pin = Self::pin_with(path, &host.invocation, true)?;
        if let Some(reopen_path) = reopen_path {
            let probe = open_nonblocking(reopen_path, 0).map_err(|e| named("open", path, e))?;
            pin.verify(&probe)?;
            let inner = Arc::get_mut(&mut pin.0)
                .ok_or_else(|| Error::internal("new input pin is unexpectedly shared"))?;
            inner.reopen = Reopen::Injected(reopen_path.to_path_buf());
        }
        Ok(pin)
    }

    /// Pin `path` for a run under `host`.
    ///
    /// # Errors
    /// The path cannot be opened or `stat`ed, or names something other than
    /// a regular file; the error names it.
    pub fn pin(path: &Path, host: &crate::host::Host) -> Result<Self> {
        let host = &host.enter()?;
        Self::pin_in(path, &host.invocation)
    }

    /// Pin `path` under `invocation`, whose fault plan the pin's opens
    /// consult (see `crate::test_hooks`).
    pub(crate) fn pin_in(path: &Path, invocation: &crate::host::Invocation) -> Result<Self> {
        #[cfg(pbfhogg_test_hooks)]
        let force_path = invocation.faults().forces_pin_path_reopen();
        #[cfg(not(pbfhogg_test_hooks))]
        let force_path = false;
        Self::pin_with(path, invocation, force_path)
    }

    #[cfg(unix)]
    fn pin_with(
        path: &Path,
        invocation: &crate::host::Invocation,
        force_path: bool,
    ) -> Result<Self> {
        #[cfg(not(pbfhogg_test_hooks))]
        let _ = invocation;
        // On Linux the anchor is an `O_PATH` descriptor, which is no reader:
        // judging a FIFO must not become one, or a waiting writer connects
        // to it and what it writes is dropped when the anchor closes. It is
        // opened by the raw syscall because on musl std's `OpenOptions`
        // drops `O_PATH` (see `open_raw`), leaving a plain nonblocking read
        // open of the FIFO.
        #[cfg(target_os = "linux")]
        let anchor = open_raw(path, libc::O_RDONLY | libc::O_NONBLOCK | libc::O_PATH)
            .map(File::from)
            .map_err(|e| named("open", path, e))?;
        #[cfg(not(target_os = "linux"))]
        let anchor = open_nonblocking(path, 0).map_err(|e| named("open", path, e))?;
        let meta = anchor.metadata().map_err(|e| named("stat", path, e))?;
        let kind = meta.file_type();
        if !kind.is_file() {
            return Err(not_regular(path));
        }
        let identity = identity_of(&meta);
        let reopen = if !force_path && procfs_reopens(&anchor, identity) {
            Reopen::Procfs
        } else {
            Reopen::Path
        };
        Ok(Self(Arc::new(Pin {
            path: Arc::from(path),
            anchor,
            identity,
            reopen,
            #[cfg(pbfhogg_test_hooks)]
            cancel: invocation.clone(),
        })))
    }

    #[cfg(not(unix))]
    fn pin_with(
        path: &Path,
        invocation: &crate::host::Invocation,
        _force_path: bool,
    ) -> Result<Self> {
        #[cfg(not(pbfhogg_test_hooks))]
        let _ = invocation;
        let meta = metadata(path)?;
        if !meta.is_file() {
            return Err(not_regular(path));
        }
        Ok(Self(Arc::new(Pin {
            path: Arc::from(path),
            #[cfg(pbfhogg_test_hooks)]
            cancel: invocation.clone(),
        })))
    }

    /// The pinned input's path, as given.
    #[must_use]
    pub fn path(&self) -> &Path {
        &self.0.path
    }

    /// The pinned file's metadata (on Unix a live `fstat` of the pin; off
    /// Unix a `stat` of the path).
    ///
    /// # Errors
    /// The `stat` failed; the error names the input.
    pub fn metadata(&self) -> Result<std::fs::Metadata> {
        #[cfg(unix)]
        {
            self.0
                .anchor
                .metadata()
                .map_err(|e| named("stat", &self.0.path, e))
        }
        #[cfg(not(unix))]
        {
            metadata(&self.0.path)
        }
    }

    /// See [`InputSource::open`].
    pub(crate) fn open(&self) -> Result<File> {
        self.hooked(false, || self.open_verified())
    }

    /// See [`InputSource::open_direct`].
    #[cfg(feature = "linux-direct-io")]
    pub(crate) fn open_direct(
        &self,
        invocation: Option<&crate::host::Recorder>,
    ) -> Result<(File, usize)> {
        self.hooked(true, || {
            crate::direct_io::open_for_read_verified(
                &self.open_path(),
                &self.0.path,
                libc::O_NONBLOCK,
                |file| self.verify(file),
                |there| self.identify_refused(there),
                invocation,
            )
        })
    }

    /// What a direct open refused with `EINVAL` or `EOPNOTSUPP` found at
    /// `open_path`: [`ErrorKind::InputReplaced`](crate::ErrorKind::InputReplaced)
    /// when a `stat` there (following links, as the open did) shows another
    /// file, so a FIFO or a file on a filesystem without direct I/O put in
    /// the input's place is not reported as the platform refusing direct
    /// I/O. The pinned file, or a failed `stat`, keeps the open's own
    /// refusal. Through `/proc/self/fd` the `stat` reaches the pinned file
    /// itself, so there the refusal is always the platform's.
    #[cfg(all(unix, feature = "linux-direct-io"))]
    fn identify_refused(&self, open_path: &Path) -> Result<()> {
        // A metadata look, not an open: nothing put in the input's place
        // sees a second open.
        #[allow(clippy::disallowed_methods)]
        match std::fs::metadata(open_path) {
            Ok(meta) if identity_of(&meta) != self.0.identity => {
                Err(crate::error::new_input_replaced(&self.0.path))
            }
            _ => Ok(()),
        }
    }

    #[cfg(unix)]
    fn open_verified(&self) -> Result<File> {
        let file =
            open_nonblocking(&self.open_path(), 0).map_err(|e| named("open", &self.0.path, e))?;
        self.verify(&file)?;
        Ok(file)
    }

    #[cfg(not(unix))]
    fn open_verified(&self) -> Result<File> {
        open(&self.0.path)
    }

    /// What a later open opens: the pin's `/proc/self/fd` entry, or the path.
    #[cfg(unix)]
    fn open_path(&self) -> std::borrow::Cow<'_, Path> {
        match &self.0.reopen {
            Reopen::Procfs => std::borrow::Cow::Owned(procfs_entry(&self.0.anchor)),
            Reopen::Path => std::borrow::Cow::Borrowed(&self.0.path),
            #[cfg(pbfhogg_test_hooks)]
            Reopen::Injected(path) => std::borrow::Cow::Borrowed(path),
        }
    }

    /// Refuse `file` unless it is the pinned file, then clear the
    /// `O_NONBLOCK` the open added.
    #[cfg(unix)]
    fn verify(&self, file: &File) -> Result<()> {
        let meta = file
            .metadata()
            .map_err(|e| named("stat", &self.0.path, e))?;
        if identity_of(&meta) != self.0.identity {
            return Err(crate::error::new_input_replaced(&self.0.path));
        }
        clear_nonblock(file, &self.0.path)
    }

    #[cfg(pbfhogg_test_hooks)]
    fn hooked<T>(&self, direct: bool, open: impl FnOnce() -> Result<T>) -> Result<T> {
        let transport = if direct {
            crate::test_hooks::Transport::Direct
        } else {
            crate::test_hooks::Transport::Buffered
        };
        self.0
            .cancel
            .faults()
            .pinned_open(&self.0.path, transport, open)
    }

    #[cfg(not(pbfhogg_test_hooks))]
    #[allow(clippy::unused_self)]
    fn hooked<T>(&self, _direct: bool, open: impl FnOnce() -> Result<T>) -> Result<T> {
        open()
    }

    /// Whether this pin's later opens go through `/proc/self/fd` (a replaced
    /// input does not affect the run) rather than the path (a replaced input
    /// fails the run with `InputReplaced`), so a replacement test can tell
    /// which outcome this host owes, and a caller can tell whether an open
    /// reads the pinned object without resolving the path again.
    #[must_use]
    pub fn reopens_through_procfs(&self) -> bool {
        #[cfg(unix)]
        {
            self.0.reopen == Reopen::Procfs
        }
        #[cfg(not(unix))]
        {
            false
        }
    }
}

/// `/proc/self/fd/<fd>` of `file`.
#[cfg(unix)]
fn procfs_entry(file: &File) -> PathBuf {
    use std::os::unix::io::AsRawFd;
    PathBuf::from(format!("/proc/self/fd/{}", file.as_raw_fd()))
}

/// Whether a real read-only open of the pin's `/proc/self/fd` entry yields
/// the pinned file. Any failure, or any other file, means later opens go
/// through the path instead, which verifies every open just the same: the
/// fallback gives up tolerating a replaced input, never consistency.
#[cfg(target_os = "linux")]
fn procfs_reopens(anchor: &File, identity: Identity) -> bool {
    open_nonblocking(&procfs_entry(anchor), 0)
        .and_then(|probe| probe.metadata())
        .is_ok_and(|meta| identity_of(&meta) == identity)
}

#[cfg(all(unix, not(target_os = "linux")))]
fn procfs_reopens(_anchor: &File, _identity: Identity) -> bool {
    false
}

/// Whether a command-line argument repeats an earlier one, for pinning:
/// the exact spelling, not `Path` equality (which folds separators and `.`
/// components) and not the file (no canonicalisation, which would resolve
/// the filesystem again). Two spellings of one file get a pin each.
fn repeats(earlier: &Path, path: &Path) -> bool {
    earlier.as_os_str() == path.as_os_str()
}

/// How many pins [`pin_sources`] takes for `sources`, each a new descriptor:
/// one per distinct spelling among the paths. A caller's pin is shared as
/// it is (a clone, no descriptor), and its anchor is already open, so a
/// probed allowance has already counted it.
pub(crate) fn new_pins(sources: &[InputSource<'_>]) -> usize {
    sources
        .iter()
        .enumerate()
        .filter(|&(i, source)| match *source {
            InputSource::Path(path) => !sources[..i].iter().any(
                |earlier| matches!(*earlier, InputSource::Path(earlier) if repeats(earlier, path)),
            ),
            InputSource::Pinned(_) => false,
        })
        .count()
}

/// Pin every input of a command that takes several, in argument order,
/// before any of them is opened otherwise: one [`PinnedInput`] per argument
/// position, an argument spelled exactly as an earlier one sharing that
/// argument's pin. `cat a a` names one file twice, so it reads one file
/// twice; two pins of one path taken one after the other would pin two
/// files if the path were replaced between them. Every other open of each
/// argument stays its own, derived from its pin.
///
/// A caller may hand some inputs over already pinned: a
/// [`InputSource::Pinned`] source is used as it is (see
/// [`InputSource::pin`]), and only [`InputSource::Path`] sources take part in
/// the exact-spelling rule, sharing the pin of an earlier `Path` source
/// spelled the same. A caller's pin never stands in for a path, nor a path
/// for a caller's pin, whatever their spellings: two pins of one path may
/// identify different files on purpose.
///
/// Holds one new descriptor per distinct path spelling ([`new_pins`]) until
/// the pins are dropped; a caller that may be handed many inputs asks the
/// host for them first (`ProcessActions::fd_allowance`).
///
/// # Errors
/// As [`PinnedInput::pin`], for the first path that fails.
pub(crate) fn pin_sources(
    sources: &[InputSource<'_>],
    host: &crate::host::Entered<'_>,
) -> Result<Vec<PinnedInput>> {
    let mut pins: Vec<PinnedInput> = Vec::with_capacity(sources.len());
    for (i, source) in sources.iter().enumerate() {
        let shared = match *source {
            InputSource::Path(path) => sources[..i].iter().position(
                |earlier| matches!(*earlier, InputSource::Path(earlier) if repeats(earlier, path)),
            ),
            InputSource::Pinned(_) => None,
        };
        let pin = match shared {
            Some(first) => pins[first].clone(),
            None => source.pin(host)?,
        };
        pins.push(pin);
    }
    Ok(pins)
}

/// An open input and the path it was opened from, so a failure reading it
/// can name the file. Cloning shares both.
///
/// Every `InputFile` holds an open file description the crate opened
/// itself, in a transport it chose, and the library API never hands the
/// descriptor out (not even its number, through `Debug`): a caller reads
/// through [`Self::read_exact_at`]. The transport is a property of the
/// description (`O_DIRECT` is a status flag of it, which anyone holding the
/// descriptor could change), so adopting a caller's descriptor, or handing
/// ours out, would let it differ from what the readers below were told.
/// The boundary is the API: code in the same process can still find a
/// descriptor through the operating system, and changing its flags is
/// outside the contract. So is a path whose open duplicates a description
/// the caller holds (see [`PinnedInput`]; Linux opens never do).
///
/// Inside the crate an input can also be opened `O_DIRECT`
/// (`InputFile::direct`); it then carries the file's direct I/O alignment,
/// and every reader that takes an `InputFile` by this type (pass 2's frame
/// reads, the range copies in `crate::write::copy_range`) reads it in
/// aligned spans.
#[derive(Clone)]
pub struct InputFile {
    file: Arc<File>,
    path: Arc<Path>,
    /// The direct I/O alignment when the file was opened `O_DIRECT`.
    direct_align: Option<usize>,
}

/// An [`InputFile`] this module opened buffered, as a type: only
/// [`InputSource::open_random_access`] mints one, so a reader that takes a
/// `BufferedInput` (the buffered header walker, and the pools it hands
/// [`Self::input`] to) cannot be given a direct description, nor one the
/// crate did not open.
pub(crate) struct BufferedInput(InputFile);

impl BufferedInput {
    /// The input, for the pools that pread the blobs a walk scheduled.
    pub(crate) fn input(&self) -> InputFile {
        self.0.clone()
    }

    /// The buffered description itself.
    pub(crate) fn file(&self) -> &Arc<File> {
        &self.0.file
    }
}

/// The path and the transport, never the descriptor (see the type's doc).
impl std::fmt::Debug for InputFile {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("InputFile")
            .field("path", &self.path)
            .field("direct_align", &self.direct_align)
            .finish_non_exhaustive()
    }
}

impl InputFile {
    /// Open `source` for positional reads, naming it in a failure.
    ///
    /// # Errors
    /// The open failed, or a pinned input's path now names another file;
    /// the error names the input.
    pub fn open<'a>(source: impl Into<InputSource<'a>>) -> Result<Self> {
        let source = source.into();
        Ok(Self {
            file: Arc::new(source.open()?),
            path: Arc::from(source.path()),
            direct_align: None,
        })
    }

    /// A buffered input over a file a unit test opened.
    #[cfg(test)]
    pub(crate) fn buffered_for_tests(file: Arc<File>, path: Arc<Path>) -> Self {
        Self {
            file,
            path,
            direct_align: None,
        }
    }

    /// `pin` opened `O_DIRECT`, carrying the alignment its reads keep.
    #[cfg(feature = "linux-direct-io")]
    fn direct(pin: &PinnedInput, invocation: &crate::host::Recorder) -> Result<Self> {
        let (file, align) = pin.open_direct(Some(invocation))?;
        Ok(Self {
            file: Arc::new(file),
            path: Arc::from(pin.path()),
            direct_align: Some(align),
        })
    }

    /// The refusal of [`Self::for_reads`]' direct open in a build without
    /// `linux-direct-io`, before anything is opened.
    #[cfg(not(feature = "linux-direct-io"))]
    fn direct(_pin: &PinnedInput, _invocation: &crate::host::Recorder) -> Result<Self> {
        Err(crate::file_reader::direct_reads_unsupported())
    }

    /// `pin` opened for a pool's positional reads in the transport the run
    /// asked for: `O_DIRECT` when `direct` (the `direct_reads` option), which
    /// a build without `linux-direct-io` refuses, else buffered. Its readers
    /// read it through `ReadBuf::read_input_at` (or another reader that honours
    /// [`Self::direct_align`]), never as a plain `File`.
    pub(crate) fn for_reads(
        pin: &PinnedInput,
        direct: bool,
        invocation: &crate::host::Recorder,
    ) -> Result<Self> {
        if direct {
            Self::direct(pin, invocation)
        } else {
            Self::open(pin)
        }
    }

    /// `path` opened `O_DIRECT` without a pin, for the range-copy tests.
    #[cfg(all(test, feature = "linux-direct-io"))]
    pub(crate) fn direct_for_tests(path: &Path) -> Result<Self> {
        let (file, align) = crate::direct_io::open_for_read(path)?;
        Ok(Self {
            file: Arc::new(file),
            path: Arc::from(path),
            direct_align: Some(align),
        })
    }

    /// The direct I/O alignment when the file was opened `O_DIRECT`, `None`
    /// for a buffered input.
    #[must_use]
    #[cfg_attr(
        not(any(feature = "linux-direct-io", test)),
        allow(dead_code, reason = "always None without direct reads")
    )]
    pub(crate) fn direct_align(&self) -> Option<usize> {
        self.direct_align
    }

    /// The open file, for the crate's readers only (see the type's doc).
    #[must_use]
    pub(crate) fn file(&self) -> &Arc<File> {
        &self.file
    }

    /// Fill `buf` from the input at `offset`, without moving any file
    /// position.
    ///
    /// # Errors
    /// The read failed, or the input ends before `buf` is full; the error
    /// is located in the input at `offset`.
    pub fn read_exact_at(&self, buf: &mut [u8], offset: u64) -> Result<()> {
        use std::os::unix::fs::FileExt as _;
        // Every public InputFile is buffered (`open`); a direct one exists
        // only inside the crate, whose aligned readers read it.
        if self.direct_align.is_some() {
            return Err(Error::internal(
                "an O_DIRECT input read through the unaligned public read",
            ));
        }
        self.file
            .read_exact_at(buf, offset)
            .map_err(|e| self.locate_at(offset, Error::from(e)))
    }

    /// The input's size in bytes, as the open file reports it now: an
    /// `fstat` of this description, so it is the size of the file this
    /// input reads even after its path has been replaced, where a `stat`
    /// of the path would resolve it again.
    ///
    /// # Errors
    /// The `fstat` failed; the error names the input.
    pub fn size(&self) -> Result<u64> {
        self.file
            .metadata()
            .map(|m| m.len())
            .map_err(|e| Error::from(e).locate_blob(Location::new(Some(&self.path), None, None)))
    }

    /// The path the file was opened from.
    #[must_use]
    pub fn path(&self) -> &Arc<Path> {
        &self.path
    }

    /// Locate a failure of the work on `blob` with this input, the blob's
    /// ordinal and its frame start. A cancellation stays unlocated and an
    /// existing location (another file a callback read) is kept.
    #[cold]
    pub(crate) fn locate_blob(
        &self,
        blob: &crate::scan::classify::ScheduledBlob,
        err: Error,
    ) -> Error {
        err.locate_blob(blob.location(&self.path))
    }

    /// Locate a failure at byte `offset` of this input, for reads that have
    /// no blob ordinal at hand.
    #[cold]
    pub(crate) fn locate_at(&self, offset: u64, err: Error) -> Error {
        err.locate_blob(Location::new(
            Some(&self.path),
            None,
            Some(crate::ByteOffset(offset)),
        ))
    }
}

/// A pinned input against a path renamed over, unlinked, or naming a stream.
#[cfg(all(test, unix))]
#[allow(clippy::unwrap_used, clippy::disallowed_methods)]
mod pin_tests {
    use std::io::Read as _;
    use std::os::unix::fs::FileExt as _;
    use std::path::Path;

    use super::{InputSource, PinnedInput};
    use crate::ErrorKind;
    use crate::host::Host;

    fn read_all(mut file: std::fs::File) -> Vec<u8> {
        let mut bytes = Vec::new();
        file.read_to_end(&mut bytes).unwrap();
        bytes
    }

    /// `original` at `input`, `replacement` beside it.
    fn fixture(dir: &Path) -> (std::path::PathBuf, std::path::PathBuf) {
        let input = dir.join("in.osm.pbf");
        let replacement = dir.join("replacement.osm.pbf");
        std::fs::write(&input, b"original").unwrap();
        std::fs::write(&replacement, b"the replacement").unwrap();
        (input, replacement)
    }

    /// On Linux the pin reopens through procfs: a file renamed over the
    /// input, or the input unlinked, leaves every later open on the pinned
    /// file.
    #[cfg(target_os = "linux")]
    #[test]
    fn procfs_reopen_reads_the_pinned_file_after_a_replace_and_an_unlink() {
        let dir = crate::path_guard::tests::scratch();
        let (input, replacement) = fixture(dir.path());
        let pin = PinnedInput::pin_with(&input, &Host::for_tests().invocation, false).unwrap();
        if !pin.reopens_through_procfs() {
            crate::test_support::skip(
                "procfs cannot reopen the pinned file; path mode has its own test.",
            );
            return;
        }
        assert_eq!(read_all(pin.open().unwrap()), b"original");
        let mut writer = std::fs::OpenOptions::new()
            .append(true)
            .open(&input)
            .unwrap();

        std::fs::rename(&replacement, &input).unwrap();
        assert_eq!(read_all(pin.open().unwrap()), b"original");
        assert_eq!(pin.metadata().unwrap().len(), 8);
        // The pin's metadata is a live fstat of the pinned file.
        std::io::Write::write_all(&mut writer, b"!").unwrap();
        assert_eq!(pin.metadata().unwrap().len(), 9);
        // The path itself now names the replacement.
        assert_eq!(read_all(super::open(&input).unwrap()), b"the replacement");

        std::fs::remove_file(&input).unwrap();
        assert_eq!(
            read_all(InputSource::from(&pin).open().unwrap()),
            b"original!"
        );
    }

    /// The public read is positional: it reads where it is asked and leaves
    /// the description's position where it was, and it does not print the
    /// descriptor through `Debug`.
    #[test]
    fn the_public_read_is_positional_and_debug_shows_no_descriptor() {
        use std::io::{Seek as _, SeekFrom};
        let dir = crate::path_guard::tests::scratch();
        let (input, _) = fixture(dir.path());
        let open = super::InputFile::open(input.as_path()).unwrap();
        let mut cursor: &std::fs::File = open.file();
        assert_eq!(cursor.seek(SeekFrom::Start(2)).unwrap(), 2);
        let mut at = [0u8; 3];
        open.read_exact_at(&mut at, 5).unwrap();
        assert_eq!(at, *b"nal");
        assert_eq!(
            cursor.stream_position().unwrap(),
            2,
            "the position stays put"
        );
        assert_eq!(open.size().unwrap(), 8);
        let mut past = [0u8; 4];
        let err = open.read_exact_at(&mut past, 6).unwrap_err();
        assert!(
            matches!(err.kind(), ErrorKind::Io(io) if io.kind() == std::io::ErrorKind::UnexpectedEof),
            "{err:?}"
        );
        assert_eq!(err.source_path(), Some(input.as_path()));
        assert_eq!(err.byte_offset(), Some(crate::ByteOffset(6)));
        let shown = format!("{open:?}");
        assert!(shown.contains("path"), "{shown}");
        // std prints a File as `File { fd: N, .. }`.
        assert!(!shown.contains("fd:"), "{shown}");
    }

    /// The unaligned public read refuses a direct input as an internal
    /// error, before any read reaches the `O_DIRECT` description.
    #[cfg(feature = "linux-direct-io")]
    #[test]
    fn the_public_read_refuses_a_direct_input() {
        let dir = crate::path_guard::tests::scratch();
        let (input, _) = fixture(dir.path());
        if !crate::test_support::direct_reads_supported(dir.path(), "the direct refusal") {
            return;
        }
        let direct = super::InputFile::direct_for_tests(&input).unwrap();
        let mut byte = [0u8; 1];
        let err = direct.read_exact_at(&mut byte, 1).unwrap_err();
        assert!(matches!(err.kind(), ErrorKind::Internal { .. }), "{err:?}");
    }

    /// Reopening through the path refuses a file renamed over the input,
    /// with the typed error naming it, and keeps working while the path
    /// names the pinned file.
    #[test]
    fn path_reopen_refuses_a_replaced_input() {
        let dir = crate::path_guard::tests::scratch();
        let (input, replacement) = fixture(dir.path());
        let pin = PinnedInput::pin_with(&input, &Host::for_tests().invocation, true).unwrap();
        assert!(!pin.reopens_through_procfs());
        assert_eq!(read_all(pin.open().unwrap()), b"original");

        std::fs::rename(&replacement, &input).unwrap();
        let err = pin.open().unwrap_err();
        assert!(matches!(err.kind(), ErrorKind::InputReplaced), "{err:?}");
        assert_eq!(err.source_path(), Some(input.as_path()));
        let err =
            crate::file_reader::FileReader::open_in(&pin, false, &crate::host::Call::detached())
                .err()
                .unwrap();
        assert!(matches!(err.kind(), ErrorKind::InputReplaced), "{err:?}");
    }

    /// A FIFO put in the input's place fails the direct open itself with
    /// `EINVAL`, before there is a file to verify; it is still the
    /// replacement, not direct I/O being unavailable.
    #[cfg(feature = "linux-direct-io")]
    #[test]
    fn path_reopen_refuses_a_fifo_replacement_of_a_direct_open() {
        use std::os::unix::ffi::OsStrExt as _;
        let dir = crate::path_guard::tests::scratch();
        let (input, _) = fixture(dir.path());
        let pin = PinnedInput::pin_with(&input, &Host::for_tests().invocation, true).unwrap();
        std::fs::remove_file(&input).unwrap();
        let c_path = std::ffi::CString::new(input.as_os_str().as_bytes()).unwrap();
        // SAFETY: `c_path` is a NUL-terminated path that outlives the call.
        assert_eq!(unsafe { libc::mkfifo(c_path.as_ptr(), 0o600) }, 0);
        let err = pin.open_direct(None).unwrap_err();
        assert!(matches!(err.kind(), ErrorKind::InputReplaced), "{err:?}");
        assert_eq!(err.source_path(), Some(input.as_path()));
    }

    /// A build without `linux-direct-io` refuses a direct request at the
    /// opener itself, before anything is opened: the pinned file is gone from
    /// its path here, so an open of any kind would fail as `InputReplaced` or
    /// `NotFound` instead.
    #[cfg(not(feature = "linux-direct-io"))]
    #[test]
    fn a_build_without_direct_reads_refuses_them_before_opening() {
        let dir = crate::path_guard::tests::scratch();
        let (input, _) = fixture(dir.path());
        let host_owner = Host::for_tests();
        let host = host_owner.entered();
        let pin = PinnedInput::pin_with(&input, &host.invocation, true).unwrap();
        assert!(super::InputFile::for_reads(&pin, false, &host.invocation).is_ok());
        std::fs::remove_file(&input).unwrap();
        let pooled = super::InputFile::for_reads(&pin, true, &host.invocation)
            .err()
            .unwrap();
        assert!(
            matches!(pooled.kind(), ErrorKind::InvalidArgument { .. }),
            "{pooled:?}"
        );
        let walked = crate::read::header_walker::HeaderWalker::open_direct(&pin, &host)
            .err()
            .unwrap();
        assert!(
            matches!(walked.kind(), ErrorKind::InvalidArgument { .. }),
            "{walked:?}"
        );
    }

    /// An ordinary failure of a direct open names the input, once, whichever
    /// opener asked for it: the pools' open, the frame reader and the header
    /// walk.
    #[cfg(feature = "linux-direct-io")]
    #[test]
    fn a_failed_direct_open_names_the_input_once() {
        let dir = crate::path_guard::tests::scratch();
        let (input, _) = fixture(dir.path());
        let host_owner = Host::for_tests();
        let host = host_owner.entered();
        let pin = PinnedInput::pin_with(&input, &host.invocation, true).unwrap();
        std::fs::remove_file(&input).unwrap();
        for (opener, err) in [
            (
                "pool",
                super::InputFile::for_reads(&pin, true, &host.invocation).err(),
            ),
            (
                "reader",
                crate::file_reader::FileReader::open_in(&pin, true, &host.invocation).err(),
            ),
            (
                "walk",
                crate::read::header_walker::HeaderWalker::open_direct(&pin, &host).err(),
            ),
        ] {
            let err = err.unwrap();
            assert!(
                matches!(err.kind(), ErrorKind::Io(io) if io.kind() == std::io::ErrorKind::NotFound),
                "{opener}: {err:?}"
            );
            let named = format!("failed to open {}", input.display());
            assert_eq!(
                err.report().matches(&named).count(),
                1,
                "{opener}: {}",
                err.report()
            );
        }
    }

    /// Every later open is a description of its own (own offset), and none
    /// is left non-blocking: through procfs or the path, and, where test
    /// hooks are built, through an injected reopen name (a hard link).
    #[test]
    fn derived_opens_are_separate_blocking_descriptions() {
        use std::os::unix::io::AsRawFd as _;
        let dir = crate::path_guard::tests::scratch();
        let (input, _) = fixture(dir.path());
        #[cfg_attr(not(pbfhogg_test_hooks), allow(unused_mut))]
        let mut pins: Vec<PinnedInput> = [false, true]
            .into_iter()
            .map(|force_path| {
                PinnedInput::pin_with(&input, &Host::for_tests().invocation, force_path).unwrap()
            })
            .collect();
        #[cfg(pbfhogg_test_hooks)]
        {
            let link = dir.path().join("reopen-link");
            std::fs::hard_link(&input, &link).unwrap();
            pins.push(
                PinnedInput::pin_with_reopen_path(&input, Some(&link), &Host::for_tests()).unwrap(),
            );
        }
        for pin in pins {
            let mut first = pin.open().unwrap();
            let mut second = pin.open().unwrap();
            let mut byte = [0u8; 1];
            first.read_exact(&mut byte).unwrap();
            first.read_exact(&mut byte).unwrap();
            second.read_exact(&mut byte).unwrap();
            assert_eq!(byte, *b"o", "the second description has its own offset");
            let mut at = [0u8; 2];
            second.read_exact_at(&mut at, 6).unwrap();
            assert_eq!(at, *b"al");
            // SAFETY: the descriptor is open for the call.
            let flags = unsafe { libc::fcntl(first.as_raw_fd(), libc::F_GETFL) };
            assert!(flags >= 0);
            assert_eq!(flags & libc::O_NONBLOCK, 0);
        }
    }

    /// The anchor is an `O_PATH` descriptor on every Linux target, so pinning
    /// a FIFO never opens a reader a waiting writer could connect to. Through
    /// std's `OpenOptions` musl targets lost the flag (it is masked with
    /// `O_ACCMODE`, which on musl includes `O_PATH`), leaving a read open.
    #[cfg(target_os = "linux")]
    #[test]
    fn the_anchor_is_an_o_path_descriptor() {
        use std::os::unix::io::AsRawFd as _;
        let dir = crate::path_guard::tests::scratch();
        let (input, _) = fixture(dir.path());
        let pin = PinnedInput::pin_with(&input, &Host::for_tests().invocation, true).unwrap();
        // SAFETY: the anchor is open for the call.
        let flags = unsafe { libc::fcntl(pin.0.anchor.as_raw_fd(), libc::F_GETFL) };
        assert!(flags >= 0);
        assert_eq!(flags & libc::O_PATH, libc::O_PATH);
    }

    /// An argument spelled exactly as an earlier one shares its pin; any
    /// other spelling, even of the same file, gets its own, and the count
    /// of pins taken agrees with `new_pins`.
    #[test]
    fn pin_sources_shares_a_pin_per_exact_spelling() {
        let dir = crate::path_guard::tests::scratch();
        let (input, other) = fixture(dir.path());
        let dotted = dir.path().join(".").join("in.osm.pbf");
        assert_eq!(input, dotted, "Path equality folds the `.`");
        let paths: [&Path; 5] = [&input, &other, &input, &dotted, &other];
        let sources = paths.map(InputSource::Path);
        let pins = super::pin_sources(&sources, &Host::for_tests().entered()).unwrap();
        let same = |i: usize, j: usize| std::sync::Arc::ptr_eq(&pins[i].0, &pins[j].0);
        assert!(same(0, 2) && same(1, 4));
        assert!(!same(0, 1) && !same(0, 3) && !same(1, 3));
        assert_eq!(super::new_pins(&sources), 3);
        for (pin, path) in pins.iter().zip(paths) {
            assert_eq!(pin.path().as_os_str(), path.as_os_str());
        }
    }

    /// A caller's pin is used as it is and never shared with a path, nor two
    /// caller pins of one path with each other; paths still share by exact
    /// spelling among themselves.
    #[test]
    fn pin_sources_keeps_caller_pins_apart_from_paths() {
        let dir = crate::path_guard::tests::scratch();
        let (input, _) = fixture(dir.path());
        let host_owner = Host::for_tests();
        let host = host_owner.entered();
        let first = PinnedInput::pin(&input, &host).unwrap();
        let second = PinnedInput::pin(&input, &host).unwrap();
        let sources = [
            InputSource::Pinned(&first),
            InputSource::Path(&input),
            InputSource::Pinned(&second),
            InputSource::Path(&input),
            InputSource::Pinned(&first),
        ];
        let pins = super::pin_sources(&sources, &host).unwrap();
        let same = |i: usize, j: usize| std::sync::Arc::ptr_eq(&pins[i].0, &pins[j].0);
        assert!(std::sync::Arc::ptr_eq(&pins[0].0, &first.0));
        assert!(std::sync::Arc::ptr_eq(&pins[2].0, &second.0));
        assert!(same(0, 4) && same(1, 3));
        assert!(!same(0, 1) && !same(0, 2) && !same(1, 2));
        // Only the path takes a new pin: the caller's pins are open already.
        assert_eq!(super::new_pins(&sources), 1);
    }

    /// A FIFO is refused at pin time, without blocking on a writer.
    #[test]
    fn a_fifo_is_refused_without_blocking() {
        let dir = crate::path_guard::tests::scratch();
        let fifo = dir.path().join("fifo");
        let c_path = std::ffi::CString::new(fifo.as_os_str().as_encoded_bytes()).unwrap();
        // SAFETY: a valid NUL-terminated path.
        assert_eq!(unsafe { libc::mkfifo(c_path.as_ptr(), 0o600) }, 0);
        let err = PinnedInput::pin(&fifo, &Host::for_tests().entered()).unwrap_err();
        assert!(
            matches!(err.kind(), ErrorKind::InvalidArgument { .. }),
            "{err:?}"
        );
        assert!(err.report().contains(&fifo.display().to_string()));
    }

    /// The test-hooks replacement fires after the armed open and the later
    /// opens see it: refused through the path, unaffected through procfs.
    #[cfg(pbfhogg_test_hooks)]
    #[test]
    fn armed_replacement_fires_between_opens() {
        let dir = crate::path_guard::tests::scratch();
        for force_path in [true, false] {
            let (input, replacement) = fixture(dir.path());
            let host_owner = Host::for_tests();
            let host = host_owner.entered();
            host.invocation
                .faults()
                .force_pin_path_reopen
                .store(force_path, std::sync::atomic::Ordering::Relaxed);
            host.invocation
                .faults()
                .arm_input_replacement(&input, &replacement, 1);
            let pin = PinnedInput::pin(&input, &host).unwrap();
            assert_eq!(read_all(pin.open().unwrap()), b"original");
            let later = pin.open();
            let report = host.invocation.faults().input_replacement().unwrap();
            assert!(report.fired);
            assert_eq!(report.attempts, 2);
            assert_eq!(report.attempts_after_fired, 1);
            if force_path || !pin.reopens_through_procfs() {
                let err = later.unwrap_err();
                assert!(matches!(err.kind(), ErrorKind::InputReplaced), "{err:?}");
                assert_eq!(report.refused, 1);
            } else {
                assert_eq!(read_all(later.unwrap()), b"original");
                assert_eq!(report.verified, 2);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use crate::ErrorKind;

    /// A text input that is not UTF-8 is malformed input, named, with the
    /// decoder's error kept as the cause; a missing one stays an I/O error.
    #[test]
    fn read_to_string_classifies_non_utf8_as_invalid_data() {
        let dir = crate::path_guard::tests::scratch();
        let path = dir.path().join("ids.txt");
        std::fs::write(&path, [b'n', b'1', b'\n', 0xff, 0xfe]).expect("write fixture");
        let err = super::read_to_string(&path).expect_err("not UTF-8");
        assert!(
            matches!(
                err.kind(),
                ErrorKind::InvalidData {
                    source: Some(_),
                    ..
                }
            ),
            "{err:?}"
        );
        assert!(
            err.report().contains(&path.display().to_string()),
            "{}",
            err.report()
        );

        let missing = dir.path().join("missing.txt");
        let err = super::read_to_string(&missing).expect_err("missing");
        assert!(matches!(err.kind(), ErrorKind::Io(_)), "{err:?}");
        assert!(
            err.report().contains(&missing.display().to_string()),
            "{}",
            err.report()
        );
    }
}
