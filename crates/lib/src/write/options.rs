//! [`OutputBackend`], the choice of writer for a PBF, and [`WriteOptions`],
//! the bundle taken by operations that have no options of their own yet.

use crate::write::compression::Compression;

/// How a PBF is written to its file.
///
/// The variants are named after the `PbfWriter` constructors they select:
///
/// | Variant | Constructor | Feature |
/// |---|---|---|
/// | `Buffered` | `PbfWriter::to_path` | none |
/// | `Parallel` | `PbfWriter::to_path_parallel` | none |
/// | `Direct` | `PbfWriter::to_path_direct` | `linux-direct-io` |
/// | `Uring` | `PbfWriter::to_path_uring` | `linux-io-uring` |
///
/// There is no default backend. An operation takes an
/// `Option<OutputBackend>`: `None` leaves the choice to the operation, which
/// may make it after it has seen the input, and a backend that is named is the
/// one used, or the operation fails.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum OutputBackend {
    /// Single writer thread over a buffered file.
    Buffered,
    /// Pool of `pwrite` workers; lifts the single-thread write ceiling.
    Parallel,
    /// `O_DIRECT` writes (`linux-direct-io`).
    Direct,
    /// `io_uring` writes with registered buffers (`linux-io-uring`).
    Uring,
}

impl OutputBackend {
    /// Whether this build can construct the backend at all: `Direct` needs
    /// the `linux-direct-io` feature, `Uring` the `linux-io-uring` feature.
    /// A front end checks this at its argument boundary so a request for a
    /// backend the build lacks is refused before any input is opened.
    /// Direct reads are a choice of their own and need the feature that
    /// `Direct` needs.
    #[must_use]
    pub const fn is_compiled(self) -> bool {
        match self {
            Self::Buffered | Self::Parallel => true,
            Self::Direct => cfg!(feature = "linux-direct-io"),
            Self::Uring => cfg!(feature = "linux-io-uring"),
        }
    }

    /// Whether the backend accepts input byte ranges via `PbfWriter::write_raw_copy`.
    ///
    /// `Buffered`, `Parallel` and `Uring` accept ranges in every build.
    /// On Linux, `Buffered` and `Parallel` can try `copy_file_range` for
    /// non-direct inputs. `Uring` reads ranges into its registered buffers.
    /// `Direct` requires writes through its page-aligned buffering.
    #[must_use]
    pub const fn supports_copy_range(self) -> bool {
        matches!(self, Self::Buffered | Self::Parallel | Self::Uring)
    }
}

/// The settings of a PBF-writing operation that has no options struct of its
/// own yet.
///
/// It is not an example to follow, and goes when the last such operation has
/// one: `compression`, `backend`, `direct_reads` and `allow_unindexed` (here
/// `force`) are then fields of each operation's options, where that operation
/// gives them an effect.
#[derive(Clone, Copy, Debug, Default)]
pub struct WriteOptions {
    /// Compression of the blobs the command encodes. A blob a command copies
    /// whole keeps the compression it has.
    pub compression: Compression,
    /// Which writer to build. `None` leaves it to the operation.
    pub backend: Option<OutputBackend>,
    /// Open the input with `O_DIRECT` for the reads that have a direct path.
    /// Independent of [`backend`](WriteOptions::backend).
    pub direct_reads: bool,
    /// Proceed on input lacking blob-level indexdata, where the command
    /// would otherwise refuse.
    pub force: bool,
}
