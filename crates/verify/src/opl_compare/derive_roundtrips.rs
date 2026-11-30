use std::fs::{self, File};
use std::io::Read;
use std::path::{Path, PathBuf};

use super::{
    Merged, Operand, Policy, Scan, Stream, Walked, acquire_pins, key_run, log_merge, ordered_walk,
    publish_summary, release_decodings, with_decodings,
};
use crate::error::Error;
use crate::harness::Harness;
use crate::reference_cache::Summary;
use crate::tunables::{DECODING_BUDGET, OPL_EXPANSION, OPL_READ_BUFFER};

/// Derive compares these CONTENT decodings in this order: pbfhogg/new,
/// cross/new, osmium/new and pbfhogg/osmium. One exact read can prove all
/// four equal. Any other result needs the original pair judges, which own
/// the listings, cursor error precedence and first pair's order findings.
#[derive(Default)]
pub(crate) enum DeriveRoundtrips {
    #[default]
    Pairwise,
    Equal(Summary),
    Refused {
        pair: usize,
        error: Error,
        new: PathBuf,
    },
}

impl DeriveRoundtrips {
    pub(crate) fn prepare(
        harness: &mut Harness,
        operands: [Operand<'_>; 4],
    ) -> Result<Self, Error> {
        // Leave a large first pair to the ordinary walk from the start. Its
        // decodings could already exceed the budget and be evicted on release.
        let Ok(first_pair_bytes) = operands[..2].iter().try_fold(0_u64, |bytes, (path, _)| {
            fs::metadata(path).map(|meta| bytes.saturating_add(meta.len()))
        }) else {
            return Ok(Self::Pairwise);
        };
        if first_pair_bytes > DECODING_BUDGET / OPL_EXPANSION {
            return Ok(Self::Pairwise);
        }
        // A stored summary can save a decode, even on a one-hit pair.
        // Keep those decisions at their original pair boundaries.
        let runs = operands.map(|(path, _)| key_run(path, Policy::CONTENT));
        match harness.summary_keys(&runs, true) {
            Ok(Some(keys)) if keys.iter().any(|key| harness.summary(key).is_some()) => {
                return Ok(Self::default());
            }
            Err(error @ (Error::Interrupted | Error::Unsettled(_) | Error::Environment(_))) => {
                return Err(error);
            }
            Err(_) => return Ok(Self::default()),
            Ok(_) => {}
        }

        let mut slots = [None, None, None, None];
        let prepared = Self::acquire(harness, &operands, &mut slots);
        let held: Vec<_> = slots.into_iter().flatten().collect();
        release_decodings(harness, &held, prepared.map(|value| (value, false)))
    }

    fn acquire(
        harness: &mut Harness,
        operands: &[Operand<'_>; 4],
        slots: &mut [Option<PathBuf>; 4],
    ) -> Result<Self, Error> {
        let sides = operands.map(|side| (side, Policy::CONTENT));
        // Keep the ordinary first-pair launch group and the two singleton
        // launches. A later refusal can be reported in pair order using
        // only earlier, settled decodings. An interrupt or an unsettled
        // group still stops immediately.
        for (pair, range) in [0..2, 2..3, 3..4].into_iter().enumerate() {
            if let Err(error) =
                acquire_pins(harness, &sides[range.clone()], &mut slots[range], false)
            {
                match (&slots[1], &error) {
                    (Some(new), _)
                        if pair != 0
                            && !matches!(error, Error::Interrupted | Error::Unsettled(_)) =>
                    {
                        return Ok(Self::Refused {
                            pair,
                            error,
                            new: new.clone(),
                        });
                    }
                    _ => return Err(error),
                }
            }

            // Charge actual pinned sizes, counting aliases only once. Stop
            // acquiring when this batch outgrows the idle retention budget.
            let bytes = harness
                .run
                .decodings
                .entries
                .iter()
                .filter(|entry| slots.iter().flatten().any(|path| *path == entry.path))
                .fold(0_u64, |sum, entry| sum.saturating_add(entry.bytes));
            if bytes > DECODING_BUDGET {
                return Ok(Self::default());
            }
        }
        harness.run.revalidate()?;
        let [Some(a), Some(b), Some(c), Some(d)] = slots.each_ref() else {
            return Err(Error::tool("derive roundtrip decodings ended short"));
        };
        let equal = harness
            .timed("opl derive shared walk", || {
                equal_roundtrips([a, b, c, d].map(PathBuf::as_path))
            })
            .ok();
        harness.run.revalidate()?;
        harness.checkpoint()?;
        Ok(equal.map_or(Self::Pairwise, Self::Equal))
    }

    pub(crate) fn comparison(
        &mut self,
        harness: &mut Harness,
        pair: usize,
        sides: [Operand<'_>; 2],
        listing: &Path,
    ) -> Result<Option<Walked>, Error> {
        if matches!(self, Self::Refused { pair: index, .. } if pair == *index)
            && let Self::Refused { error, new, .. } = std::mem::take(self)
        {
            if let Some(entry) = harness
                .run
                .decodings
                .entries
                .iter_mut()
                .find(|entry| entry.path == new)
            {
                entry.kept = true;
                harness.msg(&format!("  decoding kept: {}", new.display()));
            }
            return Err(error);
        }
        let Self::Equal(summary) = self else {
            return Ok(None);
        };
        with_decodings(
            harness,
            &sides.map(|side| (side, Policy::CONTENT)),
            |harness, held| {
                File::create(listing)?;
                let counts = summary.counts;
                for path in held {
                    harness.run.decodings.publish(
                        path,
                        Scan {
                            ordered: true,
                            counts,
                        },
                    );
                    publish_summary(harness, path, summary)?;
                }
                let merged = Merged {
                    first: counts,
                    second: counts,
                    same: counts.iter().sum(),
                    ..Merged::default()
                };
                log_merge(harness, listing, &merged);
                Ok((Some(ordered_walk(merged)), false))
            },
        )
    }
}

/// Read matching blocks through one OPL cursor. Exact equality makes its
/// key order, counts and digest true for all four streams. A shorter or
/// longer peer, different bytes or any cursor error goes to the pair loop.
fn equal_roundtrips([first, a, b, c]: [&Path; 4]) -> Result<Summary, Error> {
    let mut stream = Stream::from_reader(
        EqualReads {
            first: File::open(first)?,
            peers: [File::open(a)?, File::open(b)?, File::open(c)?],
            scratch: vec![0; OPL_READ_BUFFER],
        },
        first,
    );
    while stream.next()?.is_some() {}
    Ok(stream.summary())
}

struct EqualReads {
    first: File,
    peers: [File; 3],
    scratch: Vec<u8>,
}

impl Read for EqualReads {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        let capacity = self.scratch.len().min(buf.len());
        let n = self.first.read(&mut buf[..capacity])?;
        let scratch = &mut self.scratch[..n];
        for peer in &mut self.peers {
            peer.read_exact(scratch)?;
            if *scratch != buf[..n] || (n == 0 && !buf.is_empty() && peer.read(&mut [0])? != 0) {
                return Err(std::io::ErrorKind::InvalidData.into());
            }
        }
        Ok(n)
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]
    use super::*;
    use crate::test_support::refused;

    #[test]
    fn shared_roundtrip_requires_exact_complete_ordered_bytes() {
        let dir = pbfhogg_test_scratch::scratch();
        let paths = ["first", "new", "cross", "osmium"].map(|name| dir.path().join(name));
        let read = || equal_roundtrips(paths.each_ref().map(PathBuf::as_path));
        let opl = format!(
            "n0 T{}\nn-2 T\nn-7 T\nn2 T\nw1 T\n",
            "x".repeat(OPL_READ_BUFFER)
        );
        for path in &paths {
            fs::write(path, &opl).unwrap();
        }
        assert_eq!(read().unwrap().counts, [4, 1, 0]);
        for other in [
            &opl[..opl.len() - 1],
            &format!("{opl}r1 T\n"),
            &opl.replace("w1", "w2"),
        ] {
            fs::write(&paths[3], other).unwrap();
            refused(read(), "cannot read");
        }
        for (invalid, why) in [
            ("n2 T\nn1 T\n", "at or below the previous one"),
            ("n1 T\nn1 T\n", "at or below the previous one"),
            ("n1 T", "no terminating newline"),
            ("n1 T\nx1 T\n", "not a node, way or relation"),
        ] {
            for path in &paths {
                fs::write(path, invalid).unwrap();
            }
            refused(read(), why);
        }
        for path in &paths {
            fs::write(path, b"").unwrap();
        }
        assert_eq!(read().unwrap().counts, [0; 3]);
    }
}
