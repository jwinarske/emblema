//! Descriptor sets, kept from one submission to the next.
//!
//! Every pass needs a set for its materials, and one for each combination of
//! images its draws sample. Each pass made a pool for them and destroyed it
//! after, which a desktop driver does in two microseconds and Qualcomm's on a
//! Snapdragon X in 125: 1.9 ms of the 2.2 that sending a frame of 14 passes
//! took there.
//!
//! So a pool is made once, with all its sets allocated from it at once, and
//! goes from submission to submission whole. Nothing is reset or allocated
//! again: a pass writes every binding of each set it uses before it records,
//! and a set's old contents are never read.

use crate::device::VulkanContext;
use crate::resource::backend_err;
use ash::vk;
use emblema_hal::Result;

/// How many pools of a kind are kept however few were lately used.
const KEPT: usize = 16;

/// How many submissions a count of the pools in use is remembered for, at
/// least; at most twice as many. A second of a frame loop, or two.
const REMEMBERED: u64 = 64;

/// The fewest sets a pool of image sets has. Most passes sample one or two
/// combinations of images, and a pool with a few to spare fits nearly any.
const FEWEST: usize = 4;

/// Sets of one layout, all allocated, and the pool they are from.
pub(crate) struct Sets {
    pool: vk::DescriptorPool,
    pub(crate) sets: Vec<vk::DescriptorSet>,
}

/// The pools of one kind, and how many were lately in use at once.
///
/// That many are kept, so that a frame loop finds all of its own again however
/// many passes it has, and one large frame does not keep its for good.
#[derive(Default)]
struct Pools {
    idle: Vec<Sets>,
    in_use: usize,
    /// The most in use at once in this stretch of submissions, and in the last.
    most: usize,
    most_before: usize,
    /// Which stretch this is.
    stretch: u64,
}

impl Pools {
    /// The smallest idle one with enough sets, so that a large one is there for
    /// the pass that needs it.
    fn take(&mut self, count: usize) -> Option<Sets> {
        let idle = self.idle.iter().enumerate();
        let enough = idle.filter(|(_, sets)| sets.sets.len() >= count);
        let (at, _) = enough.min_by_key(|(_, sets)| sets.sets.len())?;
        Some(self.idle.swap_remove(at))
    }

    /// One more is in use.
    fn taken(&mut self) {
        self.in_use += 1;
        self.most = self.most.max(self.in_use);
    }

    /// One fewer is, after `submissions` of them. What that leaves past the
    /// number kept is the caller's to destroy, the smallest first: a larger one
    /// does for any pass it would have.
    #[must_use = "a pool holds device memory until it is destroyed"]
    fn give_back(&mut self, sets: Sets, submissions: u64) -> Vec<Sets> {
        let stretch = submissions / REMEMBERED;
        if stretch != self.stretch {
            let next = stretch == self.stretch + 1;
            self.most_before = if next { self.most } else { 0 };
            self.most = self.in_use;
            self.stretch = stretch;
        }
        self.in_use = self.in_use.saturating_sub(1);
        self.idle.push(sets);
        let keep = self.most.max(self.most_before).max(KEPT);
        let mut over = Vec::new();
        while self.idle.len() + self.in_use > keep {
            let idle = self.idle.iter().enumerate();
            let Some((at, _)) = idle.min_by_key(|(_, sets)| sets.sets.len()) else {
                break;
            };
            over.push(self.idle.swap_remove(at));
        }
        over
    }
}

/// The pools a context keeps.
#[derive(Default)]
pub(crate) struct KeptSets {
    materials: Pools,
    images: Pools,
    /// How many have been made; see [`VulkanContext::descriptor_pools_made`].
    made: u64,
}

impl VulkanContext {
    /// How many descriptor pools this context has made for its passes.
    ///
    /// Making one is slow on some drivers, so a frame loop that has settled
    /// makes no more. One is made when more passes are in flight than lately
    /// were, and when a pass samples more combinations of images than any kept
    /// has sets for.
    pub fn descriptor_pools_made(&self) -> u64 {
        self.kept_sets.made
    }

    /// One set for a pass's materials.
    pub(crate) fn take_material_set(&mut self) -> Result<Sets> {
        if let Some(kept) = self.kept_sets.materials.take(1) {
            self.kept_sets.materials.taken();
            return Ok(kept);
        }
        let layout = self.material_layout()?;
        let sizes = [vk::DescriptorPoolSize::default()
            .ty(vk::DescriptorType::UNIFORM_BUFFER_DYNAMIC)
            .descriptor_count(2)];
        let sets = self.make_sets(layout, &sizes, 1)?;
        self.kept_sets.materials.taken();
        Ok(sets)
    }

    /// At least `count` sets for the images a pass samples.
    pub(crate) fn take_image_sets(&mut self, count: usize) -> Result<Sets> {
        if let Some(kept) = self.kept_sets.images.take(count) {
            self.kept_sets.images.taken();
            return Ok(kept);
        }
        let layout = self.descriptor_layout()?;
        let count = count.max(FEWEST).next_power_of_two();
        let sizes = [
            vk::DescriptorPoolSize::default()
                .ty(vk::DescriptorType::SAMPLED_IMAGE)
                .descriptor_count((count * emblema_hal::MAX_EFFECT_TEXTURES) as u32),
            vk::DescriptorPoolSize::default()
                .ty(vk::DescriptorType::SAMPLER)
                .descriptor_count(count as u32 * 2),
        ];
        let sets = self.make_sets(layout, &sizes, count)?;
        self.kept_sets.images.taken();
        Ok(sets)
    }

    fn make_sets(
        &mut self,
        layout: vk::DescriptorSetLayout,
        sizes: &[vk::DescriptorPoolSize],
        count: usize,
    ) -> Result<Sets> {
        let device = self.raw_device();
        let info = vk::DescriptorPoolCreateInfo::default()
            .max_sets(count as u32)
            .pool_sizes(sizes);
        let pool = unsafe { device.create_descriptor_pool(&info, None) }
            .map_err(|e| backend_err("create_descriptor_pool", e))?;
        let layouts = vec![layout; count];
        let alloc = vk::DescriptorSetAllocateInfo::default()
            .descriptor_pool(pool)
            .set_layouts(&layouts);
        match unsafe { device.allocate_descriptor_sets(&alloc) } {
            Ok(sets) => {
                self.kept_sets.made += 1;
                Ok(Sets { pool, sets })
            }
            Err(e) => {
                // SAFETY: made above, and nothing is allocated from it.
                unsafe { device.destroy_descriptor_pool(pool, None) };
                Err(backend_err("allocate_descriptor_sets", e))
            }
        }
    }

    /// Give back a pass's material set, which no submission is using now.
    pub(crate) fn keep_material_set(&mut self, sets: Sets) {
        let submissions = self.submissions();
        for over in self.kept_sets.materials.give_back(sets, submissions) {
            self.destroy_sets(over);
        }
    }

    /// Give back a pass's image sets, which no submission is using now.
    pub(crate) fn keep_image_sets(&mut self, sets: Sets) {
        let submissions = self.submissions();
        for over in self.kept_sets.images.give_back(sets, submissions) {
            self.destroy_sets(over);
        }
    }

    /// Destroy every pool no submission is using.
    pub(crate) fn release_kept_sets(&mut self) {
        let materials = std::mem::take(&mut self.kept_sets.materials.idle);
        let images = std::mem::take(&mut self.kept_sets.images.idle);
        for sets in materials.into_iter().chain(images) {
            self.destroy_sets(sets);
        }
    }

    fn destroy_sets(&self, sets: Sets) {
        // SAFETY: no submission uses its sets, which go with it.
        unsafe { self.raw_device().destroy_descriptor_pool(sets.pool, None) };
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sets(count: usize) -> Sets {
        Sets {
            pool: vk::DescriptorPool::null(),
            sets: vec![vk::DescriptorSet::null(); count],
        }
    }

    /// One frame of `passes`, all in use at once, and how many pools it made
    /// and how many were let go after it.
    fn frame(pools: &mut Pools, passes: usize, submissions: u64) -> (usize, usize) {
        let mut made = 0;
        let used: Vec<_> = (0..passes)
            .map(|_| {
                let one = pools.take(1).unwrap_or_else(|| {
                    made += 1;
                    sets(1)
                });
                pools.taken();
                one
            })
            .collect();
        let given = used.into_iter();
        let over = given.map(|one| pools.give_back(one, submissions).len());
        (made, over.sum())
    }

    #[test]
    fn a_loop_of_any_size_settles_and_one_large_frame_is_forgotten() {
        let mut pools = Pools::default();
        assert_eq!(frame(&mut pools, 300, 1), (300, 0));
        // Across stretches, the large frame is still the latest there was.
        for n in 2..300 {
            assert_eq!(frame(&mut pools, 300, n), (0, 0), "frame {n}");
        }
        // Small ones after it: kept for a stretch or two, and then let go.
        let mut over = 0;
        for n in 300..300 + 3 * REMEMBERED {
            let (made, gone) = frame(&mut pools, 2, n);
            assert_eq!(made, 0);
            over += gone;
        }
        assert_eq!(over, 300 - KEPT);
        assert_eq!(pools.idle.len(), KEPT);
    }

    #[test]
    fn the_smallest_that_does_is_taken_and_the_smallest_of_all_let_go() {
        let mut pools = Pools::default();
        for _ in 0..KEPT {
            pools.taken();
        }
        for count in 1..=KEPT {
            assert!(pools.give_back(sets(count), 1).is_empty());
        }
        assert_eq!(pools.take(5).expect("enough").sets.len(), 5);
        pools.taken();
        assert!(pools.take(KEPT + 1).is_none());
        // So one is made, and something goes when both are back.
        pools.taken();
        pools.most = KEPT;
        assert_eq!(pools.give_back(sets(KEPT + 1), 1)[0].sets.len(), 1);
        assert!(pools.give_back(sets(5), 1).is_empty());
    }
}
