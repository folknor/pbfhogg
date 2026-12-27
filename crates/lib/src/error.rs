use std::borrow::Cow;
use std::error::Error as StdError;
use std::fmt;
use std::io;
use std::path::{Path, PathBuf};
use std::result;
use std::str;
use std::str::Utf8Error;
use std::sync::Arc;

use crate::read::blob::ByteOffset;

/// The text of a panic payload: the `&str` or `String` that `panic!` with a
/// message produces, or a placeholder for a `panic_any` payload of another
/// type.
pub(crate) fn panic_message(payload: &(dyn std::any::Any + Send)) -> &str {
    if let Some(s) = payload.downcast_ref::<&'static str>() {
        s
    } else if let Some(s) = payload.downcast_ref::<String>() {
        s.as_str()
    } else {
        "non-string panic payload"
    }
}

/// A caught panic as an [`ErrorKind::Panicked`] error, displayed
/// `"<who> panicked: <payload>"`: the one constructor every join and
/// `catch_unwind` site uses to surface a caught panic as a failure. The
/// payload text is the one place a message is extracted from a foreign
/// value, because a panic payload is not an error.
///
/// A kind of its own rather than `Internal` so that a caught panic can never
/// pass for a refusal: a test that names the refusal it expects fails on a
/// panic, and the CLI exits 101 for one as it does for an uncaught panic.
///
/// It consumes the payload under [`discard_panic`]'s policy, so no caller
/// can destroy one by letting it fall out of scope.
#[cold]
pub(crate) fn panic_error(who: &str, payload: Box<dyn std::any::Any + Send>) -> Error {
    let error = Error::panicked(who.to_owned(), panic_message(payload.as_ref()).to_owned());
    discard_panic(payload);
    error
}

/// Disposes of a caught panic payload that is not resumed. A `String` or
/// `&'static str` payload (what `panic!` with a message produces) is dropped
/// normally, since those destructors cannot panic. Any other payload is
/// forgotten, not dropped: its destructor is caller code and could panic
/// again, here or during an unwind, where it would abort the process. This
/// is the policy `threads::scope`, `JoinedPool` and the host's sink
/// containment follow; a forgotten payload that holds a capability is then
/// reported truthfully by a seal as unticketed (ADR-0020).
#[cold]
pub(crate) fn discard_panic(payload: Box<dyn std::any::Any + Send>) {
    match payload.downcast::<String>() {
        Ok(message) => drop(message),
        Err(other) => match other.downcast::<&'static str>() {
            Ok(message) => drop(message),
            Err(opaque) => std::mem::forget(opaque),
        },
    }
}

/// Disposes of a discarded thread join's panic, if it panicked, under
/// [`discard_panic`]: for a teardown that has no error to return.
pub(crate) fn discard_join<T>(joined: std::thread::Result<T>) {
    if let Err(payload) = joined {
        discard_panic(payload);
    }
}

// Error data structures are modeled on the `csv` crate by BurntSushi.
// Manual Display/StdError impls are intentional - avoids a thiserror dependency
// for a small, stable enum that rarely changes.

#[cold]
pub(crate) fn new_error(kind: ErrorKind) -> Error {
    Error(Box::new(Inner {
        kind: Arc::new(kind),
        context: Vec::new(),
        location: None,
    }))
}

#[cold]
pub(crate) fn new_blob_error(kind: BlobError) -> Error {
    new_error(ErrorKind::Blob(kind))
}

#[cold]
pub(crate) fn new_wire_error(msg: &'static str) -> Error {
    new_error(ErrorKind::WireFormat { msg })
}

#[cold]
pub(crate) fn new_missing_header(path: &Path) -> Error {
    new_missing_header_in(Some(&Arc::from(path)))
}

/// The one missing-header error, for a reader that may not know its input's
/// path (a `BlobReader` over an arbitrary `Read` has none).
#[cold]
pub(crate) fn new_missing_header_in(source: Option<&Arc<Path>>) -> Error {
    new_error(ErrorKind::MissingHeader).locate(Location::new(source, None, None))
}

#[cold]
pub(crate) fn new_output_error(kind: OutputError) -> Error {
    new_error(ErrorKind::Output(kind))
}

/// The error a tripped [`Invocation`](crate::host::Invocation) checkpoint returns.
#[cold]
pub(crate) fn new_cancelled() -> Error {
    new_error(ErrorKind::Cancelled)
}

/// The error a public entry under a sealed
/// [`Invocation`](crate::host::Invocation) returns.
#[cold]
pub(crate) fn new_sealed() -> Error {
    new_error(ErrorKind::Sealed)
}

#[cold]
pub(crate) fn new_missing_feature(feature: &'static str) -> Error {
    new_error(ErrorKind::MissingFeature(feature))
}

/// The input declares `HistoricalInformation` and the operation, with the
/// options it was given, cannot take it; see
/// [`ErrorKind::HistoryNotAccepted`].
#[cold]
pub(crate) fn new_history_not_accepted(reason: &'static str) -> Error {
    new_error(ErrorKind::HistoryNotAccepted {
        reason: Cow::Borrowed(reason),
    })
}

#[cold]
pub(crate) fn new_unsupported_required_feature(feature: String) -> Error {
    new_error(ErrorKind::UnsupportedRequiredFeature(feature))
}

#[cold]
pub(crate) fn new_missing_indexdata(reason: &str) -> Error {
    new_error(ErrorKind::MissingIndexdata {
        reason: Cow::Owned(reason.to_owned()),
        partial: false,
    })
}

/// A file indexed on some data blobs and not others; see
/// [`ErrorKind::MissingIndexdata`].
#[cold]
pub(crate) fn new_partial_indexdata(reason: impl Into<Cow<'static, str>>) -> Error {
    new_error(ErrorKind::MissingIndexdata {
        reason: reason.into(),
        partial: true,
    })
}

/// A blob that no indexdata can describe, which the operation does not encode
/// anew; see [`ErrorKind::NotIndexable`]. `consequence` ends the sentence.
#[cfg(feature = "transform")]
#[cold]
pub(crate) fn new_not_indexable(consequence: impl fmt::Display) -> Error {
    new_error(ErrorKind::NotIndexable {
        reason: format!(
            "the blob's block cannot be described by one index (no elements, a group \
             carrying more than one element field, or element kinds mixed across \
             groups), {consequence}"
        )
        .into(),
    })
}

/// A blob of several kinds of element in the base of a change set; see
/// [`ErrorKind::NotIndexable`].
#[cfg(feature = "changes")]
#[cold]
pub(crate) fn new_mixed_base_blob(one: crate::ElementKind, other: crate::ElementKind) -> Error {
    new_error(ErrorKind::NotIndexable {
        reason: format!(
            "the blob mixes {one} and {other} elements: changes can be put in type order only \
             into a base in which each nonempty blob holds one kind of element"
        )
        .into(),
    })
}

/// A way lacks the locations its file declares; see
/// [`ErrorKind::UnlocatedWay`].
#[cold]
pub(crate) fn new_unlocated_way(id: i64, refs: usize) -> Error {
    new_error(ErrorKind::UnlocatedWay { id, refs })
}

/// The table of an export with location lookup is too large for the memory; see
/// [`ErrorKind::SparseExportOverBudget`].
#[cfg(feature = "geojson")]
#[cold]
pub(crate) fn new_sparse_export_over_budget(
    store_bytes: u128,
    extra_anon_bytes: u128,
    budget_bytes: u64,
    history: bool,
) -> Error {
    new_error(ErrorKind::SparseExportOverBudget {
        store_bytes,
        extra_anon_bytes,
        budget_bytes,
        history,
    })
}

/// The input is not in the order the operation requires; `reason` says what
/// was found and why the order matters.
#[cold]
pub(crate) fn new_unsorted(reason: impl Into<Cow<'static, str>>) -> Error {
    new_error(ErrorKind::Unsorted {
        reason: reason.into(),
    })
}

/// A blob's indexdata disagrees with what the blob holds.
#[cold]
pub(crate) fn new_indexdata_mismatch(reason: impl Into<Cow<'static, str>>) -> Error {
    new_error(ErrorKind::IndexdataMismatch {
        reason: reason.into(),
        contradiction: None,
    })
}

/// A blob's indexdata claims `claimed` elements and the decoded blob holds
/// `found` elements.
#[cold]
pub(crate) fn new_kind_contradiction(
    claimed: crate::ElementKind,
    found: crate::ElementKind,
) -> Error {
    new_error(ErrorKind::IndexdataMismatch {
        reason: format!(
            "blob indexdata claims {claimed} elements but the blob holds {found} \
             elements, which a run routing blobs by their claimed kind drops or \
             never reads"
        )
        .into(),
        contradiction: Some(KindContradiction { claimed, found }),
    })
}

/// A later open of a pinned input found a different file at its path; see
/// [`ErrorKind::InputReplaced`].
#[cold]
pub(crate) fn new_input_replaced(path: &Path) -> Error {
    new_error(ErrorKind::InputReplaced).locate(Location::in_file(path))
}

#[cold]
pub(crate) fn new_missing_node_locations(count: u64, counted: Unresolved) -> Error {
    new_error(ErrorKind::MissingNodeLocations { count, counted })
}

#[cold]
pub(crate) fn new_blob_too_large(part: OversizePart, size: u64, limit: u64) -> Error {
    new_error(ErrorKind::BlobTooLarge { part, size, limit })
}

#[cold]
pub(crate) fn new_version_regression(
    kind: crate::ElementKind,
    id: i64,
    version: i32,
    held: i32,
) -> Error {
    new_error(ErrorKind::VersionRegression {
        kind,
        id,
        version,
        held,
        in_base: false,
    })
}

/// A change set whose highest claim `version` for an object is below the
/// base element's `held`; see [`ErrorKind::VersionRegression`].
#[cold]
pub(crate) fn new_base_version_regression(
    kind: crate::ElementKind,
    id: i64,
    version: i32,
    held: i32,
) -> Error {
    new_error(ErrorKind::VersionRegression {
        kind,
        id,
        version,
        held,
        in_base: true,
    })
}

#[cold]
pub(crate) fn new_stringtable_utf8(err: Utf8Error, index: usize) -> Error {
    new_error(ErrorKind::StringtableUtf8 { err, index })
}

#[cold]
pub(crate) fn new_stringtable_index_out_of_bounds(index: usize) -> Error {
    new_error(ErrorKind::StringtableIndexOutOfBounds { index })
}

/// The text of a [`ErrorKind::VersionRegression`].
fn fmt_version_regression(
    f: &mut fmt::Formatter<'_>,
    kind: crate::ElementKind,
    id: i64,
    (version, held): (i32, i32),
    in_base: bool,
) -> fmt::Result {
    if !in_base {
        return write!(
            f,
            "{} {id} carries version {version}, which is lower than version \
             {held} already claimed for it in the changes read so far (deletes included). \
             Accepting it would let an older version replace a newer one and report \
             success. The changes may be out of sequence, or come from inconsistent diff \
             series. Check their order and provenance, or allow \
             lower-version changes",
            kind.as_str()
        );
    }
    write!(
        f,
        "{} {id} is at version {held} in the base, and the changes \
         claim at most version {version} for it (deletes included). Applying them \
         would let an older version replace a newer one and report success. The \
         changes may predate the base, or come from another diff series. Check \
         their provenance, or allow lower-version changes",
        kind.as_str()
    )
}

/// A type alias for `Result<T, pbfhogg::Error>`.
pub type Result<T> = result::Result<T, Error>;

/// Where in the input an error was detected: which input, which blob, which
/// byte. Applied to an error as a unit ([`Error::locate`]); an all-empty
/// `Location` is the same as no location.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub(crate) struct Location {
    /// The input this error came from, when the reader was opened from a
    /// path. `BlobReader::new` is handed an arbitrary `Read` and has no
    /// path to record, so it leaves this `None` rather than inventing one.
    pub(crate) file: Option<Arc<Path>>,
    /// 0-based index of the blob being read when the error was detected.
    pub(crate) blob: Option<u64>,
    /// Byte offset into the input stream: for an error about a blob, the
    /// start of that blob's frame.
    pub(crate) offset: Option<ByteOffset>,
}

impl Location {
    /// A location naming `file`, blob `blob` and byte `offset`, each only
    /// when known. Cold: only built when an error is being reported.
    #[cold]
    pub(crate) fn new(
        file: Option<&Arc<Path>>,
        blob: Option<u64>,
        offset: Option<ByteOffset>,
    ) -> Location {
        Location {
            file: file.map(Arc::clone),
            blob,
            offset,
        }
    }

    /// A location naming only the file: an error about the input as a
    /// whole (a missing feature, an order its header does not declare, a
    /// parse failure of a config or region file).
    #[cold]
    pub(crate) fn in_file(path: &Path) -> Location {
        Location {
            file: Some(Arc::from(path)),
            blob: None,
            offset: None,
        }
    }

    /// A location naming the file and a byte offset in it, with no blob
    /// ordinal (a pread at a known offset, a record in a non-PBF file).
    #[cold]
    pub(crate) fn at_offset(path: &Path, offset: u64) -> Location {
        Location {
            file: Some(Arc::from(path)),
            blob: None,
            offset: Some(ByteOffset(offset)),
        }
    }

    pub(crate) fn is_empty(&self) -> bool {
        self.file.is_none() && self.blob.is_none() && self.offset.is_none()
    }
}

impl fmt::Display for Location {
    /// `in <file>, blob <n>, at byte offset <n>`, each part only when known.
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        let mut sep = "";
        if let Some(path) = self.file.as_deref() {
            write!(f, "in {}", path.display())?;
            sep = ", ";
        }
        if let Some(blob) = self.blob {
            write!(f, "{sep}blob {blob}")?;
            sep = ", ";
        }
        if let Some(at) = self.offset {
            write!(f, "{sep}at byte offset {}", at.0)?;
        }
        Ok(())
    }
}

#[derive(Clone, Debug)]
struct Inner {
    /// Shared so that `Error: Clone` copies a pointer, not the kind (which
    /// holds a non-`Clone` `io::Error`).
    kind: Arc<ErrorKind>,
    /// Context added by [`Error::context`], outermost first.
    context: Vec<Cow<'static, str>>,
    location: Option<Location>,
}

/// An error that can occur when reading or writing PBF files.
///
/// One thin pointer, and `Clone` (the kind is shared).
#[derive(Clone, Debug)]
pub struct Error(Box<Inner>);

impl Error {
    /// Return the specific type of this error.
    #[inline]
    pub fn kind(&self) -> &ErrorKind {
        &self.0.kind
    }

    /// Prefix this error with `msg`. Never changes the kind or the
    /// location; repeated calls nest, the latest call being outermost.
    #[cold]
    #[must_use]
    pub fn context(mut self, msg: impl Into<Cow<'static, str>>) -> Error {
        self.0.context.insert(0, msg.into());
        self
    }

    /// The caller's request is invalid: arguments, configuration or call
    /// order.
    #[cold]
    #[must_use]
    pub(crate) fn invalid_argument(msg: impl Into<Cow<'static, str>>) -> Error {
        new_error(ErrorKind::InvalidArgument {
            msg: msg.into(),
            source: None,
        })
    }

    /// Input content is malformed or out of range beyond PBF framing.
    #[cold]
    #[must_use]
    pub(crate) fn invalid_data(msg: impl Into<Cow<'static, str>>) -> Error {
        new_error(ErrorKind::InvalidData {
            msg: msg.into(),
            source: None,
        })
    }

    /// [`Error::invalid_data`] with a typed cause.
    #[cold]
    #[must_use]
    pub(crate) fn invalid_data_with(
        msg: impl Into<Cow<'static, str>>,
        source: impl StdError + Send + Sync + 'static,
    ) -> Error {
        new_error(ErrorKind::InvalidData {
            msg: msg.into(),
            source: Some(Arc::new(source)),
        })
    }

    /// Classify a leaf error (no cause of its own, its `Display` is the whole
    /// message, such as a range check) as an invalid argument. Only types on
    /// the [`Leaf`] whitelist are accepted, so an error with a cause cannot be
    /// flattened into a message here by accident; one with a cause keeps it
    /// reachable through `source()` by being attached when the kind is built.
    #[cold]
    #[must_use]
    #[allow(clippy::needless_pass_by_value)] // a `map_err` adapter: takes the error it replaces
    pub(crate) fn invalid_argument_from(leaf: impl Leaf) -> Error {
        Error::invalid_argument(leaf.to_string())
    }

    /// [`Error::invalid_argument_from`] for invalid input content.
    #[cold]
    #[must_use]
    #[allow(clippy::needless_pass_by_value)] // a `map_err` adapter: takes the error it replaces
    pub(crate) fn invalid_data_from(leaf: impl Leaf) -> Error {
        Error::invalid_data(leaf.to_string())
    }

    /// A broken internal invariant. A caught panic is
    /// [`ErrorKind::Panicked`] instead (see `panic_error`).
    #[cold]
    #[must_use]
    pub(crate) fn internal(msg: impl Into<Cow<'static, str>>) -> Error {
        new_error(ErrorKind::Internal {
            msg: msg.into(),
            source: None,
        })
    }

    /// [`Error::internal`] with a typed cause.
    #[cold]
    #[must_use]
    pub(crate) fn internal_with(
        msg: impl Into<Cow<'static, str>>,
        source: impl StdError + Send + Sync + 'static,
    ) -> Error {
        new_error(ErrorKind::Internal {
            msg: msg.into(),
            source: Some(Arc::new(source)),
        })
    }

    /// A thread pool that could not be built. The pool error stays the
    /// payload inside the `io::Error`, reached through
    /// `ErrorKind::Io(e).get_ref()`.
    #[cold]
    #[must_use]
    pub(crate) fn pool_build(what: &str, source: rayon::ThreadPoolBuildError) -> Error {
        Error::from(io::Error::other(source)).context(format!("failed to build {what}"))
    }

    /// An `Io` error that has a kind and a message but no OS cause: a sink
    /// or resource failed in a way that has no errno.
    #[cold]
    #[must_use]
    pub(crate) fn io_kind(kind: io::ErrorKind, msg: impl Into<Cow<'static, str>>) -> Error {
        let msg: Cow<'static, str> = msg.into();
        Error::from(io::Error::new(kind, msg.into_owned()))
    }

    /// Wrap an error returned by a caller-supplied callback. The wrapped
    /// error stays reachable through [`std::error::Error::source`].
    #[cold]
    #[must_use]
    pub fn external(source: impl StdError + Send + Sync + 'static) -> Error {
        new_error(ErrorKind::External {
            msg: Cow::Borrowed("callback error"),
            source: Some(Arc::new(source)),
        })
    }

    /// A caught panic of `who` whose payload text is `payload`; see
    /// [`ErrorKind::Panicked`]. Library code reaches it through
    /// `panic_error`, which extracts the payload text. Doc-hidden and
    /// public for tests of exit-code and outcome handling, which cannot
    /// otherwise construct one from outside the crate.
    #[doc(hidden)]
    #[cold]
    #[must_use]
    pub fn panicked(who: impl Into<Cow<'static, str>>, payload: String) -> Error {
        new_error(ErrorKind::Panicked {
            who: who.into(),
            payload,
        })
    }

    /// A platform setup refusal. Doc-hidden: for tests of exit-code
    /// handling, which cannot otherwise construct one from outside the crate.
    #[doc(hidden)]
    #[cold]
    #[must_use]
    pub fn platform_unsupported(feature: &'static str, source: io::Error) -> Error {
        new_error(ErrorKind::PlatformUnsupported { feature, source })
    }

    /// The complete human-readable text of this error and its causes.
    ///
    /// [`Display`](fmt::Display) shows only this error's own context,
    /// message and location; this walks the causes. Each error's own text is
    /// joined with `": "`, then every location is appended at the end,
    /// outermost first, a repeated location printed once. An `io::Error`
    /// carrying a `pbfhogg::Error` is transparent. The walk stops at the
    /// first foreign error, whose own text is printed.
    #[cold]
    #[must_use]
    pub fn report(&self) -> String {
        let mut texts: Vec<String> = Vec::new();
        let mut locations: Vec<String> = Vec::new();
        let mut current: &(dyn StdError + 'static) = self;
        loop {
            let Some(err) = current.downcast_ref::<Error>() else {
                if let Some(carried) = current.downcast_ref::<io::Error>().and_then(carried_error) {
                    current = carried;
                    continue;
                }
                texts.push(current.to_string());
                break;
            };
            texts.extend(err.0.context.iter().map(ToString::to_string));
            if let Some(location) = err.0.location.as_ref().filter(|l| !l.is_empty()) {
                let text = location.to_string();
                if !locations.contains(&text) {
                    locations.push(text);
                }
            }
            if let ErrorKind::Io(io) = err.kind() {
                if let Some(carried) = carried_error(io) {
                    current = carried;
                    continue;
                }
                texts.push(io.to_string());
                break;
            }
            texts.push(Message(err).to_string());
            match err.structural_source() {
                Some(next) => current = next,
                None => break,
            }
        }
        let mut out = texts.join(": ");
        for location in &locations {
            out.push_str(" (");
            out.push_str(location);
            out.push(')');
        }
        out
    }

    /// The cause this kind wraps, including an `io::Error` held directly.
    fn structural_source(&self) -> Option<&(dyn StdError + 'static)> {
        match &*self.0.kind {
            ErrorKind::Io(err) => Some(err),
            ErrorKind::PlatformUnsupported { source, .. } => Some(source),
            ErrorKind::StringtableUtf8 { err, .. } => Some(err),
            ErrorKind::InvalidArgument { source, .. }
            | ErrorKind::InvalidData { source, .. }
            | ErrorKind::Internal { source, .. }
            | ErrorKind::External { source, .. } => {
                source.as_deref().map(|s| s as &(dyn StdError + 'static))
            }
            ErrorKind::Output(
                OutputError::ExclusivePublishUnsupported { source, .. }
                | OutputError::Unsynced { source, .. },
            ) => Some(source),
            ErrorKind::Output(OutputError::RollbackIncomplete { source, .. }) => Some(source),
            ErrorKind::Output(OutputError::StagingDir {
                source: Some(source),
                ..
            }) => Some(source),
            ErrorKind::Output(_)
            | ErrorKind::StringtableIndexOutOfBounds { .. }
            | ErrorKind::Blob(_)
            | ErrorKind::WireFormat { .. }
            | ErrorKind::MissingHeader
            | ErrorKind::MissingFeature(_)
            | ErrorKind::UnsupportedRequiredFeature(_)
            | ErrorKind::MissingIndexdata { .. }
            | ErrorKind::NotIndexable { .. }
            | ErrorKind::Unsorted { .. }
            | ErrorKind::HistoryNotAccepted { .. }
            | ErrorKind::IndexdataMismatch { .. }
            | ErrorKind::UnlocatedWay { .. }
            | ErrorKind::MissingNodeLocations { .. }
            | ErrorKind::SparseExportOverBudget { .. }
            | ErrorKind::InputReplaced
            | ErrorKind::BlobTooLarge { .. }
            | ErrorKind::VersionRegression { .. }
            | ErrorKind::Cancelled
            | ErrorKind::Sealed
            | ErrorKind::Panicked { .. } => None,
        }
    }

    /// Whether this error is, or was caused by, a caught panic
    /// ([`ErrorKind::Panicked`]): walks the whole chain, through context,
    /// `io::Error` carriers and every cause, including foreign errors in
    /// between. Unlike [`is_cancelled`](Self::is_cancelled), a panic buried
    /// as a cause still counts: a failure a panic caused is a defect however
    /// it is wrapped. It identifies a caught unwind in this error's chain,
    /// not who is to blame (a caller's callback can panic inside a library
    /// pool), and says nothing of panics elsewhere in the run whose errors
    /// lost the first-failure ranking.
    #[must_use]
    pub fn is_panic(&self) -> bool {
        chain_has_panic(self)
    }

    /// Whether this error says that pbfhogg went wrong, or a callback it was
    /// given, rather than the input or the system: an internal error, looked
    /// for through `io::Error` carriers, or a caught panic, wherever it is in
    /// the chain. Where a run has several errors to choose from, none of
    /// another sort may stand in for one of these.
    pub(crate) fn is_defect(&self) -> bool {
        let internal = match self.kind() {
            ErrorKind::Internal { .. } => true,
            ErrorKind::Io(io) => carried_error(io).is_some_and(Error::is_defect),
            _ => false,
        };
        internal || self.is_panic()
    }

    /// Whether this error is a cancellation: the run stopped because its
    /// [`Invocation`](crate::host::Invocation) token was tripped, not because
    /// something failed. Looks through `io::Error` carriers (the writers'
    /// `io::Result` boundaries carry the typed error inside one) and through
    /// context, never through another error's cause: a failure that merely
    /// mentions a cancellation among its causes is still that failure.
    #[must_use]
    pub fn is_cancelled(&self) -> bool {
        match self.kind() {
            ErrorKind::Cancelled => true,
            ErrorKind::Io(io) => carried_error(io).is_some_and(Error::is_cancelled),
            _ => false,
        }
    }

    /// The result of an operation whose output was published although the call
    /// failed: only the sync of a directory failed after the output was in place
    /// ([`OutputError::Unsynced`]). `T` is the type that the operation returns when
    /// it succeeds, such as `AddLocationsToWaysStats`, or a `Vec` of
    /// `ExtractStats` for `extract_many`.
    ///
    /// `None` for every other error, and for another type. Looks through
    /// `io::Error` carriers and context, as [`is_cancelled`](Self::is_cancelled)
    /// does, never through the cause of another error.
    /// The module docs of `pbfhogg::transform` have an example.
    #[must_use]
    pub fn published_result<T: 'static>(&self) -> Option<&T> {
        match self.kind() {
            ErrorKind::Output(OutputError::Unsynced { result, .. }) => result.downcast_ref(),
            ErrorKind::Io(io) => carried_error(io)?.published_result(),
            _ => None,
        }
    }

    /// Attach `location`, unless this error already has one. The location
    /// is applied as a unit, never field by field, and an all-empty one
    /// counts as none.
    #[cold]
    #[must_use]
    pub(crate) fn locate(mut self, location: Location) -> Error {
        if self.0.location.as_ref().is_none_or(Location::is_empty) && !location.is_empty() {
            self.0.location = Some(location);
        }
        self
    }

    /// [`locate`](Self::locate) for a failure of the work on one input
    /// blob: a cancellation is not a fault of the input and stays
    /// unlocated, and a location already attached (another file a callback
    /// read, say) is kept.
    #[cold]
    #[must_use]
    pub(crate) fn locate_blob(self, location: Location) -> Error {
        if self.is_cancelled() {
            self
        } else {
            self.locate(location)
        }
    }

    /// Name the output a write failed on: `writing <destination>` as
    /// context, added once however many layers pass the error up. Never
    /// touches the location, which names an input.
    #[cold]
    #[must_use]
    pub(crate) fn writing(self, destination: &Path) -> Error {
        let text = format!("writing {}", destination.display());
        if self.0.context.iter().any(|c| *c == text) {
            self
        } else {
            self.context(text)
        }
    }

    /// This error as an `io::Error` for an `io::Result` boundary. A bare
    /// `Io` error (no context, no location, kind not shared) gives back the
    /// original `io::Error`, keeping its OS error; anything else is carried
    /// whole, per `From<Error> for io::Error`.
    pub(crate) fn into_io(self) -> io::Error {
        if self.0.context.is_empty() && self.0.location.is_none() {
            let Inner { kind, .. } = *self.0;
            return match Arc::try_unwrap(kind) {
                Ok(ErrorKind::Io(err)) => err,
                Ok(kind) => io::Error::from(new_error(kind)),
                Err(shared) => io::Error::from(Error(Box::new(Inner {
                    kind: shared,
                    context: Vec::new(),
                    location: None,
                }))),
            };
        }
        io::Error::from(self)
    }

    /// Byte offset into the input stream that the error is located at, when
    /// the reporting layer knew it.
    ///
    /// A wire-format or blob error carries no useful diagnosis on its own
    /// when the input is a 90 GB planet file; this is the "where". An error
    /// about a blob - a malformed or truncated frame, or a failure decoding
    /// it - names the start of that blob's frame, the same offset whichever
    /// reader found it, paired with the blob's index; where the frame is
    /// cut short, the message names the declared extent that runs past the
    /// end of the input. Errors raised below the framing layer
    /// (decompression, element decoding) do not know their own position and
    /// report `None` until the caller that read the blob locates them.
    #[inline]
    pub fn byte_offset(&self) -> Option<ByteOffset> {
        self.0.location.as_ref().and_then(|l| l.offset)
    }

    /// The input file this error came from, when the reader knew one.
    ///
    /// A byte offset alone is ambiguous on a command with several inputs -
    /// `cat a.pbf b.pbf`, `apply-changes`, `merge-changes` all report a
    /// position with no way to tell which stream it indexes. `None` means
    /// the reader was constructed from a bare `Read` and genuinely has no
    /// path, never that the path was unavailable at the reporting site.
    #[inline]
    pub fn source_path(&self) -> Option<&Path> {
        self.0.location.as_ref().and_then(|l| l.file.as_deref())
    }

    /// 0-based index of the blob being read when the error was detected.
    #[inline]
    pub fn blob_index(&self) -> Option<u64> {
        self.0.location.as_ref().and_then(|l| l.blob)
    }

    /// The decoded kind contradiction this error reports, when it is an
    /// [`ErrorKind::IndexdataMismatch`] that carries one.
    #[inline]
    pub fn kind_contradiction(&self) -> Option<KindContradiction> {
        match self.kind() {
            ErrorKind::IndexdataMismatch { contradiction, .. } => *contradiction,
            _ => None,
        }
    }
}

/// The specific type of an error.
#[non_exhaustive]
#[derive(Debug)]
pub enum ErrorKind {
    /// An error for I/O operations.
    Io(io::Error),
    /// A requested I/O feature is unavailable during platform setup.
    /// Runtime I/O failures must remain `Io`, even when their errno matches.
    PlatformUnsupported {
        feature: &'static str,
        source: io::Error,
    },
    /// The stringtable contains an entry at `index` that could not be decoded to a valid UTF-8
    /// string.
    StringtableUtf8 { err: Utf8Error, index: usize },
    /// An element contains an out-of-bounds index to the stringtable.
    StringtableIndexOutOfBounds { index: usize },
    /// An error that occurs when decoding `Blob`s.
    Blob(BlobError),
    /// An error that occurs when decoding protobuf wire format.
    WireFormat { msg: &'static str },
    /// The first blob in the PBF file is not an `OsmHeader` blob.
    MissingHeader,
    /// The input header does not declare a feature required by the operation,
    /// with the options it was given. Carries the feature string.
    MissingFeature(&'static str),
    /// The input header declares a required feature pbfhogg does not
    /// implement, so its blocks cannot be interpreted. Carries the feature
    /// string as declared.
    UnsupportedRequiredFeature(String),
    /// The input has no blob-level indexdata and the operation refuses to
    /// run without it. `reason` is a complete sentence saying why it
    /// matters. Whether the caller can grant a slower fallback, and how, is
    /// the caller's business: the text names no flag and no command.
    /// Indexdata that cannot be read, or that no blob can be true to, counts
    /// as none.
    /// `partial` is set when the file carries indexdata on some data blobs
    /// and not others; no fallback runs on such a file, so a caller has no
    /// slower path to grant and only re-indexing helps. Unset, it says only
    /// that the first data blob has none: the refusal can come before the
    /// others are looked at. A diagnostic check
    /// can report missing or contradictory metadata; it does not repair it.
    MissingIndexdata {
        reason: Cow<'static, str>,
        partial: bool,
    },
    /// A blob is one that no indexdata can describe, such as one with several
    /// kinds of element or none, and the operation does not encode its elements
    /// anew: because it never does, because the ways among them would lose
    /// what the header of the output declares of them, or because it needs the
    /// one kind of a blob to put changes in their place. `reason` says which.
    /// Sorting without belief in the claims takes such a blob, if it has no
    /// other fault, such as an [`UnlocatedWay`](Self::UnlocatedWay): it encodes the elements
    /// anew, and declares only what is left.
    NotIndexable { reason: Cow<'static, str> },
    /// The input is not in `Sort.Type_then_ID` order (its header does not
    /// declare it, or its blobs or elements contradict the declaration) and
    /// the operation needs that order. Blobs that are not decoded are judged by
    /// their indexdata, so false indexdata can be the cause too. `reason` says what was found.
    /// Diagnosing this requires checking element order as well as metadata:
    /// consistent indexdata alone does not establish sorted elements.
    Unsorted { reason: Cow<'static, str> },
    /// The header of the input declares that it can hold several versions of an
    /// element (`HistoricalInformation`), and the operation cannot take that
    /// with the options it was given. `reason` says why. Some operations can
    /// with other options, which their documentation names.
    HistoryNotAccepted { reason: Cow<'static, str> },
    /// A blob's indexdata (the `BlobHeader` element-kind and ID-range
    /// claim, including its element count) disagrees with what the blob
    /// holds. `reason` says how. Checking metadata diagnoses the disagreement.
    /// Re-indexing repairs the claim without encoding or sorting the elements,
    /// but refuses a blob that no indexdata can describe, such as one with
    /// several kinds of element or none. Sorting without belief in the claims
    /// encodes the first anew and leaves out the second.
    /// `contradiction` is set when the disagreement is a decoded element of
    /// a kind other than the claimed one, which a run that already decoded
    /// the blob establishes for free.
    IndexdataMismatch {
        reason: Cow<'static, str>,
        contradiction: Option<KindContradiction>,
    },
    /// Way node locations could not be resolved, and writing a `(0, 0)`
    /// placeholder for them was not allowed. Nothing was published, and no
    /// placeholder was written to a writer of the caller's. `count`
    /// is in the unit `counted` names, which differs by command.
    MissingNodeLocations { count: u64, counted: Unresolved },
    /// A way of the input has no locations for its nodes, although the header
    /// declares that every way has them (`LocationsOnWays`), and the operation
    /// was to encode ways anew under the same declaration. In a merge the way
    /// can be a copy that would not have been written. `id` is the ID of the way
    /// and `refs` the number of its nodes. An operation that copies the blob
    /// does not notice. If the input has all nodes of its ways, each in one
    /// place, `pbfhogg::transform::add_locations_to_ways` can look up the
    /// locations of all ways anew.
    UnlocatedWay { id: i64, refs: usize },
    /// To export ways with the locations of their nodes takes a table of the
    /// locations, which was judged too large for the memory that the
    /// [`Host`](crate::host::Host) reports. It was not created. Giving the ways
    /// their locations in a file first can need less memory:
    /// `pbfhogg::transform::add_locations_to_ways` has a way to do it without
    /// such a table. That asks for the locations of all ways, not only of those to
    /// export.
    SparseExportOverBudget {
        /// The size of the table: 8 bytes for each different node of the ways to
        /// export.
        store_bytes: u128,
        /// What negative node IDs need beside the table.
        extra_anon_bytes: u128,
        /// The memory that was reckoned to be left for the file cache. The table may
        /// take only a part of it.
        budget_bytes: u64,
        /// Whether the header of the input declares history. If it does, giving the
        /// ways their locations takes the file only if it keeps every node.
        history: bool,
    },
    /// A command opens its input more than once, and a later open found a
    /// different file at the input's path than the one the run pinned at its
    /// start (the path was renamed over or replaced). The run stops rather
    /// than read some of its passes from each file. The error's location
    /// names the input. Where the pinned file is reopened directly (Linux
    /// with `/proc`, see `pbfhogg::PinnedInput`) a replacement
    /// does not affect the run, and this is raised only if a reopen yields
    /// some other file regardless.
    InputReplaced,
    /// A blob being written exceeds a PBF format limit: `part` is `size`
    /// bytes against a `limit` it must stay under.
    BlobTooLarge {
        part: OversizePart,
        size: u64,
        limit: u64,
    },
    /// A change claims `version` for an object already held at the higher
    /// version `held`, and lower-version changes were not allowed.
    /// With `in_base` false, `held` was claimed by a change read earlier in the same
    /// run; with `in_base` true, `held` is the base PBF element's version
    /// and `version` the highest version the run's changes claimed for
    /// the object.
    VersionRegression {
        kind: crate::ElementKind,
        id: i64,
        version: i32,
        held: i32,
        in_base: bool,
    },
    /// The caller's request is invalid: arguments, configuration, or call
    /// order (such as writing after a writer completed).
    InvalidArgument {
        msg: Cow<'static, str>,
        source: Option<Arc<dyn StdError + Send + Sync>>,
    },
    /// Input content is malformed or out of range beyond PBF framing.
    InvalidData {
        msg: Cow<'static, str>,
        source: Option<Arc<dyn StdError + Send + Sync>>,
    },
    /// A broken internal invariant.
    Internal {
        msg: Cow<'static, str>,
        source: Option<Arc<dyn StdError + Send + Sync>>,
    },
    /// A panic on a thread the run owns (a worker, a writer thread, a
    /// decode task), caught at its join or `catch_unwind` and returned as
    /// this run's failure. Never a refusal of the input: it is a defect, in
    /// pbfhogg or in a callback it was given. Not every panic is caught: one
    /// can also go on in the thread that made the call.
    /// See [`Error::is_panic`] for finding one under wrapping.
    Panicked {
        /// Which thread or task panicked (`"writer thread"`,
        /// `"decode task"`, ...).
        who: Cow<'static, str>,
        /// The panic payload's text, or a placeholder for a payload that is
        /// not a string.
        payload: String,
    },
    /// An error returned by a caller-supplied callback; see
    /// [`Error::external`].
    External {
        msg: Cow<'static, str>,
        source: Option<Arc<dyn StdError + Send + Sync>>,
    },
    /// An output could not be prepared or published; see
    /// [`Output`](crate::Output#the-contract).
    Output(OutputError),
    /// The invocation's [`Invocation`](crate::host::Invocation) token was tripped and
    /// the run stopped at a checkpoint. Not a failure of the run: it stopped
    /// because it was asked to, every guard dropped (scratch and output
    /// staging removed) and nothing was published.
    Cancelled,
    /// The [`Invocation`](crate::host::Invocation) the call would run under
    /// has been sealed ([`Invocation::seal`](crate::host::Invocation::seal)),
    /// so it admits nothing more. Nothing was done.
    Sealed,
}

/// The decoded contradiction of a blob's indexdata kind claim, carried by
/// [`ErrorKind::IndexdataMismatch`]: the blob claims `claimed` elements and
/// holds at least one `found` element. `found` is one witness, chosen by a
/// fixed node, way, relation priority, not every foreign kind the blob holds.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct KindContradiction {
    /// The kind the blob's indexdata claims.
    pub claimed: crate::ElementKind,
    /// A kind the decoded blob holds that is not `claimed`.
    pub found: crate::ElementKind,
}

/// What the `count` of an [`ErrorKind::MissingNodeLocations`] counts.
#[non_exhaustive]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Unresolved {
    /// Way node references, each use of a node in each way counted once
    /// (add-locations-to-ways, and the export that looks locations up): the
    /// vertices that would be `(0, 0)`.
    WayNodeReferences {
        /// Whether the header of the input declares that its ways carry
        /// locations (`LocationsOnWays`), which the operation does not use. The
        /// nodes were then most likely dropped once the ways had them, and a
        /// placeholder would take the place of a location that is there.
        locations_on_ways: bool,
    },
    /// Distinct node IDs referenced by the ways a change creates or
    /// modifies (apply-changes with locations on ways), a node the change
    /// deletes included. Surviving base ways are not resolved, so their
    /// references are not counted.
    ChangedWayNodes,
}

impl Unresolved {
    /// The [`ErrorKind::MissingNodeLocations`] message for this unit.
    fn describe(self, f: &mut fmt::Formatter, count: u64) -> fmt::Result {
        match self {
            Unresolved::WayNodeReferences { locations_on_ways } => {
                write!(
                    f,
                    "{count} way node references (each use of a node in each way counted) \
                     could not be resolved to a node location. "
                )?;
                f.write_str(if locations_on_ways {
                    "The input declares that its ways carry locations, which are not used \
                     here: they would be replaced by (0, 0) where the node is missing, so no \
                     output was published. Use the locations that are there, or supply an \
                     input that holds those nodes"
                } else {
                    "Those vertices can only be \
                     written as (0, 0), which is a real coordinate off the coast of Ghana and \
                     cannot be told apart from genuine data by any reader, so no output was \
                     published. Supply an input that holds those nodes, or allow the \
                     placeholder coordinates"
                })
            }
            Unresolved::ChangedWayNodes => write!(
                f,
                "locations could not be resolved for {count} distinct nodes referenced by \
                 ways the change creates or modifies (a node the change deletes counts as \
                 unresolved). Their references can only be written as (0, 0), which is a \
                 real coordinate off the coast of Ghana and cannot be told apart from \
                 genuine data by any reader, so no output was published. Supply a base \
                 that holds those nodes, or a change that does not delete nodes its ways \
                 still use, or allow the placeholder coordinates"
            ),
        }
    }
}

/// Which part of a blob being written is over its format limit
/// ([`ErrorKind::BlobTooLarge`]).
#[non_exhaustive]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum OversizePart {
    /// The `BlobHeader`, even with its droppable tag index removed.
    Header,
    /// The `BlobHeader`, which would fit without the `WayMembers-v1` bitmap;
    /// the file header requires the bitmap on every way blob.
    HeaderWayMembers,
    /// A `BlobHeader` copied from the input with replacement fields appended
    /// (`degrade`'s corruption modes): the input header leaves no room for
    /// them. The blob's elements are not re-encoded, so no element cap
    /// bears on it.
    RewrittenHeader,
    /// The encoded `Blob` message of an `OSMData` blob. Element counts do not
    /// bound it: one element can exceed it alone.
    Body,
    /// The uncompressed `PrimitiveBlock` of an `OSMData` blob. Element counts
    /// do not bound it: one element with a very large tag value can exceed it
    /// alone.
    Payload,
    /// The uncompressed `HeaderBlock` of the `OSMHeader` blob. Its size comes
    /// from the header's own fields, so no element cap bears on it.
    OsmHeaderPayload,
    /// The encoded `Blob` message of the `OSMHeader` blob.
    OsmHeaderBody,
}

impl OversizePart {
    /// The [`ErrorKind::BlobTooLarge`] message for this part.
    ///
    /// The texts state the fact and no remedy. Whether the caller can cut
    /// its blocks smaller is the caller's business: most commands fix their
    /// element cap, and a front end that offers a lower one adds that advice
    /// itself (the CLI names its flag where the command has one).
    fn describe(self, f: &mut fmt::Formatter, size: u64, limit: u64) -> fmt::Result {
        match self {
            OversizePart::Header => write!(
                f,
                "BlobHeader is {size} bytes, must be smaller than {limit} even without \
                 its tag index"
            ),
            OversizePart::HeaderWayMembers => write!(
                f,
                "BlobHeader is {size} bytes, must be smaller than {limit}: the \
                 file header requires a WayMembers-v1 bitmap on every way blob"
            ),
            OversizePart::RewrittenHeader => write!(
                f,
                "BlobHeader rewritten with its replacement fields is {size} bytes, must be \
                 smaller than {limit}; the input header leaves no room for them"
            ),
            OversizePart::Body => {
                write!(f, "blob body is {size} bytes, must be smaller than {limit}")
            }
            OversizePart::Payload => write!(
                f,
                "uncompressed blob payload is {size} bytes, must be at most {limit}"
            ),
            OversizePart::OsmHeaderPayload => write!(
                f,
                "uncompressed OSMHeader block is {size} bytes, must be at most {limit}; \
                 smaller header fields shrink it"
            ),
            OversizePart::OsmHeaderBody => write!(
                f,
                "OSMHeader blob body is {size} bytes, must be smaller than {limit}; \
                 smaller header fields shrink it"
            ),
        }
    }
}

/// Why an output was refused or could not be published.
///
/// The texts name no front-end flag: how a caller grants overwrite
/// permission is the caller's business.
#[non_exhaustive]
#[derive(Debug)]
pub enum OutputError {
    /// The destination exists and replacing it was not requested.
    Exists { path: PathBuf },
    /// The destination is a symlink. Refused whatever the overwrite intent.
    Symlink { path: PathBuf, target: PathBuf },
    /// A file output's destination exists and is not a regular file.
    NotAFile { path: PathBuf },
    /// A directory output's destination exists and is not a directory.
    NotADirectory { path: PathBuf },
    /// A directory output's destination is a mount point.
    MountPoint { path: PathBuf },
    /// The path names no file or directory (empty, a root, or ending in
    /// `..`).
    InvalidPath { path: PathBuf },
    /// Two outputs of one run resolve to the same file.
    Collision { first: PathBuf, second: PathBuf },
    /// Publication without replacement needs an exclusive rename (or, for a
    /// file, a hard link), and this filesystem offers neither.
    ExclusivePublishUnsupported { path: PathBuf, source: io::Error },
    /// The output *was* published; syncing a directory its publication
    /// changed (its own, or the one its staging entry left) failed, so its
    /// survival across a crash is unconfirmed. Every previous output the
    /// publication moved aside is kept, never removed, at the paths in
    /// `kept`; `kept_synced` is false when syncing one of those backups
    /// failed as well, so their own durability is unconfirmed too.
    ///
    /// The work was complete, so an operation that published its own output has a
    /// result all the same. `result` holds it, in the type that the operation
    /// returns when it succeeds: see [`Error::published_result`]. From
    /// `BoundOutput::publish` and its like, which return nothing, it is `()`.
    Unsynced {
        path: PathBuf,
        source: io::Error,
        kept: Vec<PathBuf>,
        kept_synced: bool,
        result: Box<dyn std::any::Any + Send + Sync>,
    },
    /// The destination's name, or a directory on the way to it, is one of
    /// the names pbfhogg leaves behind (`component`): an output is never
    /// written as, or inside, a staging entry, a backup or a run directory.
    ReservedName { path: PathBuf, component: PathBuf },
    /// A directory output to be replaced holds entries pbfhogg never deletes
    /// (a backup, a staging entry, a run directory, possibly live, or an
    /// older version's scratch), which replacing the directory would delete
    /// with it. Nothing was installed.
    HoldsLeftovers {
        path: PathBuf,
        entries: Vec<PathBuf>,
    },
    /// A directory output to be replaced holds the run's own input: the
    /// name `input` that the caller supplied, or the last remaining link to
    /// the file being read, which replacing the directory would delete.
    /// Nothing was installed.
    HoldsInput { path: PathBuf, input: PathBuf },
    /// A directory output to be replaced has mount points below it
    /// (`mounts`: a mounted directory, or a bind mount over a file). The
    /// previous directory is renamed aside with its mounts and then removed
    /// recursively, which would delete what a mounted directory holds (a
    /// mounted file the kernel refuses to unlink, but only after the
    /// removal has begun). Nothing was installed.
    HoldsMount { path: PathBuf, mounts: Vec<PathBuf> },
    /// Publishing failed and undoing it failed too, or was impossible (a
    /// lone file renamed over its previous output, which no backup holds,
    /// stays published). Each entry says what was left where; nothing it
    /// names was deleted.
    RollbackIncomplete {
        unresolved: Vec<String>,
        source: Error,
    },
    /// Publication was reached without a finished writing session: no writer
    /// was ever opened on the output, or its writer was never finished, was
    /// dropped, or reported an error. Nothing was installed.
    Unfinished { path: PathBuf },
    /// The staging entry is no longer the file reserved for this output, so
    /// what was synced is not what would be installed. Nothing was installed.
    StagingReplaced { path: PathBuf },
    /// The caller-chosen staging directory `dir` cannot hold the staging
    /// entry of `destination`, for the reason `problem` gives.
    ///
    /// Usually refused at construction, before the output's staging entry
    /// is reserved (a set checks every member before reserving any), and
    /// then `source` is `None`. A rename refused at publication as crossing
    /// a filesystem or mount boundary, which the construction check could
    /// not foresee, is reported as [`StagingProblem::OtherMount`] too, with
    /// the refusal in `source`; it ends the publication like any failed
    /// install, and a rollback that cannot complete is reported as
    /// [`OutputError::RollbackIncomplete`] with this error as its source.
    StagingDir {
        dir: PathBuf,
        destination: PathBuf,
        problem: StagingProblem,
        source: Option<io::Error>,
    },
}

/// Why a caller-chosen staging directory cannot serve an output.
#[non_exhaustive]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StagingProblem {
    /// It does not exist (or is a symlink to nothing).
    Missing,
    /// It exists and is not a directory.
    NotADirectory,
    /// A rename from it into the destination's directory is refused as
    /// crossing a filesystem or mount boundary (another device, another
    /// mount of the same device such as a bind mount, or a filesystem that
    /// refuses the rename as such), and publication is that rename.
    OtherMount,
    /// The destination's directory is the staging directory or lies inside
    /// it. A caller removes its staging directory whole, which would delete
    /// the output, or a backup of the previous one kept beside it.
    HoldsDestination,
    /// It lies inside the directory output it would stage, which
    /// publication replaces.
    InsideDestination,
}

impl fmt::Display for OutputError {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        match self {
            Self::Exists { path } => write!(
                f,
                "output {} already exists and replacing it was not requested",
                path.display()
            ),
            Self::Symlink { path, target } => write!(
                f,
                "output {} is a symlink to {}; an output is never written over a symlink",
                path.display(),
                target.display()
            ),
            Self::NotAFile { path } => write!(
                f,
                "output {} exists and is not a regular file",
                path.display()
            ),
            Self::NotADirectory { path } => {
                write!(f, "output {} exists and is not a directory", path.display())
            }
            Self::MountPoint { path } => write!(
                f,
                "output directory {} is a mount point; publication renames the directory \
                 itself, which a mount point cannot be",
                path.display()
            ),
            Self::InvalidPath { path } => write!(
                f,
                "output path '{}' does not name a file or directory",
                path.display()
            ),
            Self::Collision { first, second } => write!(
                f,
                "outputs {} and {} resolve to the same file",
                first.display(),
                second.display()
            ),
            Self::ExclusivePublishUnsupported { path, .. } => write!(
                f,
                "cannot publish {} without risking replacing an entry that appeared meanwhile: \
                 the filesystem supports neither an exclusive rename nor, for a file, a hard link",
                path.display()
            ),
            Self::Unsynced {
                path,
                kept,
                kept_synced,
                ..
            } => write_unsynced(f, path, kept, *kept_synced),
            Self::ReservedName { path, component } => write!(
                f,
                "output {} is refused: {} is a name pbfhogg uses for its own staging, backups \
                 or scratch, and an output is never written as or inside one",
                path.display(),
                component.display()
            ),
            Self::HoldsLeftovers { path, entries } => write!(
                f,
                "output directory {} cannot be replaced: it holds {}, which replacing it would \
                 delete. pbfhogg never deletes these (a backup can be the only copy of a \
                 previous output, a run directory can be in use); move or remove them yourself \
                 first",
                path.display(),
                join_paths(entries)
            ),
            Self::HoldsInput { path, input } => write!(
                f,
                "output directory {} cannot be replaced: it holds the input {} (or its last \
                 remaining link), which replacing it would delete; move the input out first",
                path.display(),
                input.display()
            ),
            Self::HoldsMount { path, mounts } => write_holds_mount(f, path, mounts),
            Self::RollbackIncomplete { unresolved, .. } => write!(
                f,
                "publishing the output failed and could not be fully undone: {}",
                unresolved.join("; ")
            ),
            Self::Unfinished { path } => write!(
                f,
                "output {} was not published: no writer finished it (none was opened, it was \
                 not finished, or it reported an error)",
                path.display()
            ),
            Self::StagingReplaced { path } => write!(
                f,
                "output {} was not published: its staging file was replaced while the run wrote it",
                path.display()
            ),
            Self::StagingDir {
                dir,
                destination,
                problem,
                ..
            } => write_staging_dir(f, dir, destination, *problem),
        }
    }
}

fn write_staging_dir(
    f: &mut fmt::Formatter,
    dir: &std::path::Path,
    destination: &std::path::Path,
    problem: StagingProblem,
) -> fmt::Result {
    let (dir, destination) = (dir.display(), destination.display());
    match problem {
        StagingProblem::Missing => write!(f, "staging directory {dir} does not exist"),
        StagingProblem::NotADirectory => write!(f, "staging directory {dir} is not a directory"),
        StagingProblem::OtherMount => write!(
            f,
            "staging directory {dir} cannot stage output {destination}: a rename from it into \
             the output's directory is refused as crossing a filesystem or mount boundary (a \
             bind mount of the same device counts as another mount), and publication renames \
             the staging entry into place"
        ),
        StagingProblem::HoldsDestination => write!(
            f,
            "staging directory {dir} is or contains the directory of output {destination}; \
             removing the staging directory would then delete the output, or a backup of the \
             previous one kept beside it"
        ),
        StagingProblem::InsideDestination => write!(
            f,
            "staging directory {dir} lies inside output directory {destination}, which \
             publication replaces"
        ),
    }
}

fn join_paths(paths: &[PathBuf]) -> String {
    paths
        .iter()
        .map(|p| p.display().to_string())
        .collect::<Vec<_>>()
        .join(", ")
}

fn write_holds_mount(f: &mut fmt::Formatter, path: &Path, mounts: &[PathBuf]) -> fmt::Result {
    write!(
        f,
        "output directory {} cannot be replaced: {} below it is a mount point, and replacing \
         the directory would remove it recursively, descending into the mount; unmount it \
         first",
        path.display(),
        join_paths(mounts)
    )
}

fn write_unsynced(
    f: &mut fmt::Formatter,
    path: &std::path::Path,
    kept: &[PathBuf],
    kept_synced: bool,
) -> fmt::Result {
    write!(
        f,
        "output {} was published, but syncing a directory its publication changed failed, so \
         it may not survive a \
         crash",
        path.display()
    )?;
    if !kept.is_empty() {
        write!(
            f,
            "; the previous output it replaced is kept at {} and pbfhogg will not remove it",
            join_paths(kept)
        )?;
        if !kept_synced {
            f.write_str(", though syncing that copy failed too")?;
        }
    }
    Ok(())
}

/// An error that occurs when decoding a blob.
#[non_exhaustive]
#[derive(Debug)]
pub enum BlobError {
    /// Header size could not be decoded to a u32.
    InvalidHeaderSize,
    /// Blob header is bigger than [`MAX_BLOB_HEADER_SIZE`](blob/MAX_BLOB_HEADER_SIZE.v.html).
    HeaderTooBig {
        /// Blob header size in bytes.
        size: u64,
    },
    /// Blob content is bigger than [`MAX_BLOB_MESSAGE_SIZE`](blob/MAX_BLOB_MESSAGE_SIZE.v.html).
    MessageTooBig {
        /// Blob content size in bytes.
        size: u64,
    },
    /// `BlobHeader.datasize` declares a serialized `Blob` message bigger than
    /// [`MAX_BLOB_DATASIZE`](blob/MAX_BLOB_DATASIZE.v.html). Rejected before the
    /// compressed body is allocated, so a hostile declared size cannot force an
    /// outsized pre-decompression allocation.
    DataSizeTooBig {
        /// Declared `datasize` in bytes.
        size: u64,
    },
    /// The blob is empty because the `raw` and `zlib-data` fields are missing.
    Empty,
    /// Blob header declares a zero or negative `datasize`.
    InvalidDataSize {
        /// The zero or negative datasize value.
        size: i32,
    },
}

impl From<io::Error> for Error {
    fn from(err: io::Error) -> Error {
        // Preserve structured setup failures carried through the Write API.
        if err
            .get_ref()
            .is_some_and(<dyn std::error::Error + Send + Sync>::is::<Error>)
        {
            match err
                .into_inner()
                .and_then(|inner| inner.downcast::<Error>().ok())
            {
                Some(inner) => *inner,
                None => unreachable!("checked Error payload"),
            }
        } else {
            new_error(ErrorKind::Io(err))
        }
    }
}

impl From<protohoggr::WireError> for Error {
    fn from(err: protohoggr::WireError) -> Error {
        new_error(ErrorKind::WireFormat { msg: err.as_str() })
    }
}

impl From<Error> for io::Error {
    fn from(err: Error) -> io::Error {
        // The full error rides inside the io::Error, so it round trips
        // exactly through `From<io::Error> for Error`. Only the outer
        // `io::ErrorKind` is derived, so `Write` layers keep reporting
        // StorageFull, Interrupted and BrokenPipe for an `Io` error. The
        // outer error has no raw OS error: decisions on errno must look at
        // the original syscall error before converting.
        //
        // Every fault of the input is `InvalidData`, a file that is sound but
        // that pbfhogg or the operation cannot take included, except that a
        // truncated one is an `Io` of `UnexpectedEof`. The match has no
        // wildcard, so that a new kind is put in its place.
        let kind = match err.kind() {
            ErrorKind::Io(inner) => inner.kind(),
            // The system or the file system cannot do what was asked. Only the
            // first is a missing feature, which the CLI tells by the kind here,
            // not by that of the `io::Error`.
            ErrorKind::PlatformUnsupported { .. }
            | ErrorKind::Output(OutputError::ExclusivePublishUnsupported { .. }) => {
                io::ErrorKind::Unsupported
            }
            ErrorKind::InvalidData { .. }
            | ErrorKind::StringtableUtf8 { .. }
            | ErrorKind::StringtableIndexOutOfBounds { .. }
            | ErrorKind::Blob(_)
            | ErrorKind::WireFormat { .. }
            | ErrorKind::MissingHeader
            | ErrorKind::MissingFeature(_)
            | ErrorKind::UnsupportedRequiredFeature(_)
            | ErrorKind::MissingIndexdata { .. }
            | ErrorKind::NotIndexable { .. }
            | ErrorKind::Unsorted { .. }
            | ErrorKind::HistoryNotAccepted { .. }
            | ErrorKind::IndexdataMismatch { .. }
            | ErrorKind::MissingNodeLocations { .. }
            | ErrorKind::UnlocatedWay { .. }
            | ErrorKind::InputReplaced
            | ErrorKind::VersionRegression { .. } => io::ErrorKind::InvalidData,
            ErrorKind::InvalidArgument { .. } | ErrorKind::BlobTooLarge { .. } => {
                io::ErrorKind::InvalidInput
            }
            ErrorKind::Output(OutputError::Exists { .. } | OutputError::Collision { .. }) => {
                io::ErrorKind::AlreadyExists
            }
            ErrorKind::Output(
                OutputError::Symlink { .. }
                | OutputError::NotAFile { .. }
                | OutputError::NotADirectory { .. }
                | OutputError::MountPoint { .. }
                | OutputError::InvalidPath { .. }
                | OutputError::ReservedName { .. }
                | OutputError::StagingDir { .. },
            ) => io::ErrorKind::InvalidInput,
            ErrorKind::Output(
                OutputError::Unsynced { .. }
                | OutputError::HoldsLeftovers { .. }
                | OutputError::HoldsInput { .. }
                | OutputError::HoldsMount { .. }
                | OutputError::RollbackIncomplete { .. }
                | OutputError::Unfinished { .. }
                | OutputError::StagingReplaced { .. },
            )
            | ErrorKind::SparseExportOverBudget { .. }
            | ErrorKind::Internal { .. }
            | ErrorKind::Panicked { .. }
            | ErrorKind::External { .. }
            // Not `Interrupted`, which `Read` and `Write` callers answer by
            // trying again.
            | ErrorKind::Cancelled
            | ErrorKind::Sealed => io::ErrorKind::Other,
        };
        io::Error::new(kind, err)
    }
}

/// The `pbfhogg::Error` an `io::Error` carries as its payload, if any, seen
/// through any number of `io::Error` layers wrapped around it.
/// Whether `err` carries a cancellation raised by one of the crate's own
/// checkpoints (an `io::Read` adapter that observed a tripped token).
pub(crate) fn io_carries_cancellation(err: &io::Error) -> bool {
    carried_error(err).is_some_and(Error::is_cancelled)
}

/// Whether `err`'s chain holds an [`ErrorKind::Panicked`]: every
/// `pbfhogg::Error` link by kind, every `io::Error` through its payload
/// (whose `source()` skips the payload itself), anything else through
/// `source()`.
fn chain_has_panic(err: &(dyn StdError + 'static)) -> bool {
    let mut current = Some(err);
    while let Some(link) = current {
        current = if let Some(error) = link.downcast_ref::<Error>() {
            match error.kind() {
                ErrorKind::Panicked { .. } => return true,
                ErrorKind::Io(io) => io.get_ref().map(|inner| inner as &(dyn StdError + 'static)),
                _ => error.structural_source(),
            }
        } else if let Some(io) = link.downcast_ref::<io::Error>() {
            io.get_ref().map(|inner| inner as &(dyn StdError + 'static))
        } else {
            link.source()
        };
    }
    false
}

fn carried_error(err: &io::Error) -> Option<&Error> {
    let mut payload: &(dyn StdError + 'static) = err.get_ref()?;
    loop {
        if let Some(error) = payload.downcast_ref::<Error>() {
            return Some(error);
        }
        payload = payload.downcast_ref::<io::Error>()?.get_ref()?;
    }
}

/// An error's own message, without context, location or causes.
struct Message<'a>(&'a Error);

// Removed deprecated `description()` (deprecated since Rust 1.42) and `cause()` (deprecated
// since Rust 1.33). Callers should use the `Display` impl (below) for human-readable error
// messages - it covers all ErrorKind variants. The `source()` method is the modern replacement
// for `cause()` with the same semantics. BlobError variants have no underlying source error,
// so they return None.
impl StdError for Error {
    fn source(&self) -> Option<&(dyn StdError + 'static)> {
        match *self.0.kind {
            // Like std's `io::Error`: the payload is not a separate link.
            // The CLI exit-code walker inspects the `io::Error` directly.
            ErrorKind::Io(ref err) => err.source(),
            _ => self.structural_source(),
        }
    }
}

impl fmt::Display for Error {
    /// This error's own context, message and location. The text of its
    /// source is never included; see [`Error::report`].
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        for context in &self.0.context {
            write!(f, "{context}: ")?;
        }
        fmt::Display::fmt(&Message(self), f)?;
        // The "where": which input, which blob, which byte.
        if let Some(location) = self.0.location.as_ref().filter(|l| !l.is_empty()) {
            write!(f, " ({location})")?;
        }
        Ok(())
    }
}

impl fmt::Display for Message<'_> {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        match *self.0.0.kind {
            ErrorKind::Io(ref err) => fmt::Display::fmt(err, f),
            ErrorKind::PlatformUnsupported { feature, .. } => {
                write!(f, "platform feature {feature} unavailable")
            }
            ErrorKind::InvalidArgument { ref msg, .. }
            | ErrorKind::InvalidData { ref msg, .. }
            | ErrorKind::Internal { ref msg, .. }
            | ErrorKind::External { ref msg, .. } => f.write_str(msg),
            ErrorKind::Panicked {
                ref who,
                ref payload,
            } => write!(f, "{who} panicked: {payload}"),
            // These name no command and no flag: how to index, sort or
            // check a file, and which switch grants what, is the front end's
            // advice to give (the CLI maps each kind to its own).
            ErrorKind::MissingIndexdata { ref reason, .. }
            | ErrorKind::NotIndexable { ref reason }
            | ErrorKind::Unsorted { ref reason }
            | ErrorKind::HistoryNotAccepted { ref reason }
            | ErrorKind::IndexdataMismatch { ref reason, .. } => f.write_str(reason),
            ErrorKind::MissingNodeLocations { count, counted } => counted.describe(f, count),
            ErrorKind::UnlocatedWay { id, refs } => write!(
                f,
                "way {id}: the input declares LocationsOnWays, but the way has {refs} node \
                 ref(s) and 0 inline location(s)"
            ),
            ErrorKind::SparseExportOverBudget { budget_bytes, .. } => write!(
                f,
                "the table of node locations that exporting the ways needs was judged too large for a page-cache budget of {budget_bytes} bytes"
            ),
            ErrorKind::InputReplaced => write!(
                f,
                "the input was replaced while the run was reading it: a later open found a \
                 different file at its path than the one the run started on, so the run \
                 stopped rather than read some of its passes from each"
            ),
            ErrorKind::BlobTooLarge { part, size, limit } => part.describe(f, size, limit),
            ErrorKind::VersionRegression {
                kind,
                id,
                version,
                held,
                in_base,
            } => fmt_version_regression(f, kind, id, (version, held), in_base),
            ErrorKind::Output(ref output) => fmt::Display::fmt(output, f),
            ErrorKind::StringtableUtf8 { index, .. } => {
                write!(f, "invalid UTF-8 at string table index {index}")
            }
            ErrorKind::StringtableIndexOutOfBounds { index } => {
                write!(f, "stringtable index out of bounds: {index}")
            }
            ErrorKind::Blob(BlobError::InvalidHeaderSize) => {
                // The only producer is the zero-length frame prefix in
                // `read::frame::check_header_len`. The old wording ("could not
                // be decoded") described a decode failure that never happens:
                // the four bytes decode fine, they just declare nothing.
                write!(
                    f,
                    "blob header size is zero: a frame must describe a blob, so a run of \
                     zero bytes is a corrupt file rather than a stream of empty frames"
                )
            }
            ErrorKind::Blob(BlobError::HeaderTooBig { size }) => {
                write!(f, "blob header is too big: {size} bytes")
            }
            ErrorKind::Blob(BlobError::MessageTooBig { size }) => {
                write!(f, "blob message is too big: {size} bytes")
            }
            ErrorKind::Blob(BlobError::DataSizeTooBig { size }) => {
                write!(f, "blob header declares datasize too big: {size} bytes")
            }
            ErrorKind::Blob(BlobError::Empty) => {
                write!(f, "blob is missing fields 'raw' and 'zlib_data'")
            }
            ErrorKind::Blob(BlobError::InvalidDataSize { size }) => {
                write!(f, "blob header datasize must be positive, got {size}")
            }
            ErrorKind::WireFormat { msg } => {
                write!(f, "wire format error: {msg}")
            }
            ErrorKind::MissingHeader => {
                write!(f, "PBF file does not start with an OsmHeader blob")
            }
            ErrorKind::UnsupportedRequiredFeature(ref feature) => {
                write!(f, "input PBF requires a feature not supported: {feature:?}")
            }
            ErrorKind::Cancelled => {
                write!(
                    f,
                    "cancelled: the run stopped before completing and published nothing"
                )
            }
            ErrorKind::Sealed => {
                write!(
                    f,
                    "the invocation has been sealed and admits nothing more; nothing was done"
                )
            }
            // The operation that needs the feature is the context of the
            // error; what to do about it is the front end's advice.
            ErrorKind::MissingFeature(feature) => {
                write!(f, "the input header does not declare {feature}")
            }
        }
    }
}

/// Classify a failed `open(2)` with `O_DIRECT`. `EINVAL` and `EOPNOTSUPP`
/// at open are the filesystem refusing direct I/O (tmpfs, some overlay and
/// network filesystems); every other errno stays an ordinary I/O failure.
/// Only the open is classified this way: an `EINVAL` from a later read or
/// write is an alignment bug, never a platform refusal. (An alignment the
/// file reports and the buffers cannot keep is refused at open, by
/// `crate::direct_io`, before any transfer.)
#[cfg(any(feature = "linux-direct-io", feature = "linux-io-uring"))]
pub(crate) fn direct_io_open_error(error: io::Error) -> Error {
    if matches!(error.raw_os_error(), Some(libc::EINVAL | libc::EOPNOTSUPP)) {
        Error::platform_unsupported("direct-io", error)
    } else {
        Error::from(error)
    }
}

/// A failed open of `path`, rendered as the file it was about. The original
/// `io::Error` stays the cause.
#[cfg(feature = "linux-direct-io")]
#[derive(Debug)]
struct OpenFailed {
    path: String,
    source: io::Error,
}

#[cfg(feature = "linux-direct-io")]
impl fmt::Display for OpenFailed {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        write!(f, "failed to open {}: {}", self.path, self.source)
    }
}

#[cfg(feature = "linux-direct-io")]
impl StdError for OpenFailed {
    fn source(&self) -> Option<&(dyn StdError + 'static)> {
        Some(&self.source)
    }
}

/// [`direct_io_open_error`] for a read-side open of `path`. A platform
/// refusal renders as `platform feature direct-io unavailable: failed to
/// open <path>: <os text>`: the path rides inside the refusal's source, so
/// the refusal stays the outermost text. Any other failure is an ordinary
/// `Io` error with the context `failed to open <path>`, the text of the
/// buffered open (`crate::read::input::open`). Named here, where the failed
/// call is known to be the open, so no opener names it again.
#[cfg(feature = "linux-direct-io")]
pub(crate) fn direct_io_open_error_at(path: &Path, error: io::Error) -> Error {
    if matches!(error.raw_os_error(), Some(libc::EINVAL | libc::EOPNOTSUPP)) {
        let kind = error.kind();
        let named = io::Error::new(
            kind,
            OpenFailed {
                path: path.display().to_string(),
                source: error,
            },
        );
        Error::platform_unsupported("direct-io", named)
    } else {
        Error::from(error).context(format!("failed to open {}", path.display()))
    }
}

#[cfg(all(test, any(feature = "linux-direct-io", feature = "linux-io-uring")))]
mod platform_tests {
    use super::*;

    #[cfg(feature = "linux-direct-io")]
    #[test]
    fn read_side_refusal_renders_in_the_documented_order() {
        let refused = direct_io_open_error_at(
            Path::new("/some/in.osm.pbf"),
            io::Error::from_raw_os_error(libc::EINVAL),
        );
        assert!(matches!(
            refused.kind(),
            ErrorKind::PlatformUnsupported {
                feature: "direct-io",
                ..
            }
        ));
        let os_text = io::Error::from_raw_os_error(libc::EINVAL).to_string();
        assert_eq!(
            refused.report(),
            format!(
                "platform feature direct-io unavailable: failed to open /some/in.osm.pbf: {os_text}"
            )
        );
    }

    #[test]
    fn setup_error_survives_io_result_carrier() {
        let carried = io::Error::from(Error::platform_unsupported(
            "io-uring",
            io::Error::from_raw_os_error(libc::EPERM),
        ));
        let error = Error::from(carried);
        assert!(
            matches!(error.kind(), ErrorKind::PlatformUnsupported { feature: "io-uring", source }
            if source.raw_os_error() == Some(libc::EPERM))
        );
        assert!(error.source().is_some());
    }

    #[test]
    fn raw_io_errors_are_not_platform_refusals() {
        for errno in [libc::EINVAL, libc::ENOSPC, libc::EIO, libc::ENOMEM] {
            let error = Error::from(io::Error::from_raw_os_error(errno));
            assert!(matches!(error.kind(), ErrorKind::Io(source)
                if source.raw_os_error() == Some(errno)));
        }
    }

    #[cfg(feature = "linux-direct-io")]
    #[test]
    fn context_keeps_the_platform_refusal() {
        let refused = direct_io_open_error(io::Error::from_raw_os_error(libc::EINVAL));
        let named = refused.context("failed to open x");
        assert!(matches!(
            named.kind(),
            ErrorKind::PlatformUnsupported {
                feature: "direct-io",
                ..
            }
        ));
        // Display no longer includes the source's text; `report()` does.
        assert!(named.report().contains("failed to open x"));

        let plain = direct_io_open_error(io::Error::from_raw_os_error(libc::ENOENT));
        assert!(matches!(plain.kind(), ErrorKind::Io(e)
            if e.raw_os_error() == Some(libc::ENOENT)));
    }
}

/// An error with no cause of its own, whose `Display` is the whole message:
/// what [`Error::invalid_argument_from`] and [`Error::invalid_data_from`]
/// flatten into a message. A whitelist, not a proof: each implementation is
/// a promise that the type's `source()` is `None`, kept beside the type (and
/// covered by a test for the crate's own), and there is no blanket impl. The
/// standard UTF-8 errors are on it by their documented structure.
pub(crate) trait Leaf: StdError {}

impl Leaf for Utf8Error {}
impl Leaf for std::string::FromUtf8Error {}

#[cfg(test)]
mod tests {
    use super::*;

    /// Every whitelisted leaf the crate owns (the geocode ones are checked
    /// in `geocode_index::format`) and the standard ones really have no
    /// cause, so flattening them loses nothing.
    #[test]
    #[allow(clippy::unwrap_used)]
    fn leaf_errors_have_no_source() {
        let coord = crate::coord_pack::validate_lat("lat", 91.0).unwrap_err();
        assert!(coord.source().is_none());
        let time = crate::timestamp::parse_rfc3339_utc("not a time").unwrap_err();
        assert!(time.source().is_none());
        let from_utf8 = String::from_utf8(vec![0xff]).unwrap_err();
        assert!(from_utf8.utf8_error().source().is_none());
        assert!(from_utf8.source().is_none());
    }

    /// A caught panic is its own kind, reads `<who> panicked: <payload>`,
    /// and is found however it is wrapped: context, `io::Error` carriers
    /// nested any depth, and as the cause of another kind, through a
    /// foreign error in between. Nothing else is a panic, an `Internal`
    /// error included.
    #[test]
    fn a_caught_panic_is_found_under_every_wrapping() {
        let payload: Box<dyn std::any::Any + Send> = Box::new("boom 7");
        let panic = panic_error("writer thread", payload);
        assert!(matches!(
            panic.kind(),
            ErrorKind::Panicked { who, payload } if who == "writer thread" && payload == "boom 7"
        ));
        assert_eq!(panic.to_string(), "writer thread panicked: boom 7");
        assert!(panic.is_panic());
        assert!(panic.clone().context("stage 3").is_panic());
        let nested = Error::from(io::Error::other(io::Error::from(panic.clone())));
        assert!(matches!(nested.kind(), ErrorKind::Io(_)));
        assert!(nested.is_panic());
        assert!(Error::external(io::Error::from(panic.clone())).is_panic());
        assert!(Error::invalid_data_with("bad block", panic).is_panic());

        assert!(!Error::internal("broken invariant").is_panic());
        assert!(!invalid_data("x").is_panic());
        assert!(!Error::from(io::Error::other("plain")).is_panic());
        assert!(!Error::external(io::Error::other("plain")).is_panic());
    }

    /// A defect is one of two kinds, behind carriers and context too. An
    /// internal error that is only the cause of another is not.
    #[test]
    fn a_defect_is_an_internal_error_or_a_panic() {
        let carried = |e: Error| {
            let e = Error::from(io::Error::other(io::Error::from(e)));
            assert!(matches!(e.kind(), ErrorKind::Io(_)));
            e
        };
        for defect in [
            || Error::internal("broken"),
            || panic_error("worker", Box::new("boom")),
        ] {
            assert!(defect().is_defect());
            assert!(defect().context("pass 1").is_defect());
            assert!(carried(defect()).is_defect());
        }
        for other in [
            invalid_data("x"),
            Error::from(io::Error::other("disk")),
            carried(invalid_data("x")),
            Error::invalid_data_with("x", Error::internal("cause")),
        ] {
            assert!(!other.is_defect(), "{other:?}");
        }
    }

    fn invalid_data(msg: &'static str) -> Error {
        new_error(ErrorKind::InvalidData {
            msg: Cow::Borrowed(msg),
            source: None,
        })
    }

    fn location(file: &str, blob: u64, offset: u64) -> Location {
        Location {
            file: Some(Arc::from(Path::new(file))),
            blob: Some(blob),
            offset: Some(ByteOffset(offset)),
        }
    }

    #[test]
    fn display_is_own_context_message_and_location_only() {
        let err = Error::from(io::Error::other("disk gone"))
            .context("writing")
            .context("pass 2")
            .locate(Location {
                file: Some(Arc::from(Path::new("a.pbf"))),
                blob: Some(3),
                offset: None,
            });
        assert_eq!(
            err.to_string(),
            "pass 2: writing: disk gone (in a.pbf, blob 3)"
        );

        let wrapped = new_error(ErrorKind::InvalidArgument {
            msg: Cow::Borrowed("bad bbox"),
            source: Some(Arc::new(invalid_data("lat out of range"))),
        });
        assert_eq!(wrapped.to_string(), "bad bbox");
        assert_eq!(wrapped.report(), "bad bbox: lat out of range");
    }

    #[test]
    fn report_places_location_last_and_prints_duplicates_once() {
        let inner = invalid_data("bad tag").locate(location("a.pbf", 7, 99));
        let outer = new_error(ErrorKind::Internal {
            msg: Cow::Borrowed("worker failed"),
            source: Some(Arc::new(inner)),
        })
        .context("decode")
        .locate(location("a.pbf", 7, 99));
        assert_eq!(
            outer.report(),
            "decode: worker failed: bad tag (in a.pbf, blob 7, at byte offset 99)"
        );

        let other = new_error(ErrorKind::Internal {
            msg: Cow::Borrowed("outer"),
            source: Some(Arc::new(
                invalid_data("inner").locate(location("b.pbf", 1, 2)),
            )),
        })
        .locate(location("a.pbf", 7, 99));
        assert_eq!(
            other.report(),
            "outer: inner (in a.pbf, blob 7, at byte offset 99) (in b.pbf, blob 1, at byte offset 2)"
        );
    }

    #[test]
    fn report_reproduces_todays_text() {
        let utf8 = String::from_utf8(vec![0xff])
            .expect_err("invalid")
            .utf8_error();
        let err = new_error(ErrorKind::StringtableUtf8 {
            err: utf8,
            index: 4,
        })
        .locate(Location {
            offset: Some(ByteOffset(10)),
            ..Location::default()
        });
        assert_eq!(
            err.report(),
            format!("invalid UTF-8 at string table index 4: {utf8} (at byte offset 10)")
        );
        let platform = Error::platform_unsupported("direct-io", io::Error::other("nope"));
        assert_eq!(
            platform.report(),
            "platform feature direct-io unavailable: nope"
        );
        assert_eq!(
            platform.to_string(),
            "platform feature direct-io unavailable"
        );
    }

    #[test]
    fn report_sees_through_an_io_carrier_and_stops_at_foreign_errors() {
        let inner = invalid_data("bad")
            .context("ctx")
            .locate(location("a.pbf", 1, 2));
        let carried = Error::from(io::Error::from(inner));
        assert_eq!(
            carried.report(),
            "ctx: bad (in a.pbf, blob 1, at byte offset 2)"
        );

        let foreign = io::Error::other(ForeignWithSource);
        assert_eq!(Error::from(foreign).report(), "foreign");
        let external = Error::external(ForeignWithSource);
        assert_eq!(external.report(), "callback error: foreign");
    }

    #[test]
    fn report_sees_through_nested_io_carriers() {
        let inner = invalid_data("bad").context("ctx");
        let double = io::Error::other(io::Error::from(inner));
        assert_eq!(Error::from(double).report(), "ctx: bad");
    }

    #[derive(Debug)]
    struct ForeignWithSource;
    impl fmt::Display for ForeignWithSource {
        fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
            f.write_str("foreign")
        }
    }
    impl StdError for ForeignWithSource {
        fn source(&self) -> Option<&(dyn StdError + 'static)> {
            Some(&FOREIGN_ROOT)
        }
    }
    #[derive(Debug)]
    struct ForeignRoot;
    impl fmt::Display for ForeignRoot {
        fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
            f.write_str("must not be printed")
        }
    }
    impl StdError for ForeignRoot {}
    static FOREIGN_ROOT: ForeignRoot = ForeignRoot;

    #[test]
    fn locate_applies_as_a_unit_and_empty_counts_as_none() {
        let err = invalid_data("x").locate(Location::default());
        assert!(err.0.location.is_none());
        let err = err.locate(location("a.pbf", 1, 2));
        let err = err.locate(Location {
            file: Some(Arc::from(Path::new("b.pbf"))),
            ..Location::default()
        });
        assert_eq!(err.source_path(), Some(Path::new("a.pbf")));
        assert_eq!(err.blob_index(), Some(1));
        assert_eq!(err.byte_offset().map(|o| o.0), Some(2));
    }

    #[test]
    fn clone_shares_the_kind() {
        let err = invalid_data("x").context("c");
        let copy = err.clone();
        assert!(Arc::ptr_eq(&err.0.kind, &copy.0.kind));
        assert_eq!(err.report(), copy.report());
    }

    #[test]
    fn io_round_trip_is_exact_and_maps_kinds() {
        let cases = [
            (
                Error::from(io::Error::from(io::ErrorKind::StorageFull)),
                io::ErrorKind::StorageFull,
            ),
            (
                Error::platform_unsupported("x", io::Error::other("e")),
                io::ErrorKind::Unsupported,
            ),
            (
                new_output_error(OutputError::ExclusivePublishUnsupported {
                    path: PathBuf::from("a"),
                    source: io::Error::other("e"),
                }),
                io::ErrorKind::Unsupported,
            ),
            (invalid_data("d"), io::ErrorKind::InvalidData),
            (
                new_error(ErrorKind::InvalidArgument {
                    msg: Cow::Borrowed("a"),
                    source: None,
                }),
                io::ErrorKind::InvalidInput,
            ),
            (
                new_error(ErrorKind::Internal {
                    msg: Cow::Borrowed("i"),
                    source: None,
                }),
                io::ErrorKind::Other,
            ),
            (Error::external(ForeignRoot), io::ErrorKind::Other),
            (new_cancelled(), io::ErrorKind::Other),
            (
                new_missing_header(Path::new("a.pbf")),
                io::ErrorKind::InvalidData,
            ),
            (new_wire_error("w"), io::ErrorKind::InvalidData),
            (new_blob_error(BlobError::Empty), io::ErrorKind::InvalidData),
            (
                new_stringtable_utf8(
                    String::from_utf8(vec![0xff])
                        .expect_err("invalid")
                        .utf8_error(),
                    1,
                ),
                io::ErrorKind::InvalidData,
            ),
            (
                new_stringtable_index_out_of_bounds(1),
                io::ErrorKind::InvalidData,
            ),
            (
                new_unsupported_required_feature("X".to_owned()),
                io::ErrorKind::InvalidData,
            ),
        ];
        for (err, expected) in cases {
            let original = err.clone();
            let carrier = io::Error::from(err);
            assert_eq!(carrier.kind(), expected);
            assert_eq!(carrier.raw_os_error(), None);
            let back = Error::from(carrier);
            assert!(Arc::ptr_eq(&original.0.kind, &back.0.kind));
        }
    }
}

#[cfg(test)]
mod panic_message_tests {
    #[test]
    fn preserves_both_string_payloads_and_identifies_other_payloads() {
        assert_eq!(super::panic_message(&"borrowed panic"), "borrowed panic");
        assert_eq!(
            super::panic_message(&String::from("owned panic")),
            "owned panic"
        );
        assert_eq!(super::panic_message(&42_u32), "non-string panic payload");
    }
}
