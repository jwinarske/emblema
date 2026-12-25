//! How old the picture in each image of a target is.

/// Which presented frame each image of a target holds, for
/// [`PresentTarget::buffer_age`](crate::PresentTarget::buffer_age).
///
/// Kept by a target of several images, by their index. An image is known
/// from the moment it is presented until it is drawn into again, or until
/// the images are made again; at any other time nothing is claimed of it.
#[derive(Debug, Default)]
pub struct BufferAges {
    /// Frames presented since the target was made. Never reset, so that a
    /// frame from before the images were made again is not taken for one
    /// after.
    presented: u64,
    /// The frame each image holds, or zero where that is not known.
    holds: Vec<u64>,
}

impl BufferAges {
    /// The images were made again and hold nothing.
    pub fn reset(&mut self) {
        self.holds.clear();
    }

    /// The image may have been drawn into: what it holds is not known until
    /// it is presented.
    pub fn forget(&mut self, index: usize) {
        if let Some(holds) = self.holds.get_mut(index) {
            *holds = 0;
        }
    }

    /// The image was presented, and holds the newest frame.
    pub fn presented(&mut self, index: usize) {
        self.presented += 1;
        if self.holds.len() <= index {
            self.holds.resize(index + 1, 0);
        }
        self.holds[index] = self.presented;
    }

    /// How many presents ago the frame the image holds was presented, one
    /// being the last, or zero where that is not known.
    pub fn age(&self, index: usize) -> u32 {
        match self.holds.get(index) {
            None | Some(0) => 0,
            Some(holds) => u32::try_from(self.presented - holds + 1).unwrap_or(0),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::BufferAges;

    #[test]
    fn an_age_counts_presents_and_not_turns_of_the_ring() {
        let mut ages = BufferAges::default();
        assert_eq!(ages.age(0), 0, "never presented");
        ages.presented(0);
        ages.presented(1);
        assert_eq!([ages.age(0), ages.age(1), ages.age(2)], [2, 1, 0]);
        // The same image twice, as a ring that takes any free one may.
        ages.presented(1);
        assert_eq!([ages.age(0), ages.age(1)], [3, 1]);
    }

    #[test]
    fn an_image_drawn_into_and_not_presented_is_not_known() {
        let mut ages = BufferAges::default();
        ages.presented(0);
        ages.presented(1);
        ages.forget(0);
        assert_eq!([ages.age(0), ages.age(1)], [0, 1]);
        ages.forget(7);
        ages.presented(0);
        assert_eq!([ages.age(0), ages.age(1)], [1, 2]);
    }

    #[test]
    fn images_made_again_hold_nothing_from_before() {
        let mut ages = BufferAges::default();
        ages.presented(0);
        ages.presented(1);
        ages.reset();
        assert_eq!([ages.age(0), ages.age(1)], [0, 0]);
        ages.presented(1);
        assert_eq!([ages.age(0), ages.age(1)], [0, 1]);
    }
}
