//! Telling which frames the GPU has finished, without waiting for them.

use emblema_hal::Result;

/// One submission recorded on a presentation target.
///
/// For telling when the GPU is done with what a frame used, without waiting:
/// tag what is to be freed with the target's `last_serial` once the last
/// frame that uses it is submitted, and free it once the target's
/// `completed_serial` has reached the tag.
///
/// Each submission is one more than the one before, starting from one after
/// [`FrameSerial::NONE`]. Serials mean something only to the target that
/// issued them: a new target starts again from `NONE`, and what was tagged
/// against the old one is safe to free once that target's work has finished.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct FrameSerial(u64);

impl FrameSerial {
    /// Before any submission, and so always finished: what `last_serial` says
    /// of a target nothing was submitted to, and less than every serial a
    /// submission gets.
    pub const NONE: FrameSerial = FrameSerial(0);

    /// The serial with this number, for a target to issue.
    pub const fn new(serial: u64) -> Self {
        Self(serial)
    }

    /// The serial as a number.
    pub const fn get(self) -> u64 {
        self.0
    }
}

/// The newest serial at or below `last` whose submission and every earlier
/// one have finished, given the submissions not retired yet: for a target to
/// answer `completed_serial` with.
///
/// Everything up to `last` that is not in `pending` is taken to have finished,
/// so a target that let one go without knowing passes a `last` below it.
/// `pending` is in any order, and the answer is one below the oldest in it
/// that has not finished. Each is asked at
/// most once, and not at all when an older one is already known to be
/// unfinished.
pub fn completed_through<F>(
    last: u64,
    pending: impl IntoIterator<Item = (u64, F)>,
    mut finished: impl FnMut(F) -> Result<bool>,
) -> Result<u64> {
    let mut oldest_unfinished = None::<u64>;
    for (serial, fence) in pending {
        if oldest_unfinished.is_some_and(|oldest| oldest < serial) {
            continue;
        }
        if !finished(fence)? {
            oldest_unfinished = Some(serial);
        }
    }
    Ok(oldest_unfinished.map_or(last, |oldest| last.min(oldest.saturating_sub(1))))
}

#[cfg(test)]
mod tests {
    use super::completed_through;
    use emblema_hal::{Error, Result};

    /// Each entry is a submission not yet retired: its serial, and whether
    /// its fence has signaled.
    fn completed(last: u64, pending: &[(u64, bool)]) -> u64 {
        completed_through(last, pending.iter().copied(), Ok).expect("no fence failed")
    }

    #[test]
    fn with_nothing_in_flight_every_submission_has_finished() {
        assert_eq!(completed(0, &[]), 0);
        assert_eq!(completed(7, &[]), 7);
        assert_eq!(completed(7, &[(5, true), (6, true), (7, true)]), 7);
    }

    #[test]
    fn the_answer_stops_below_the_oldest_unfinished_whichever_slot_holds_it() {
        // Slots in ring order, which is not submission order: the oldest
        // unfinished submission is in the last slot asked.
        assert_eq!(completed(9, &[(8, false), (9, false), (7, false)]), 6);
        assert_eq!(completed(9, &[(8, true), (9, false), (7, true)]), 8);
        // A later submission finishing does not carry an earlier one with it.
        assert_eq!(completed(9, &[(7, false), (8, true), (9, true)]), 6);
    }

    #[test]
    fn a_frame_drawn_again_finishes_drawing_by_drawing() {
        // A slot holding a superseded drawing (5) beside the one that replaced
        // it (6): the first is its own submission, not covered by the second.
        assert_eq!(completed(6, &[(5, false), (6, true)]), 4);
        assert_eq!(completed(6, &[(5, true), (6, false)]), 5);
    }

    #[test]
    fn a_submission_known_to_be_later_than_an_unfinished_one_is_not_asked() {
        let mut asked = Vec::new();
        let answer = completed_through(9, [(4, 0u8), (8, 1), (6, 2), (3, 3)], |fence| {
            asked.push(fence);
            Ok(fence == 1)
        })
        .expect("no fence failed");
        // 4 is unfinished, so 8 and 6 cannot lower the answer; 3 can.
        assert_eq!(answer, 2);
        assert_eq!(asked, [0, 3]);
    }

    #[test]
    fn a_failed_query_is_the_answer() {
        let result: Result<u64> = completed_through(3, [(3, ())], |()| Err(Error::DeviceLost));
        assert!(matches!(result, Err(Error::DeviceLost)), "{result:?}");
    }

    #[test]
    fn the_answer_is_never_past_the_last_nor_below_none() {
        assert_eq!(completed(3, &[(0, false)]), 0);
        assert_eq!(completed(3, &[(9, false)]), 3);
    }
}
