//! Scratch file names for the external ALTW slot and payload streams.

use crate::scratch::{RunScratch, ScratchPath};

use super::Result;

/// Slot bucket `index`.
pub(crate) fn slot_bucket_path(scratch: &RunScratch, index: usize) -> Result<ScratchPath> {
    scratch.file(&format!("slot-{index:03}"))
}

/// Stage 3 worker `index`'s payload file.
pub(crate) fn payload_path(scratch: &RunScratch, index: usize) -> Result<ScratchPath> {
    scratch.file(&format!("payloads-W{index}"))
}
