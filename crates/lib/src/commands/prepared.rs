//! Output an earlier phase prepared, written in place of a second read.
//!
//! A phase that reads a blob to decide something about the rest of the run
//! often holds everything the output pass will want from that blob. Where the
//! blob's selection is already final, the phase encodes the output there and
//! keeps it, and the output pass writes it at the blob's place in the schedule.
//! A blob with nothing prepared is read and encoded as if this module did not
//! exist, so which blobs were prepared changes how much is read and nothing
//! about the output.

use std::sync::{Mutex, PoisonError};

use rustc_hash::FxHashMap;

use crate::Result;
use crate::block_builder::OwnedBlock;
use crate::error::Error;
use crate::ordered_pool::{DecodeSchedule, Interleaved, OrderedConsumer};
use crate::read::block::BlockBuffer;
use crate::read::input::InputFile;
use crate::scan::classify::{
    ScheduledBlob, parallel_consume_phase_ordered, parallel_project_phase_ordered,
};

/// Prepared output by the start of the frame it was read from.
pub(crate) type Prepared<T> = FxHashMap<u64, T>;

/// The bytes of finished results a run may keep. What the workers hold while
/// they prepare one is on top of it. Nobody waits for room: the output pass
/// that would make some starts after the phase that asks for it.
pub(crate) struct Admission {
    /// `None` once a result was refused. Later workers then skip the encoding,
    /// which a query selecting most of the file would otherwise do in vain for
    /// every remaining blob.
    left: Mutex<Option<usize>>,
}

impl Admission {
    pub(crate) fn new(bytes: usize) -> Self {
        Self {
            left: Mutex::new(Some(bytes)),
        }
    }

    /// Whether preparing another result is worth the work.
    pub(crate) fn is_open(&self) -> bool {
        self.left
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .is_some()
    }

    /// Charge a finished result of `bytes`, or refuse it and close.
    pub(crate) fn admit(&self, bytes: usize) -> bool {
        let mut left = self.left.lock().unwrap_or_else(PoisonError::into_inner);
        *left = left.and_then(|left| left.checked_sub(bytes));
        left.is_some()
    }
}

/// Whether framing `block` may drop its tag index for want of room in the blob
/// header. The run warns with a count of those, so a block that may be framed
/// twice, to be kept and again by the output pass, must not be one.
pub(crate) fn may_lose_tag_index(block: &OwnedBlock) -> bool {
    /// More than the header's other fields take.
    const OTHER_FIELDS: usize = 1024;
    let tags = block.tagdata.as_ref().map_or(0, Vec::len);
    let members = block.way_members.as_ref().map_or(0, Vec::len);
    (tags + members + OTHER_FIELDS) as u64 >= crate::read::blob_wire::MAX_BLOB_HEADER_SIZE
}

/// One schedule entry's output, in schedule order.
pub(crate) enum Slot<T, R> {
    Prepared(T),
    Read(R),
}

/// Writes prepared output ahead of the first read result that follows it, so a
/// failure of either surfaces at its own place in the schedule.
struct Writer<'a, T, W> {
    schedule: &'a [ScheduledBlob],
    interleaved: Interleaved<'a>,
    prepared: Prepared<T>,
    cancel: &'a crate::host::Recorder,
    write: W,
}

impl<T, W> Writer<'_, T, W> {
    fn emit<R>(&mut self, positions: std::ops::Range<usize>) -> Result<()>
    where
        W: FnMut(Slot<T, R>) -> Result<()>,
    {
        for entry in &self.schedule[positions] {
            self.cancel.check()?;
            let output = self
                .prepared
                .remove(&entry.frame_start())
                .ok_or_else(|| Error::internal("prepared output is missing for its blob"))?;
            (self.write)(Slot::Prepared(output))?;
        }
        Ok(())
    }
}

impl<T, R, W: FnMut(Slot<T, R>) -> Result<()>> OrderedConsumer<R> for &mut Writer<'_, T, W> {
    fn before_item(&mut self, ordinal: usize) -> Result<()> {
        let positions = self.interleaved.before(ordinal);
        self.emit(positions)
    }

    fn consume(&mut self, _: usize, result: R) -> Result<()> {
        (self.write)(Slot::Read(result))
    }
}

/// Hand `write` every entry of `schedule` in order: its prepared output, or
/// what `project` makes of the blob. Only blobs with nothing prepared are read.
pub(crate) fn write_ordered<T, R: Send>(
    input: &InputFile,
    schedule: &[ScheduledBlob],
    prepared: Prepared<T>,
    project: impl Fn(BlockBuffer<'_>) -> Result<R> + Sync,
    mut write: impl FnMut(Slot<T, R>) -> Result<()>,
    host: &crate::host::Entered<'_>,
) -> Result<()> {
    if prepared.is_empty() {
        return parallel_project_phase_ordered(
            input,
            schedule,
            None,
            None,
            || (),
            |buffer, ()| project(buffer),
            |_, result| write(Slot::Read(result)),
            host,
        );
    }
    let reads = DecodeSchedule::from_items(schedule, |entry| {
        !prepared.contains_key(&entry.frame_start())
    });
    let to_read: Vec<ScheduledBlob> = (0..reads.decode_count())
        .map(|ordinal| schedule[reads.position(ordinal)])
        .collect();
    let mut writer = Writer {
        schedule,
        interleaved: Interleaved::new(&reads),
        prepared,
        cancel: &host.invocation,
        write,
    };
    parallel_consume_phase_ordered(
        input,
        &to_read,
        None,
        None,
        || (),
        |buffer, ()| project(buffer),
        &mut writer,
        host,
    )?;
    let rest = writer.interleaved.rest();
    writer.emit(rest)?;
    if writer.prepared.is_empty() {
        Ok(())
    } else {
        Err(Error::internal(
            "prepared output belongs to no blob of the output schedule",
        ))
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::{Admission, Prepared, Slot, write_ordered};
    use crate::error::Error;
    use crate::read::input::PinnedInput;
    use crate::read::wire_fixtures::{Group, block, way};
    use crate::scan::classify::ScheduledBlob;
    use crate::writer::{Compression, PbfWriter};

    #[test]
    fn admission_closes_at_the_first_refusal() {
        let admission = Admission::new(10);
        assert!(admission.admit(0));
        assert!(admission.admit(6));
        assert!(admission.admit(4));
        assert!(admission.is_open());
        assert!(!admission.admit(1));
        assert!(!admission.is_open());
        assert!(!admission.admit(0));
    }

    /// Prepared and read blobs come out in file order, and a prepared blob that
    /// cannot be written fails ahead of a later blob that cannot be read.
    #[test]
    fn prepared_output_keeps_its_place_and_its_turn_to_fail() {
        let dir = crate::path_guard::tests::scratch();
        let path = dir.path().join("input.pbf");
        let mut writer = PbfWriter::new(std::fs::File::create(&path).unwrap(), Compression::None);
        writer
            .write_header(&crate::block_builder::HeaderBuilder::new().build().unwrap())
            .unwrap();
        for id in 0..5 {
            let group = Group {
                ways: vec![way(id + 1, &[1], (0, 0))],
                ..Group::default()
            };
            writer
                .write_primitive_block(&block(&[""], &[group]))
                .unwrap();
        }
        writer.flush().unwrap();

        let host = crate::host::Host::for_tests();
        let entered = host.entered();
        let pin = PinnedInput::pin(&path, &entered).unwrap();
        let (schedules, _, file) =
            crate::scan::classify::build_classify_schedules_split_with_claims(&pin, &entered)
                .unwrap();
        let crate::scan::classify::KindSchedules::Indexed { ways: schedule, .. } = schedules else {
            panic!("the fixture writes indexdata");
        };
        let prepared = |positions: &[usize]| -> Prepared<u64> {
            positions
                .iter()
                .map(|&at| (schedule[at].frame_start(), schedule[at].frame_start()))
                .collect()
        };

        for positions in [&[][..], &[0, 1], &[1, 3], &[4], &[0, 1, 2, 3, 4]] {
            let mut order = Vec::new();
            write_ordered(
                &file,
                &schedule,
                prepared(positions),
                |_| Ok(()),
                |slot| {
                    order.push(match slot {
                        Slot::Prepared(start) => Some(start),
                        Slot::Read(()) => None,
                    });
                    Ok(())
                },
                &entered,
            )
            .unwrap();
            let expected: Vec<Option<u64>> = schedule
                .iter()
                .map(ScheduledBlob::frame_start)
                .enumerate()
                .map(|(at, start)| positions.contains(&at).then_some(start))
                .collect();
            assert_eq!(order, expected);
        }

        let failed = write_ordered(
            &file,
            &schedule,
            prepared(&[0]),
            |_| Err::<(), _>(Error::internal("the read")),
            |_| Err(Error::internal("the write")),
            &entered,
        )
        .unwrap_err();
        assert!(failed.to_string().contains("the write"), "{failed}");
    }
}
