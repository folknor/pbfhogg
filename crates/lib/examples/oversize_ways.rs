//! Generate a sorted, indexed PBF whose way blocks grow past the 32 MiB blob
//! limit when `add-locations-to-ways` embeds their coordinates, so every way
//! blob reaches the oversize cut in `commands/split.rs`. No real dataset does.
//!
//! Two nodes sit at opposite corners of the world and every way alternates
//! between them, so each ref costs about one byte in the input and about ten
//! more once its location is embedded. Each way carries one unique tag value
//! of the given length, so a block's string table is large and a first cut
//! repeats it in every piece. Tune `refs` to place the rebuilt way payload
//! just above or just below the limit.
//!
//! Usage: `oversize_ways OUTPUT BLOBS WAYS_PER_BLOB REFS TAG_LEN`

use pbfhogg::block_builder::{self, BlockBuilder};
use pbfhogg::writer::{Compression, PbfWriter};
use std::path::PathBuf;

fn arg<T: std::str::FromStr>(args: &[String], i: usize, name: &str) -> Result<T, String> {
    args.get(i)
        .ok_or_else(|| format!("missing {name}"))?
        .parse()
        .map_err(|_| format!("bad {name}"))
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let args: Vec<String> = std::env::args().collect();
    let path: PathBuf = arg(&args, 1, "OUTPUT")?;
    let blobs: i64 = arg(&args, 2, "BLOBS")?;
    let ways: i64 = arg(&args, 3, "WAYS_PER_BLOB")?;
    let refs: usize = arg(&args, 4, "REFS")?;
    let tag_len: usize = arg(&args, 5, "TAG_LEN")?;

    let mut writer = PbfWriter::to_path_sync(&path, Compression::default())?;
    let header = block_builder::HeaderBuilder::new()
        .bbox(-170.0, -80.0, 170.0, 80.0)
        .sorted()
        .build()?;
    writer.write_header(&header)?;

    let mut bb = BlockBuilder::new();
    let none = std::iter::empty::<(&str, &str)>();
    bb.add_node(1, -800_000_000, -1_700_000_000, none.clone(), None);
    bb.add_node(2, 800_000_000, 1_700_000_000, none, None);
    if let Some(bytes) = bb.take()? {
        writer.write_primitive_block(bytes)?;
    }

    let way_refs: Vec<i64> = (0..refs).map(|k| if k % 2 == 0 { 1 } else { 2 }).collect();
    let mut id = 100;
    for _ in 0..blobs {
        let mut bb = BlockBuilder::new();
        for _ in 0..ways {
            id += 1;
            let mut value = format!("{id:020}");
            while value.len() < tag_len {
                value.push('x');
            }
            bb.add_way(id, [("name", value.as_str())], &way_refs, None);
        }
        if let Some(bytes) = bb.take()? {
            writer.write_primitive_block(bytes)?;
        }
    }
    writer.flush()?;
    eprintln!("Generated {}", path.display());
    Ok(())
}
