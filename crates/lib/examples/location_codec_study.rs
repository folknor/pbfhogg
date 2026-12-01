//! Size-only study of candidate codecs for the coordinate store of
//! `check --locations` (`commands/check/locations/compressed.rs`).
//!
//! Reads the node records of a sorted PBF in ID order, which is the rank
//! order the store keys them by, and prices each candidate payload layout
//! over the same 32,768-rank chunks the store encodes. Nothing is stored:
//! every scheme only counts bits. The `min` scheme at 32 ranks is the
//! shipped layout and its total must reproduce what the check reports as
//! `checkloc_partition_store_bytes` (summed) for the same input with no
//! absent ranks; that is the instrument's own validation.
//!
//! Usage: location_codec_study PATH
//!        location_codec_study --lookup PATH
//!
//! `--lookup` prices access instead of size: it encodes every node in the
//! shipped layout and in `delta-pfor-bitmap` at 128 ranks (with and without
//! the checkpoint), checks that each decodes every rank exactly, then
//! replays the file's way references in file order, one task per way blob
//! over the rayon pool as the check's way workers do, and reports wall
//! nanoseconds per reference and wall times pool size per reference for
//! each layout and for an unencoded coordinate array. The input must fit
//! in memory several times over; use a country, not planet.
//!
//! Schemes, each per block of B ranks and per axis:
//! - `min`: offsets from the block minimum at the width of the largest one
//!   (the shipped layout at B = 32), padded to whole words per block,
//!   raw words when packing saves nothing.
//! - `delta`: the first coordinate in the descriptor, then zigzag
//!   differences from the previous rank at the width of the largest.
//! - `delta-pfor`: as `delta`, with a chosen width; larger values are
//!   exceptions storing their rank index and high bits.
//! - `min-pfor`: the same patching over `min` offsets.
//! - `delta-rice`: Rice codes of the zigzag differences with a chosen
//!   parameter, quotients above 16 escaping to 32 raw bits.
//! - `best-of-min-delta-pfor`: the smaller of `min` and `delta-pfor` per
//!   block.
//! - `delta-pfor-anchor32`: `delta-pfor` where every group of 32 ranks
//!   after the first starts from an absolute coordinate stored at the
//!   block's `min` width, bounding a lookup to 31 differences.
//! - `parent-pfor`: rank i > 0 stores its difference from rank
//!   i & (i - 1), so a lookup sums at most log2(B) differences;
//!   `-bitmap` lets exception positions take one bit per value where that
//!   is cheaper than a list; `parent-split-` patches odd and even ranks
//!   (adjacent and longer edges) as separate streams.
//! - `delta-pfor-bitmap`: `delta-pfor` with the same bitmap choice.
//! - `delta-pfor-bitmap-checkpoint`: that layout plus one absolute pair at
//!   rank 2B/3, so a lookup walks at most about B/3 differences, forward
//!   from rank 0 or either way from the checkpoint.
//!
//! `delta-pfor-anchor32` also takes the bitmap choice.
//!
//! Prints payload bits per key for every scheme and block size, and a total
//! that adds the stated descriptor size and the shipped store's exact
//! mismatch-word and directory charge, comparable with the shipped total.
//! Coordinates are taken as distinct valid nodes in increasing ID order;
//! duplicate joins, conflict and unusable escapes and absent ranks are not
//! modelled, which is exact for a sorted, duplicate-free input under a run
//! without `--agreement` or without absent IDs.

#![allow(
    clippy::cast_possible_truncation,
    clippy::cast_possible_wrap,
    clippy::cast_precision_loss,
    clippy::cast_sign_loss,
    clippy::too_many_lines,
    clippy::uninlined_format_args
)]

use std::sync::mpsc;

use pbfhogg::{BlobFilter, Element, ElementReader};
use rayon::prelude::*;

const CHUNK: usize = 1 << 15;
const BATCH: usize = 1 << 24;
const SIZES: [usize; 4] = [32, 64, 128, 256];
const SCHEMES: [&str; 12] = [
    "min",
    "delta",
    "delta-pfor",
    "min-pfor",
    "delta-rice",
    "best-of-min-delta-pfor",
    "delta-pfor-anchor32",
    "parent-pfor",
    "parent-pfor-bitmap",
    "parent-split-pfor-bitmap",
    "delta-pfor-bitmap",
    "delta-pfor-bitmap-checkpoint",
];
/// Descriptor bytes per block each scheme would need: bases (8), word
/// offset and widths as today (8) for `min` and `delta`; two more bytes per
/// axis for an exception count and width under patching; a bit offset
/// instead of a word offset leaves Rice at 16 as well.
/// Choosing per block needs a flag bit, carried in the patched descriptor.
/// Splitting the parent differences into odd and even ranks needs a second
/// width and exception width per axis.
const DESCRIPTOR: [u64; 12] = [16, 16, 20, 20, 16, 20, 20, 20, 20, 24, 20, 20];
const RICE_CAP: u64 = 16;

#[derive(Clone, Copy, Default)]
struct Totals {
    /// Payload bits, indexed by size then scheme.
    bits: [[u64; SCHEMES.len()]; SIZES.len()],
    blocks: [u64; SIZES.len()],
    /// The shipped store's exact bytes: blocks, payload words, mismatch
    /// words and the directory charge, per chunk.
    shipped_bytes: u64,
    keys: u64,
    raw_blocks: u64,
}

impl Totals {
    fn add(mut self, o: &Self) -> Self {
        for s in 0..SIZES.len() {
            for k in 0..SCHEMES.len() {
                self.bits[s][k] += o.bits[s][k];
            }
            self.blocks[s] += o.blocks[s];
        }
        self.shipped_bytes += o.shipped_bytes;
        self.keys += o.keys;
        self.raw_blocks += o.raw_blocks;
        self
    }
}

fn width(v: u64) -> u64 {
    u64::from(u64::BITS - v.leading_zeros())
}

fn zigzag(d: i64) -> u64 {
    ((d << 1) ^ (d >> 63)) as u64
}

/// Exception-patched cost of `values` with the best base width. Exception
/// positions take `index_bits` each, or with `bitmap` the cheaper of that
/// list and one bit per value.
fn pfor_with(values: &[u64], index_bits: u64, bitmap: bool) -> u64 {
    let mut hist = [0_u64; 65];
    for &v in values {
        hist[width(v) as usize] += 1;
    }
    let max = (0..=64).rev().find(|&w| hist[w] != 0).unwrap_or(0) as u64;
    let n = values.len() as u64;
    let mut above = 0;
    let mut best = n * max;
    for b in (0..max).rev() {
        above += hist[b as usize + 1];
        let positions = if bitmap {
            (above * index_bits).min(n)
        } else {
            above * index_bits
        };
        let cost = n * b + positions + above * (max - b);
        best = best.min(cost);
    }
    best
}

fn pfor(values: &[u64], index_bits: u64) -> u64 {
    pfor_with(values, index_bits, false)
}

fn rice_k(values: &[u64], k: u32) -> u64 {
    values
        .iter()
        .map(|&v| {
            let q = v >> k;
            if q < RICE_CAP {
                q + 1 + u64::from(k)
            } else {
                RICE_CAP + 32
            }
        })
        .sum()
}

fn rice(values: &[u64]) -> u64 {
    if values.is_empty() {
        return 0;
    }
    let mean = values.iter().sum::<u64>() / values.len() as u64;
    let k0 = width(mean).saturating_sub(1) as u32;
    (k0.saturating_sub(2)..=(k0 + 2).min(40))
        .map(|k| rice_k(values, k))
        .min()
        .unwrap_or(0)
}

const fn checkpoint_rank(size: usize) -> usize {
    2 * size / 3
}

fn words(bits: u64) -> u64 {
    bits.div_ceil(64) * 64
}

fn block(coords: &[(i32, i32)], size: usize, out: &mut [u64; SCHEMES.len()]) -> bool {
    let n = coords.len() as u64;
    let index_bits = width(size as u64 - 1);
    let (mut lat_min, mut lon_min) = (i32::MAX, i32::MAX);
    let (mut lat_max, mut lon_max) = (i32::MIN, i32::MIN);
    for &(lat, lon) in coords {
        lat_min = lat_min.min(lat);
        lon_min = lon_min.min(lon);
        lat_max = lat_max.max(lat);
        lon_max = lon_max.max(lon);
    }
    let raw = n * 64;
    let min_w =
        width(u64::from(lat_max.abs_diff(lat_min))) + width(u64::from(lon_max.abs_diff(lon_min)));
    let packed = words(n * min_w);
    let is_raw = packed >= raw;
    out[0] += if is_raw { raw } else { packed };

    let mut dl = Vec::with_capacity(coords.len());
    let mut dn = Vec::with_capacity(coords.len());
    for w in coords.windows(2) {
        dl.push(zigzag(i64::from(w[1].0) - i64::from(w[0].0)));
        dn.push(zigzag(i64::from(w[1].1) - i64::from(w[0].1)));
    }
    let dw =
        width(dl.iter().copied().max().unwrap_or(0)) + width(dn.iter().copied().max().unwrap_or(0));
    out[1] += words((n - 1) * dw).min(raw);
    out[2] += words(pfor(&dl, index_bits) + pfor(&dn, index_bits)).min(raw);
    let ml: Vec<u64> = coords
        .iter()
        .map(|c| u64::from(c.0.abs_diff(lat_min)))
        .collect();
    let mn: Vec<u64> = coords
        .iter()
        .map(|c| u64::from(c.1.abs_diff(lon_min)))
        .collect();
    out[3] += words(pfor(&ml, index_bits) + pfor(&mn, index_bits)).min(raw);
    out[4] += words(rice(&dl) + rice(&dn)).min(raw);
    let delta_pfor = words(pfor(&dl, index_bits) + pfor(&dn, index_bits)).min(raw);
    out[5] += delta_pfor.min(if is_raw { raw } else { packed });
    // Anchors every 32 ranks, the first included: each group of 32 starts
    // from an absolute coordinate stored as an offset from the block
    // minima (the descriptor's bases), so a lookup sums at most 31
    // differences.
    let mut al = Vec::with_capacity(coords.len());
    let mut an = Vec::with_capacity(coords.len());
    for i in 0..dl.len() {
        if (i + 1) % 32 != 0 {
            al.push(dl[i]);
            an.push(dn[i]);
        }
    }
    let anchors = coords.len().div_ceil(32) as u64;
    out[6] += words(
        pfor_with(&al, index_bits, true) + pfor_with(&an, index_bits, true) + anchors * min_w,
    )
    .min(raw);

    // Binary parents: rank 0 is the descriptor's base, rank i > 0 is a
    // difference from rank i & (i - 1), so a lookup sums at most
    // log2(size) differences (popcount of i).
    let mut fl = Vec::with_capacity(coords.len());
    let mut fn_ = Vec::with_capacity(coords.len());
    let (mut odd_l, mut odd_n, mut even_l, mut even_n) =
        (Vec::new(), Vec::new(), Vec::new(), Vec::new());
    for i in 1..coords.len() {
        let p = i & (i - 1);
        let l = zigzag(i64::from(coords[i].0) - i64::from(coords[p].0));
        let o = zigzag(i64::from(coords[i].1) - i64::from(coords[p].1));
        fl.push(l);
        fn_.push(o);
        if i % 2 == 1 {
            odd_l.push(l);
            odd_n.push(o);
        } else {
            even_l.push(l);
            even_n.push(o);
        }
    }
    out[7] += words(pfor(&fl, index_bits) + pfor(&fn_, index_bits)).min(raw);
    out[8] += words(pfor_with(&fl, index_bits, true) + pfor_with(&fn_, index_bits, true)).min(raw);
    out[9] += words(
        pfor_with(&odd_l, index_bits, true)
            + pfor_with(&odd_n, index_bits, true)
            + pfor_with(&even_l, index_bits, true)
            + pfor_with(&even_n, index_bits, true),
    )
    .min(raw);
    let delta_bitmap = pfor_with(&dl, index_bits, true) + pfor_with(&dn, index_bits, true);
    out[10] += words(delta_bitmap).min(raw);
    // One absolute pair (64 bits) at rank 2 * size / 3 of a block that
    // reaches it; a lookup walks forward from rank 0 or either way from
    // the checkpoint, at most a third of the block.
    let checkpoint = if coords.len() > checkpoint_rank(size) {
        64
    } else {
        0
    };
    out[11] += words(delta_bitmap + checkpoint).min(raw);
    is_raw
}

fn chunk(coords: &[(i32, i32)]) -> Totals {
    let mut t = Totals {
        keys: coords.len() as u64,
        ..Totals::default()
    };
    for (s, &size) in SIZES.iter().enumerate() {
        for b in coords.chunks(size) {
            let raw = block(b, size, &mut t.bits[s]);
            if size == 32 {
                t.raw_blocks += u64::from(raw);
            }
            t.blocks[s] += 1;
        }
    }
    // The shipped chunk: 16-byte blocks, payload words, one mismatch bit
    // per rank in words, two directory entries of the 104-byte Chunk.
    let blocks = coords.len().div_ceil(32) as u64;
    t.shipped_bytes =
        blocks * 16 + t.bits[0][0] / 8 + coords.len().div_ceil(64) as u64 * 8 + 2 * 104;
    t
}

fn evaluate(batch: &[(i32, i32)]) -> Totals {
    batch
        .par_chunks(CHUNK)
        .map(chunk)
        .reduce(Totals::default, |a, b| a.add(&b))
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let args: Vec<String> = std::env::args().collect();
    if args.len() == 3 && args[1] == "--lookup" {
        return lookup::run(&args[2]);
    }
    if args.len() != 2 {
        eprintln!("Usage: location_codec_study [--lookup] PATH");
        std::process::exit(2);
    }
    let reader = ElementReader::open(&args[1], false)?.with_blob_filter(BlobFilter::only_nodes());
    let (tx, rx) = mpsc::sync_channel::<Vec<(i32, i32)>>(2);
    let evaluator = std::thread::spawn(move || {
        let mut total = Totals::default();
        for batch in rx {
            total = total.add(&evaluate(&batch));
        }
        total
    });
    let mut batch = Vec::with_capacity(BATCH);
    let mut last = i64::MIN;
    let mut out_of_order = 0_u64;
    for block in reader.into_blocks_pipelined()? {
        let block = block?;
        for element in block.elements_skip_metadata() {
            let (id, lat, lon) = match element {
                Element::DenseNode(n) => (n.id(), n.decimicro_lat()?, n.decimicro_lon()?),
                Element::Node(n) => (n.id(), n.decimicro_lat()?, n.decimicro_lon()?),
                _ => continue,
            };
            if id <= last {
                out_of_order += 1;
                continue;
            }
            last = id;
            batch.push((lat, lon));
            if batch.len() == BATCH {
                tx.send(std::mem::replace(&mut batch, Vec::with_capacity(BATCH)))?;
            }
        }
    }
    tx.send(batch)?;
    drop(tx);
    let t = evaluator.join().map_err(|_| "evaluator panicked")?;

    let keys = t.keys as f64;
    println!("keys={}", t.keys);
    println!("skipped_not_increasing={}", out_of_order);
    println!("shipped_store_bytes={}", t.shipped_bytes);
    println!(
        "shipped_bits_per_key={:.3}",
        t.shipped_bytes as f64 * 8.0 / keys
    );
    println!("shipped_raw_blocks={}", t.raw_blocks);
    // Mismatch words and the directory charge, exactly as the shipped
    // store counts them; every scheme keeps both.
    let fixed = (t.shipped_bytes * 8 - t.bits[0][0] - t.blocks[0] * 16 * 8) as f64 / keys;
    println!("mismatch_and_directory_bits_per_key={:.4}", fixed);
    for (s, &size) in SIZES.iter().enumerate() {
        for (k, &name) in SCHEMES.iter().enumerate() {
            let payload = t.bits[s][k] as f64 / keys;
            let descriptor = (t.blocks[s] * DESCRIPTOR[k] * 8) as f64 / keys;
            println!(
                "scheme={} block={} payload_bits_per_key={:.3} descriptor_bits_per_key={:.3} total_bits_per_key={:.3}",
                name,
                size,
                payload,
                descriptor,
                payload + descriptor + fixed
            );
        }
    }
    Ok(())
}

mod lookup {
    use std::time::Instant;

    use pbfhogg::{BlobFilter, Element, ElementReader};
    use rayon::prelude::*;

    use super::{width, zigzag};

    type Error = Box<dyn std::error::Error>;

    fn read_bits(data: &[u64], bit: usize, w: u32) -> u64 {
        if w == 0 {
            return 0;
        }
        let word = bit / 64;
        let shift = (bit % 64) as u32;
        let mut v = data[word] >> shift;
        if shift + w > 64 {
            v |= data[word + 1] << (64 - shift);
        }
        v & (u64::MAX >> (64 - w))
    }

    fn push_bits(data: &mut Vec<u64>, bit: &mut usize, v: u64, w: u32) {
        if w == 0 {
            return;
        }
        while data.len() * 64 < *bit + w as usize + 64 {
            data.push(0);
        }
        let word = *bit / 64;
        let shift = (*bit % 64) as u32;
        data[word] |= v << shift;
        if shift + w > 64 {
            data[word + 1] |= v >> (64 - shift);
        }
        *bit += w as usize;
    }

    fn unzig(v: u64) -> i64 {
        ((v >> 1) as i64) ^ -((v & 1) as i64)
    }

    /// The shipped layout: 32 ranks, offsets from the block minima.
    struct MinBlock {
        base_lat: i32,
        base_lon: i32,
        bit: u64,
        lat_bits: u8,
        width: u8,
    }

    struct MinStore {
        blocks: Vec<MinBlock>,
        data: Vec<u64>,
    }

    impl MinStore {
        fn build(coords: &[(i32, i32)]) -> Self {
            let mut blocks = Vec::with_capacity(coords.len() / 32 + 1);
            let mut data = Vec::new();
            let mut bit = 0_usize;
            for b in coords.chunks(32) {
                let lat_min = b.iter().map(|c| c.0).min().unwrap_or(0);
                let lon_min = b.iter().map(|c| c.1).min().unwrap_or(0);
                let lat_max = b.iter().map(|c| c.0).max().unwrap_or(0);
                let lon_max = b.iter().map(|c| c.1).max().unwrap_or(0);
                let lat_bits = width(u64::from(lat_max.abs_diff(lat_min))) as u32;
                let w = lat_bits + width(u64::from(lon_max.abs_diff(lon_min))) as u32;
                bit = bit.div_ceil(64) * 64;
                blocks.push(MinBlock {
                    base_lat: lat_min,
                    base_lon: lon_min,
                    bit: bit as u64,
                    lat_bits: lat_bits as u8,
                    width: w as u8,
                });
                for c in b {
                    let v = u64::from(c.0.abs_diff(lat_min))
                        | (u64::from(c.1.abs_diff(lon_min)) << lat_bits);
                    push_bits(&mut data, &mut bit, v, w);
                }
            }
            data.push(0);
            Self { blocks, data }
        }

        #[inline]
        fn get(&self, i: usize) -> (i32, i32) {
            let b = &self.blocks[i / 32];
            let w = u32::from(b.width);
            let v = read_bits(&self.data, b.bit as usize + (i % 32) * w as usize, w);
            let lat = (v & ((1_u64 << b.lat_bits) - 1)) as u32;
            let lon = (v >> b.lat_bits) as u32;
            (
                b.base_lat.wrapping_add_unsigned(lat),
                b.base_lon.wrapping_add_unsigned(lon),
            )
        }
    }

    const DB: usize = 128;

    /// Rank of the checkpoint within a full block, `checkpoint_rank(DB)`.
    const CP: usize = 85;
    const _: () = assert!(CP == super::checkpoint_rank(DB));

    /// `delta-pfor-bitmap` at 128 ranks: rank 0 in the descriptor, then
    /// per axis the low bits of each zigzag difference from the previous
    /// rank, with the high bits of exceptions in a side array located by
    /// popcount of the axis bitmap. `checkpoint` holds rank `CP` of a full
    /// block for the checkpoint variant.
    struct DeltaBlock {
        base: (i32, i32),
        checkpoint: (i32, i32),
        bit: u64,
        exc: u32,
        low: [u8; 2],
        map: [u128; 2],
    }

    struct DeltaStore {
        blocks: Vec<DeltaBlock>,
        data: Vec<u64>,
        highs: Vec<u64>,
        len_last: usize,
    }

    fn choose(values: &[u64]) -> u32 {
        let n = values.len() as u64;
        let mut hist = [0_u64; 65];
        for &v in values {
            hist[width(v) as usize] += 1;
        }
        let max = (0..=64).rev().find(|&w| hist[w] != 0).unwrap_or(0) as u64;
        let (mut best, mut best_b, mut above) = (n * max, max, 0);
        for b in (0..max).rev() {
            above += hist[b as usize + 1];
            let cost = n * b + (above * 7).min(n) + above * (max - b);
            if cost < best {
                best = cost;
                best_b = b;
            }
        }
        best_b as u32
    }

    impl DeltaStore {
        fn build(coords: &[(i32, i32)]) -> Self {
            let mut blocks = Vec::with_capacity(coords.len() / DB + 1);
            let mut data = Vec::new();
            let mut highs = Vec::new();
            let mut bit = 0_usize;
            for b in coords.chunks(DB) {
                let mut block = DeltaBlock {
                    base: b[0],
                    checkpoint: b.get(CP).copied().unwrap_or(b[0]),
                    bit: 0,
                    exc: highs.len() as u32,
                    low: [0; 2],
                    map: [0; 2],
                };
                bit = bit.div_ceil(64) * 64;
                block.bit = bit as u64;
                for axis in 0..2 {
                    let get = |c: &(i32, i32)| i64::from(if axis == 0 { c.0 } else { c.1 });
                    let d: Vec<u64> = b
                        .windows(2)
                        .map(|w| zigzag(get(&w[1]) - get(&w[0])))
                        .collect();
                    let low = choose(&d);
                    block.low[axis] = low as u8;
                    for (j, &v) in d.iter().enumerate() {
                        let mask = if low == 64 {
                            u64::MAX
                        } else {
                            (1_u64 << low) - 1
                        };
                        push_bits(&mut data, &mut bit, v & mask, low);
                        if low < 64 && v >> low != 0 {
                            block.map[axis] |= 1_u128 << j;
                            highs.push(v >> low);
                        }
                    }
                }
                blocks.push(block);
            }
            data.push(0);
            let len_last = coords.len() - (blocks.len() - 1) * DB;
            Self {
                blocks,
                data,
                highs,
                len_last,
            }
        }

        /// Sum of differences `lo..hi` on one axis whose low stream starts
        /// at `bit` and whose exception highs start at `exc`. Lows are
        /// summed in one pass; an exception adds its high part with the
        /// sign its low bit carries, in a second pass over set map bits.
        #[inline]
        fn sum(&self, bit: usize, exc: usize, low: u32, map: u128, lo: usize, hi: usize) -> i64 {
            let mut sum = 0_i64;
            let mut at = bit + lo * low as usize;
            for _ in lo..hi {
                sum += unzig(read_bits(&self.data, at, low));
                at += low as usize;
            }
            let range = if hi == 128 {
                u128::MAX
            } else {
                (1_u128 << hi) - 1
            } & !((1_u128 << lo) - 1);
            let mut set = map & range;
            if set != 0 {
                let mut k = exc + (map & ((1_u128 << lo) - 1)).count_ones() as usize;
                while set != 0 {
                    let j = set.trailing_zeros() as usize;
                    let high = self.highs[k];
                    if low == 0 {
                        sum += unzig(high);
                    } else {
                        let lp = read_bits(&self.data, bit + j * low as usize, low);
                        let part = (high << (low - 1)) as i64;
                        sum += if lp & 1 == 0 { part } else { -part };
                    }
                    k += 1;
                    set &= set - 1;
                }
            }
            sum
        }

        #[inline]
        fn get(&self, i: usize, checkpoint: bool) -> (i32, i32) {
            let block = i / DB;
            let b = &self.blocks[block];
            let n = i % DB;
            let len = self.block_len(block);
            // Walk forward from rank 0, backward from the checkpoint, or
            // forward from it, whichever is shortest.
            let (start, lo, hi, sign) = if !checkpoint || len <= CP || n <= CP / 2 {
                (b.base, 0, n, 1)
            } else if n < CP {
                (b.checkpoint, n, CP, -1)
            } else {
                (b.checkpoint, CP, n, 1)
            };
            let mut out = [i64::from(start.0), i64::from(start.1)];
            let mut bit = b.bit as usize;
            let mut exc = b.exc as usize;
            for (axis, value) in out.iter_mut().enumerate() {
                let low = u32::from(b.low[axis]);
                let map = b.map[axis];
                *value += sign * self.sum(bit, exc, low, map, lo, hi);
                // The lon stream follows the block's lat differences.
                bit += (len - 1) * low as usize;
                exc += map.count_ones() as usize;
            }
            (out[0] as i32, out[1] as i32)
        }

        fn block_len(&self, block: usize) -> usize {
            if block + 1 < self.blocks.len() {
                DB
            } else {
                self.len_last
            }
        }
    }

    pub(super) fn run(path: &str) -> Result<(), Error> {
        let mut ids = Vec::new();
        let mut coords = Vec::new();
        let reader = ElementReader::open(path, false)?.with_blob_filter(BlobFilter::only_nodes());
        for block in reader.into_blocks_pipelined()? {
            let block = block?;
            for element in block.elements_skip_metadata() {
                let (id, lat, lon) = match element {
                    Element::DenseNode(n) => (n.id(), n.decimicro_lat()?, n.decimicro_lon()?),
                    Element::Node(n) => (n.id(), n.decimicro_lat()?, n.decimicro_lon()?),
                    _ => continue,
                };
                if ids.last().is_some_and(|&last| id <= last) {
                    return Err("node IDs are not strictly increasing".into());
                }
                ids.push(id);
                coords.push((lat, lon));
            }
        }
        let mut blobs: Vec<Vec<i64>> = Vec::new();
        let reader = ElementReader::open(path, false)?.with_blob_filter(BlobFilter::only_ways());
        for block in reader.into_blocks_pipelined()? {
            let block = block?;
            let mut refs = Vec::new();
            for element in block.elements_skip_metadata() {
                if let Element::Way(w) = element {
                    refs.extend(w.refs());
                }
            }
            blobs.push(refs);
        }
        if ids.is_empty() {
            return Err("the input has no node records".into());
        }
        if u32::try_from(ids.len()).is_err() {
            return Err("more ranks than u32 holds; use a smaller input".into());
        }
        let all_refs: usize = blobs.iter().map(Vec::len).sum();
        let ranks: Vec<Vec<u32>> = blobs
            .into_par_iter()
            .map(|refs| {
                refs.iter()
                    .filter_map(|id| ids.binary_search(id).ok().map(|r| r as u32))
                    .collect()
            })
            .collect();
        drop(ids);
        let refs: usize = ranks.iter().map(Vec::len).sum();
        if refs == 0 {
            return Err("no way reference has a node record; nothing to time".into());
        }

        let min = MinStore::build(&coords);
        let delta = DeltaStore::build(&coords);
        let bad = (0..coords.len())
            .into_par_iter()
            .filter(|&i| {
                min.get(i) != coords[i]
                    || delta.get(i, false) != coords[i]
                    || delta.get(i, true) != coords[i]
            })
            .count();
        if bad != 0 {
            return Err(format!("{bad} ranks decode wrong").into());
        }
        println!(
            "keys={} refs_timed={} refs_without_node={} blobs={}",
            coords.len(),
            refs,
            all_refs - refs,
            ranks.len()
        );
        // The timed arrays as allocated, not the packed sizes the size mode
        // prices: descriptors are padded structs, delta highs are
        // unpacked u64 and its bitmaps are always present.
        println!(
            "timed_bytes min32={} delta128={}",
            min.blocks.len() * size_of::<MinBlock>() + min.data.len() * 8,
            delta.blocks.len() * size_of::<DeltaBlock>()
                + delta.data.len() * 8
                + delta.highs.len() * 8
        );

        let threads = rayon::current_num_threads() as f64;
        let time = |name: &str, f: &(dyn Fn(usize) -> (i32, i32) + Sync)| {
            let start = Instant::now();
            let sum: i64 = ranks
                .par_iter()
                .map(|blob| {
                    blob.iter()
                        .map(|&r| {
                            let (lat, lon) = f(r as usize);
                            i64::from(lat) + i64::from(lon)
                        })
                        .sum::<i64>()
                })
                .sum();
            let ns = start.elapsed().as_nanos() as f64;
            // Wall time times the pool size: a throughput figure, not a
            // measured per-thread busy time.
            println!(
                "layout={} wall_ms={:.1} wall_ns_per_ref={:.3} pool_ns_per_ref={:.2} checksum={}",
                name,
                ns / 1e6,
                ns / refs as f64,
                ns * threads / refs as f64,
                sum
            );
        };
        for _ in 0..3 {
            time("plain", &|i| coords[i]);
            time("min32", &|i| min.get(i));
            time("delta-pfor-bitmap128", &|i| delta.get(i, false));
            time("delta-pfor-bitmap128-checkpoint", &|i| delta.get(i, true));
        }
        Ok(())
    }
}
