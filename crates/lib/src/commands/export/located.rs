//! Export with way locations resolved by the sparse join
//! (`commands::way_locations`), and the ordered GeoJSON sink for the checked,
//! uncompressed way blocks it hands over.

use std::path::Path;

use crate::block_builder::OwnedBlock;
use crate::commands::header_overrides::HeaderOverrides;
use crate::commands::input_front::{InputFront, require_sorted};
use crate::commands::way_locations::{
    JoinOptions, StoreChoice, StoreLimit, StoreRequest, Target, WaySink, choose_store,
    page_cache_budget_bytes, run_join, write_indexed,
};
use crate::output::{BindOutput, OutputWriter};
use crate::read::input::InputSource;
use crate::write::WriteOptions;
use crate::{ElementKind, Error, PrimitiveBlock, Result};

use super::{
    EXPORT_WORKER_CHUNK_CAP, EscapedStrings, ExportOptions, ExportStats, ExportTypes,
    FeatureConsumer, Formatted, format_for_worker,
};

/// Resolve way locations with sparse ALTW and export only ways to a staged
/// GeoJSON file. Requires a sorted header and indexdata on every data blob.
/// The output is published only after the join and export both succeed.
pub fn export_with_way_locations(
    input: &Path,
    output: impl BindOutput,
    opts: &ExportOptions,
    ignore_missing_nodes: bool,
    host: &crate::host::Host,
    scratch: crate::scratch::RunScratch,
) -> Result<ExportStats> {
    if opts.types != ExportTypes::WaysOnly {
        return Err(Error::invalid_argument(
            "resolving way locations requires ways-only export",
        ));
    }
    let host = &host.enter()?;
    let output = crate::output::bind_unissued(output, &host.invocation)?;
    let mut writer = output.writer()?;
    let mut sink = LocatedExport {
        consumer: FeatureConsumer::new(&mut writer, opts)?,
        refusal: None,
    };
    let missing_locations = locate(input, &mut sink, ignore_missing_nodes, host, &scratch)?;
    let stats = sink.finish(host)?;
    writer.finish()?;
    drop(scratch);
    output.publish()?;
    if missing_locations > 0 {
        crate::host::diag!(
            host.diagnostics,
            Summary,
            "export.missing_locations",
            "{missing_locations} missing locations filled with (0, 0)"
        );
    }
    Ok(stats)
}

/// Locate the input's ways and send them to `sink`, returning how many
/// references had no node. The run `add-locations-to-ways` would make of it
/// with an explicit sparse index, except that there is no other index to turn
/// to: the input must be sorted and indexed, and a store too large for the
/// page cache is refused before it is created.
fn locate(
    input: &Path,
    sink: &mut LocatedExport<'_>,
    ignore_missing_nodes: bool,
    host: &crate::host::Entered<'_>,
    scratch: &crate::scratch::RunScratch,
) -> Result<u64> {
    let join = JoinOptions {
        keep_untagged_nodes: false,
        inject_prepass: false,
        ignore_missing_nodes,
        write: WriteOptions::default(),
    };
    // One pin for every pass, as `altw::add_locations_to_ways_to` explains.
    let pin = InputSource::from(input).pin(host)?;
    let input = &pin;
    let mut front = InputFront::open(input, join.write.direct_reads, host)?;
    // The header's answer comes first, so an unsorted input is refused as
    // that before its first data blob is read.
    require_sorted(
        front.is_sorted()?,
        input.path(),
        "input PBF",
        "Resolving way locations during export needs sorted indexed input.",
    )?;
    let budget = if front.indexed()? {
        page_cache_budget_bytes(host.resources.memory_available())
    } else {
        None
    };
    let indexed = front.require_indexdata(
        join.write.force,
        "resolving way locations during export requires blob-level indexdata",
        host,
    )?;
    drop(front);
    let request = StoreRequest {
        direct_reads: join.write.direct_reads,
        indexed,
        inject_prepass: join.inject_prepass,
        budget,
        counts: None,
        limit: StoreLimit::EstimateAndExact,
    };
    let (nodes, shared) = match choose_store(input, &request, host)? {
        StoreChoice::Ready(nodes, shared) => (nodes, shared),
        StoreChoice::OverBudget(over) => {
            return Err(crate::error::new_error(
                crate::ErrorKind::SparseExportOverBudget {
                    store_bytes: over.store_bytes,
                    extra_anon_bytes: over.extra_anon_bytes,
                    budget_bytes: over.budget_bytes,
                },
            ));
        }
    };
    let stats = run_join(
        input,
        &join,
        shared.as_ref(),
        |sets| {
            write_indexed(
                input,
                Target::Export(sink),
                nodes,
                sets,
                &join,
                &HeaderOverrides::default(),
                host,
                scratch,
            )
        },
        host,
    )?;
    Ok(stats.missing_locations)
}

/// What the join's workers hand to the existing ordered consumer. Most
/// input blobs yield one output block, formatted on the worker. A cut
/// may yield several, so format those one at a time on the consumer
/// instead of accumulating several chunks under a single pool credit.
pub(in crate::commands) struct LocatedBlock(LocatedBody);

enum LocatedBody {
    One(Result<Formatted>),
    Split(Vec<OwnedBlock>),
}

fn decode(block: OwnedBlock) -> Result<PrimitiveBlock> {
    let decoded = PrimitiveBlock::from_vec(block.bytes)?;
    decoded.refuse_foreign_kind(Some(ElementKind::Way))?;
    Ok(decoded)
}

pub(in crate::commands) struct LocatedExport<'a> {
    consumer: FeatureConsumer<'a, &'a mut OutputWriter>,
    // If the join would refuse the input, the staged route never reaches
    // export. Keep the first export-side data refusal and continue the
    // join, including counting all missing references.
    refusal: Option<Error>,
}

impl<'a> WaySink for &mut LocatedExport<'a> {
    type Options = &'a ExportOptions;
    type Batch = LocatedBlock;

    fn options(&self) -> Self::Options {
        self.consumer.opts
    }

    fn prepare(mut blocks: Vec<OwnedBlock>, opts: &Self::Options) -> Self::Batch {
        if blocks.len() == 1
            && let Some(block) = blocks.pop()
        {
            return LocatedBlock(LocatedBody::One(
                decode(block).map(|block| format_for_worker(block, opts, EXPORT_WORKER_CHUNK_CAP)),
            ));
        }
        LocatedBlock(LocatedBody::Split(blocks))
    }

    fn consume(&mut self, block: LocatedBlock) -> Result<()> {
        if self.refusal.is_some() {
            return Ok(());
        }
        match block.0 {
            LocatedBody::One(Ok(formatted)) => self.refusal = self.consumer.consume(formatted)?,
            LocatedBody::One(Err(error)) => self.refusal = Some(error),
            LocatedBody::Split(blocks) => {
                for block in blocks {
                    self.refusal = match decode(block) {
                        Ok(block) => self
                            .consumer
                            .format_and_write(&block, &mut EscapedStrings::default())?,
                        Err(error) => Some(error),
                    };
                    if self.refusal.is_some() {
                        break;
                    }
                }
            }
        }
        Ok(())
    }
}

impl LocatedExport<'_> {
    fn finish(self, host: &crate::host::Entered<'_>) -> Result<ExportStats> {
        if let Some(error) = self.refusal {
            return Err(error);
        }
        self.consumer.finish(host)
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::export_with_way_locations;
    use crate::block_builder::{BlockBuilder, HeaderBuilder};
    use crate::commands::export::{ExportFormat, ExportOptions, ExportTypes};
    use crate::commands::way_locations::test_host::sparse_test_host;
    use crate::tunables::AUTO_ANON_HEADROOM_BYTES;
    use crate::writer::{Compression, PbfWriter};
    use std::sync::atomic::Ordering::Relaxed;

    #[test]
    fn located_export_refuses_over_budget_before_allocating_the_store() {
        let dir = crate::path_guard::tests::scratch();
        let input = dir.path().join("fixture.pbf");
        let mut writer = PbfWriter::to_path_sync(&input, Compression::None).unwrap();
        writer
            .write_header(&HeaderBuilder::new().sorted().build().unwrap())
            .unwrap();
        let mut builder = BlockBuilder::new();
        builder.add_node(1, 100, 200, [], None);
        writer
            .write_primitive_block_owned(builder.take_owned().unwrap().unwrap())
            .unwrap();
        builder.add_way(100, [("highway", "residential")], &[1, 2, 3, 4], None);
        writer
            .write_primitive_block_owned(builder.take_owned().unwrap().unwrap())
            .unwrap();
        writer.flush().unwrap();
        drop(writer);

        let opts = ExportOptions::new(
            ExportFormat::GeoJsonSeq,
            ExportTypes::WaysOnly,
            &[],
            None,
            None,
            false,
        )
        .unwrap();
        let destination = dir.path().join("export.json");
        // A one-byte budget fails the header estimate. A 24-byte budget
        // passes that estimate but fails once missing references are counted.
        for (budget, collects_refs) in [(1, false), (24, true)] {
            let (host, mode) = sparse_test_host(Some(AUTO_ANON_HEADROOM_BYTES + budget));
            let scratch = crate::scratch::RunScratch::create(dir.path(), &host).unwrap();
            let output = crate::output::Output::new(
                &destination,
                crate::output::Overwrite::Refuse,
                &host.diagnostics,
            )
            .unwrap();
            let error = export_with_way_locations(&input, output, &opts, true, &host, scratch)
                .err()
                .unwrap();
            assert!(
                matches!(
                    error.kind(),
                    crate::ErrorKind::SparseExportOverBudget { budget_bytes, .. }
                        if *budget_bytes == budget
                ),
                "{error}"
            );
            assert_eq!(mode.collected_refs.load(Relaxed), collects_refs);
            assert_eq!(mode.all_nodes.load(Relaxed), -1);
            assert!(!destination.exists());
        }
    }
}
