//! A decode worker's block-parse scratch: the string-table and group-range
//! lists a block scan fills, reused across blocks and held to the retention
//! rule (`crate::retention`).
//!
//! The lists are private and lent only for one scoped operation, after which
//! each list grown past `MAX_RETAINED_SCRATCH_CAPACITY` is released, on an
//! unwinding exit too. A worker that keeps a `ParseScratch` therefore cannot
//! pin one outlier block's tables for the rest of its run: a legal 32 MiB
//! block of empty strings grows the table list to about 128 MiB (an entry is
//! eight list bytes per two wire bytes).
//!
//! Every block or selection built here owns copies of its tables, so it
//! leaves the scope freely; a borrowed `ValidatedBlock` cannot, and must be
//! used up inside [`ParseScratch::buffer`]'s callback.
//!
//! Callers that sample the lists' capacity for a counter before releasing
//! them keep raw lists and apply `retention::release_scratch` themselves at
//! the boundary their counter measures: the pipelined reader's thread-local
//! pair (`read/pipeline.rs`, `ScratchGrowth`) and apply-changes' worker
//! scratch. A caller that keeps reading the table after validating (geocode
//! pass 1.5) holds a `ParseScratch` and does both inside one
//! [`ParseScratch::lend`] scope. Tables a decoded block keeps reading after its scan (the OSC
//! merge-join cursor's `BlockState`) are per-block storage, not reused
//! scratch, and are not held here either.

use std::sync::Arc;

use crate::blob::DecompressPool;
use crate::block::PrimitiveBlock;
use crate::error::Result;

use super::block::{BlockBuffer, BlockScan, GroupProjection, NoProjection, SelectionBlock};

/// One worker's reusable string-table and group-range lists.
#[derive(Default)]
pub(crate) struct ParseScratch {
    strings: Vec<(u32, u32)>,
    groups: Vec<(u32, u32)>,
}

/// Applies the retention rule to both lists when the lending scope ends.
struct Lent<'s>(&'s mut ParseScratch);

impl Drop for Lent<'_> {
    fn drop(&mut self) {
        crate::retention::release_scratch(&mut self.0.strings);
        crate::retention::release_scratch(&mut self.0.groups);
    }
}

impl ParseScratch {
    /// Lend both lists to `f`, then release whichever grew past the line.
    /// For a caller that validates a block and then keeps reading its string
    /// table (geocode pass 1.5): the whole use sits inside one scope, and the
    /// lists are cleared when it ends.
    pub(crate) fn lend<R>(
        &mut self,
        f: impl FnOnce(&mut Vec<(u32, u32)>, &mut Vec<(u32, u32)>) -> R,
    ) -> R {
        let lent = Lent(self);
        let ParseScratch { strings, groups } = &mut *lent.0;
        f(strings, groups)
    }

    /// Run `f` on `bytes` as a [`BlockBuffer`] over these lists, refusing
    /// what contradicts `claim` once validated. Whatever `f` builds from the
    /// buffer must own its tables: the lists are released when it returns.
    pub(crate) fn buffer<R>(
        &mut self,
        bytes: Vec<u8>,
        pool: Option<&Arc<DecompressPool>>,
        claim: Option<crate::ElementKind>,
        f: impl FnOnce(BlockBuffer<'_>) -> R,
    ) -> R {
        self.lend(|strings, groups| f(BlockBuffer::new(bytes, pool, strings, groups, claim)))
    }

    /// `bytes` as a validated block ([`BlockBuffer::block`]). The sequential
    /// loops and worker pools that reuse scratch across blocks build theirs
    /// here.
    #[cfg_attr(feature = "hotpath", hotpath::measure)]
    #[expect(
        clippy::redundant_closure_for_method_calls,
        reason = "the method path `BlockBuffer::block` is not generic over the buffer's lifetime"
    )]
    pub(crate) fn block(
        &mut self,
        bytes: Vec<u8>,
        pool: Option<&Arc<DecompressPool>>,
        claim: Option<crate::ElementKind>,
    ) -> Result<PrimitiveBlock> {
        self.buffer(bytes, pool, claim, |buffer| buffer.block())
    }

    /// `bytes` framed for classification or a selective write
    /// ([`BlockBuffer::for_selection`]).
    #[expect(
        clippy::redundant_closure_for_method_calls,
        reason = "the method path `BlockBuffer::for_selection` is not generic over the buffer's lifetime"
    )]
    pub(crate) fn selection(
        &mut self,
        bytes: Vec<u8>,
        pool: Option<&Arc<DecompressPool>>,
        claim: Option<crate::ElementKind>,
    ) -> Result<SelectionBlock> {
        self.buffer(bytes, pool, claim, |buffer| buffer.for_selection())
    }

    /// Validate borrowed bytes where they lie, with `make`'s projection
    /// ([`validate_in_place`](super::block::validate_in_place)).
    pub(crate) fn validate_projected<P: GroupProjection>(
        &mut self,
        bytes: &[u8],
        claim: Option<crate::ElementKind>,
        make: impl FnOnce(&super::wire::BlockFields, &[(u32, u32)]) -> P,
    ) -> Result<(P, BlockScan)> {
        self.lend(|strings, groups| {
            super::block::validate_in_place(bytes, strings, groups, claim, make)
        })
    }

    /// Validate borrowed bytes where they lie, for the verdict and the scan.
    pub(crate) fn validate(
        &mut self,
        bytes: &[u8],
        claim: Option<crate::ElementKind>,
    ) -> Result<BlockScan> {
        self.validate_projected(bytes, claim, |_, _| NoProjection)
            .map(|(NoProjection, scan)| scan)
    }
}

#[cfg(test)]
mod tests {
    use super::ParseScratch;
    use crate::tunables::MAX_RETAINED_SCRATCH_CAPACITY;

    const PAIR: usize = size_of::<(u32, u32)>();

    #[test]
    fn a_scope_keeps_lists_at_the_line_and_releases_past_it() {
        let mut scratch = ParseScratch::default();
        scratch.lend(|strings, groups| {
            strings.reserve_exact(MAX_RETAINED_SCRATCH_CAPACITY / PAIR);
            groups.reserve_exact(MAX_RETAINED_SCRATCH_CAPACITY / PAIR + 1);
            strings.push((1, 2));
            groups.push((3, 4));
        });
        assert!(scratch.strings.is_empty());
        assert!(scratch.strings.capacity() * PAIR <= MAX_RETAINED_SCRATCH_CAPACITY);
        assert!(scratch.strings.capacity() > 0);
        assert_eq!(scratch.groups.capacity(), 0);
    }

    #[test]
    fn an_unwinding_scope_still_releases() {
        let mut scratch = ParseScratch::default();
        let unwound = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            scratch.lend(|strings, _| {
                strings.reserve_exact(MAX_RETAINED_SCRATCH_CAPACITY / PAIR + 1);
                panic!("outlier block");
            });
        }));
        // any-error-deliberate: the payload is the closure's own panic; only the unwind matters.
        assert!(unwound.is_err());
        assert_eq!(scratch.strings.capacity(), 0);
    }
}
