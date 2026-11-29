//! The ordered GeoJSON sink for checked, uncompressed sparse ALTW way blocks.

use std::path::Path;

use crate::block_builder::OwnedBlock;
use crate::commands::altw::WaySink;
use crate::output::{BindOutput, OutputWriter};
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
    let missing_locations = crate::commands::altw::locate_for_export(
        input,
        &mut sink,
        ignore_missing_nodes,
        host,
        &scratch,
    )?;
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

/// What the ALTW workers hand to the existing ordered consumer. Most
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
    // If ALTW would refuse the input, the staged route never reaches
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
