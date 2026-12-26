//! `merge`: the merge-workload bench's instrument. It runs the
//! apply-changes merge of a base PBF and an OSC into an output and prints
//! its timing on stdout and statistics on stderr. The timer stops where publication begins;
//! the measured process wall still includes publication and shutdown. The
//! merge runs as `apply-changes --force` would, so an unindexed base is
//! accepted, with automatic parallelism, no locations on ways and the
//! header's replication fields left to the command's policy.

use pbfhogg::host::Host;
use pbfhogg::{Compression, OutputBackend};
use std::path::Path;
use std::sync::{Arc, OnceLock};
use std::time::Instant;

/// How a merge writes: with the default backend (the parallel writer, over the
/// page cache) or with io_uring.
#[derive(Clone, Copy, Debug, PartialEq, Eq, clap::ValueEnum)]
pub(crate) enum IoMode {
    Buffered,
    Uring,
}

/// Where a merge writes, and how.
pub(crate) struct Target<'a> {
    pub(crate) output: &'a Path,
    pub(crate) overwrite: bool,
    pub(crate) staging_dir: Option<&'a Path>,
    pub(crate) compression: Compression,
    pub(crate) io_mode: IoMode,
}

pub(crate) fn merge(
    base: &Path,
    changes: &Path,
    target: &Target<'_>,
    host: &Host,
) -> Result<(), crate::Failure> {
    let backend = match target.io_mode {
        IoMode::Buffered => None,
        IoMode::Uring => Some(OutputBackend::Uring),
    };
    let output = pbfhogg::Output::with_staging(
        target.output,
        if target.overwrite {
            pbfhogg::Overwrite::Replace
        } else {
            pbfhogg::Overwrite::Refuse
        },
        pbfhogg::Staging::dir(target.staging_dir),
        &host.diagnostics,
    )?;

    // The library publishes the output (fsync, rename, directory sync)
    // inside `apply_changes`, which is not the measured work, so the output stops
    // the clock itself when publication begins.
    let start = Instant::now();
    let work_elapsed = Arc::new(OnceLock::new());
    let output = {
        let work_elapsed = Arc::clone(&work_elapsed);
        output.before_publish(move || {
            work_elapsed.set(start.elapsed()).ok();
        })
    };
    let opts = pbfhogg::changes::ApplyChangesOptions {
        compression: target.compression,
        backend,
        allow_unindexed: true,
        ..pbfhogg::changes::ApplyChangesOptions::default()
    };
    let stats = pbfhogg::changes::apply_changes(base, changes, output, &opts, host)?;
    let Some(elapsed) = work_elapsed.get() else {
        return Err(crate::Failure::Message(
            "merge: the output was published without stopping the timer".to_owned(),
        ));
    };

    #[allow(clippy::cast_precision_loss, reason = "a size in megabytes")]
    let output_mb = std::fs::metadata(target.output)
        .map(|m| m.len() as f64 / 1_000_000.0)
        .unwrap_or(0.0);

    println!("elapsed_ms={}", elapsed.as_millis());
    eprintln!("base_nodes={}", stats.base_nodes);
    eprintln!("base_ways={}", stats.base_ways);
    eprintln!("base_relations={}", stats.base_relations);
    eprintln!("nodes_copied_claimed={}", stats.nodes_copied_claimed);
    eprintln!("ways_copied_claimed={}", stats.ways_copied_claimed);
    eprintln!(
        "relations_copied_claimed={}",
        stats.relations_copied_claimed
    );
    eprintln!("diff_nodes={}", stats.diff_nodes);
    eprintln!("diff_ways={}", stats.diff_ways);
    eprintln!("diff_relations={}", stats.diff_relations);
    eprintln!("blobs_passthrough={}", stats.blobs_passthrough);
    eprintln!("blobs_rewritten={}", stats.blobs_rewritten);
    eprintln!("bytes_passthrough={}", stats.bytes_passthrough);
    eprintln!("bytes_rewritten={}", stats.bytes_rewritten);
    eprintln!("frames_created={}", stats.frames_created);
    eprintln!("bytes_created={}", stats.bytes_created);
    eprintln!("diff_heap_bytes={}", stats.diff_heap_bytes);
    eprintln!("output_mb={output_mb:.2}");
    // Peak RSS is a best-effort diagnostic; omit the field when the probe
    // cannot provide a reading instead of printing a fabricated zero.
    if let Some(peak_kb) = pbfhogg::process::read_peak_rss_kb() {
        eprintln!("peak_rss_kb={peak_kb}");
    }
    Ok(())
}
