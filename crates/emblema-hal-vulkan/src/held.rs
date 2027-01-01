//! Memory blocks made ahead of need and kept while nothing is in them.
//!
//! The allocator makes a block when the first thing is placed in it and gives
//! it back when the last thing leaves, all but the last block of a memory
//! type. With small blocks that is a block made in whatever frame first needs
//! one, and a driver takes milliseconds over it: the longest draw as a
//! Flutter application loaded went from 3 to 7 ms to 19 to 21 ms on a
//! Raspberry Pi 5 with 16 MiB blocks, as fl-engine measured it (#554).
//!
//! A held block waits beside the allocator and not in it, where the blocks
//! it gives back are kept (`emptied.rs`): it has the whole of one when it
//! asks for a block. What this module keeps is how many there are to be, and
//! how many blocks have had something of the context's in them.

use std::collections::HashMap;

use ash::vk;
use emblema_hal::{Error, HeldBlocks, Result};
use gpu_allocator::vulkan::Allocation;
use gpu_allocator::MemoryLocation;

use crate::device::VulkanContext;
use crate::resource::backend_err;

/// The most blocks of one kind that can be held: a bound on the work of a
/// call, not on memory. 64 blocks of the smallest size are 256 MiB and of
/// the largest 16 GiB, which a driver that overcommits may grant.
pub const MOST_HELD: u32 = 64;

/// What there is to hold, and what is in use.
#[derive(Default)]
pub(crate) struct Held {
    /// What was last asked for, which a recovered context asks for again.
    asked: HeldBlocks,
    /// The memory types a texture's and an upload's blocks are of, once one
    /// has been asked for.
    device_type: Option<u32>,
    host_type: Option<u32>,
    /// The blocks with something of the context's in them: the kind of the
    /// first thing placed in each since it was last empty, how many things
    /// are in it now, and the memory type it is a block of.
    occupied: HashMap<vk::DeviceMemory, (Kind, u32, Option<u32>)>,
    /// The properties of the memory an upload's staging is placed in, once
    /// one has been: what a host block that can be held is made of.
    host_memory: Option<vk::MemoryPropertyFlags>,
    /// The most blocks of each kind there have been at once, and the most
    /// with something in them.
    most: HeldBlocks,
    most_used: HeldBlocks,
    /// The most of both kinds together with something in them.
    most_used_in_all: u32,
    /// How many of the next blocks to hold the driver has no memory for.
    #[cfg(test)]
    pub(crate) refuse: u32,
}

/// One of the two kinds of block.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Kind {
    Device,
    Host,
    /// A block only readbacks are in, of memory no upload has been placed
    /// in: not one a held block would stand in for, and not counted.
    Readback,
}

impl VulkanContext {
    /// Have at least this many blocks of each kind: make the ones that are
    /// missing now, and keep them when nothing is in them, so that what a
    /// later frame places in a block finds one made. Returns what is held
    /// after.
    ///
    /// Call it once the context is made, with what
    /// [`Self::memory_blocks_used_peak`] said at the end of an earlier run.
    /// The blocks textures and buffers are in already are among the count, and
    /// each that is missing is one allocation by the driver, so a caller can
    /// also raise the count by one between frames until it is there. Asking
    /// for fewer lets the rest go, each when it is next empty; asking for none
    /// holds nothing. The last block of a memory type is kept all the same,
    /// and for a while one more with nothing in it.
    ///
    /// A device block is one a texture is placed in and a host block one an
    /// upload's staging and a frame's buffers are. On a device with one kind
    /// of memory the two are blocks of the same memory, and the counts add.
    ///
    /// What still takes memory from the driver in a frame, held blocks or
    /// not:
    ///
    /// - an image larger than half a block, which is given memory of its
    ///   own: a 1920x1080 target with 16 MiB blocks is one. An image made
    ///   to be kept is given it above a quarter of a block, in whichever
    ///   frame it is made;
    /// - an upload over a block's size;
    /// - a readback, on a device that places what the host reads in memory
    ///   of another type than what it writes (RADV does);
    /// - whatever is beyond the count.
    ///
    /// A held block is memory taken from the driver whether or not anything
    /// is in it: [`Self::memory_reserved`] counts it, and
    /// [`Self::memory_used`] does not. Blocks beyond the count are made when
    /// they are needed and not kept for long once they are not. Each count is
    /// held to [`MOST_HELD`], and the blocks of one heap to half of it. Where the driver has no memory for a block, the
    /// buffers kept for later draws are given back, as for any allocation;
    /// where that is not enough fewer are held, which is what is returned. It
    /// is an error only where the device is lost or cannot say where a texture
    /// or a buffer may be placed.
    ///
    /// The other way around, held blocks with nothing in them are given back
    /// one by one where the driver has no memory for something else, such as
    /// an image too large for one, until it has. They are not made again until
    /// they are needed or this is called again.
    pub fn hold_memory_blocks(&mut self, blocks: HeldBlocks) -> Result<HeldBlocks> {
        if self.is_lost() {
            return Err(Error::DeviceLost);
        }
        self.held.asked = HeldBlocks {
            device: blocks.device.min(MOST_HELD),
            host: blocks.host.min(MOST_HELD),
        };
        let asked = self.held.asked;
        let mut wanted = Vec::new();
        for (kind, count) in [(Kind::Device, asked.device), (Kind::Host, asked.host)] {
            if count > 0 {
                wanted.extend(self.type_of(kind)?.map(|of| (of, count)));
            }
        }
        if let Some(emptied) = &self.emptied {
            let of = |kind| wanted.iter().filter(move |of| of.0 == kind);
            emptied.want(|kind| of(kind).map(|of| of.1).sum());
        }
        let (mut gave_back, mut full) = (false, Vec::new());
        while let Some(of) = self.missing(&full) {
            if self.make_block(of) {
                continue;
            }
            // Once, and what is kept for later draws may be the room.
            if std::mem::replace(&mut gave_back, true) || !self.give_back_idle() {
                full.push(of);
            }
        }
        self.reserved_peak = self.reserved_peak.max(self.memory_reserved());
        self.raise_most();
        // Giving buffers back waits for reads, which may be told of a loss.
        if self.is_lost() {
            return Err(Error::DeviceLost);
        }
        Ok(self.held_memory_blocks())
    }

    /// What was last asked of [`Self::hold_memory_blocks`], which may be more
    /// than is held.
    pub(crate) fn asked_memory_blocks(&self) -> HeldBlocks {
        self.held.asked
    }

    /// How many blocks of each kind are held, those in use among them; see
    /// [`Self::hold_memory_blocks`].
    pub fn held_memory_blocks(&self) -> HeldBlocks {
        let asked = self.held.asked;
        let (device, host) = (self.held.device_type, self.held.host_type);
        // No more than stays once nothing is in them, which may be fewer than
        // was asked for.
        let there = |of: Option<u32>| {
            let emptied = of.zip(self.emptied.as_ref());
            emptied.map_or(0, |(of, emptied)| emptied.there(of).min(emptied.wanted(of)))
        };
        let held = asked.device.min(there(device));
        // The same blocks, where there is one type of memory.
        let taken = if host == device { held } else { 0 };
        HeldBlocks {
            device: held,
            host: asked.host.min(there(host) - taken),
        }
    }

    /// How many blocks of each kind the context has now: the ones with
    /// something in them and the ones held. See
    /// [`Self::memory_blocks_peak`] for what to hold.
    ///
    /// Only a block that one held could stand in for is counted. Not
    /// counted:
    ///
    /// - memory an image or a buffer has to itself: an image over half a
    ///   block, or over a quarter of one where it was made to be kept, and
    ///   an upload or a buffer over a whole one;
    /// - a block only readbacks are in, on a device that places what the
    ///   host reads in memory of another kind than what it writes (RADV
    ///   does);
    /// - a block kept with nothing in it, the last of a memory type or one
    ///   more for a while, unless it is held.
    ///
    /// A block is of the kind of the first thing placed in it. On a device
    /// with one kind of memory textures and buffers share blocks, and each
    /// block is still counted once.
    pub fn memory_blocks(&self) -> HeldBlocks {
        let (used, held) = (self.memory_blocks_used(), self.held_memory_blocks());
        let (device, host) = (self.held.device_type, self.held.host_type);
        // Held with nothing in it: of each kind what is missing to the count,
        // as far as there are blocks of its type without either in them.
        let room = |of| self.there(of) - self.used_of(of, &[Kind::Device, Kind::Host]);
        let more = |kind, of: Option<u32>, held: u32| {
            of.map_or(0, |of| {
                let missing = held.saturating_sub(self.used_of(of, &[kind]));
                missing.min(room(of))
            })
        };
        HeldBlocks {
            device: used.device + more(Kind::Device, device, held.device),
            host: used.host + more(Kind::Host, host, held.host),
        }
    }

    /// How many blocks of memory type `of` have something of `kinds` in them.
    fn used_of(&self, of: u32, kinds: &[Kind]) -> u32 {
        let of = |used: &&(Kind, u32, Option<u32>)| used.2 == Some(of) && kinds.contains(&used.0);
        self.held.occupied.values().filter(of).count() as u32
    }

    /// How many blocks of each kind have something of the context's in them
    /// now, counted as [`Self::memory_blocks`] does but for the held ones with
    /// nothing in them.
    pub fn memory_blocks_used(&self) -> HeldBlocks {
        let mut used = HeldBlocks::default();
        for (kind, ..) in self.held.occupied.values() {
            match kind {
                Kind::Device => used.device += 1,
                Kind::Host => used.host += 1,
                Kind::Readback => {}
            }
        }
        used
    }

    /// The most [`Self::memory_blocks_used`] has been of each kind since the
    /// context was made or last recovered: what to pass to
    /// [`Self::hold_memory_blocks`] on a later run. Holding blocks changes
    /// neither what goes into one nor this, so a run that needed fewer than
    /// it held says fewer. The two counts are each the most of its kind, which
    /// may not have been at the same moment; where both kinds are blocks of
    /// the same memory, the two add up to the most there were together.
    pub fn memory_blocks_used_peak(&self) -> HeldBlocks {
        let mut most = self.held.most_used;
        if self.held.device_type.is_some() && self.held.device_type == self.held.host_type {
            let rest = self.held.most_used_in_all.saturating_sub(most.device);
            most.host = most.host.min(rest);
        }
        most
    }

    /// The most [`Self::memory_blocks`] has been of each kind since the
    /// context was made or last recovered, each of its own moment.
    ///
    /// Held blocks are in it, so a run that holds what the last one said
    /// never says fewer, whatever it needed:
    /// [`Self::memory_blocks_used_peak`] is the one to hold by. A run in which
    /// [`Self::memory_reserved_peak`] is what [`Self::memory_reserved`] was
    /// once the blocks were held made none.
    pub fn memory_blocks_peak(&self) -> HeldBlocks {
        self.held.most
    }

    /// Whether an allocation is in a block, and not memory of its own. The
    /// allocator gives one over a block's size a block to itself without
    /// calling it dedicated.
    fn in_a_block(&self, allocation: &Allocation, location: MemoryLocation) -> bool {
        let block = match location {
            MemoryLocation::GpuOnly => self.image_block,
            _ => self.host_block,
        };
        !allocation.is_dedicated() && allocation.size() <= block
    }

    /// Counts an allocation just made into the block it is in.
    pub(crate) fn count_placed(&mut self, allocation: &Allocation, location: MemoryLocation) {
        if !self.in_a_block(allocation, location) {
            return;
        }
        let kind = match location {
            MemoryLocation::GpuOnly => Kind::Device,
            MemoryLocation::CpuToGpu => {
                self.held
                    .host_memory
                    .get_or_insert(allocation.memory_properties());
                Kind::Host
            }
            // What the host reads: a host block where it is the memory
            // uploads are placed in, as on most devices.
            _ if self.held.host_memory == Some(allocation.memory_properties()) => Kind::Host,
            _ => Kind::Readback,
        };
        // SAFETY: the handle is only a key, never used.
        let memory = unsafe { allocation.memory() };
        let emptied = &self.emptied;
        let entry = self.held.occupied.entry(memory).or_insert_with(|| {
            let of = emptied.as_ref().and_then(|emptied| emptied.type_of(memory));
            (kind, 0, of)
        });
        // A block is one more to count when its first thing is placed, or
        // the first that makes it more than a readback's.
        let more = kind != Kind::Readback && (entry.1 == 0 || entry.0 == Kind::Readback);
        if entry.0 == Kind::Readback {
            entry.0 = kind;
        }
        entry.1 += 1;
        if more {
            // Asked once: whether both kinds are of the same memory. Where it
            // cannot be said, they are counted as if they were not.
            for kind in [Kind::Device, Kind::Host] {
                let _ = self.type_of(kind);
            }
            self.raise_most();
        }
    }

    /// Counts an allocation about to be freed out of the block it is in.
    /// `location` is the one it was made with.
    pub(crate) fn count_removed(&mut self, allocation: &Allocation, location: MemoryLocation) {
        if !self.in_a_block(allocation, location) {
            return;
        }
        // SAFETY: the handle is only a key, never used.
        let memory = unsafe { allocation.memory() };
        if let Some(entry) = self.held.occupied.get_mut(&memory) {
            entry.1 = entry.1.saturating_sub(1);
            if entry.1 == 0 {
                self.held.occupied.remove(&memory);
            }
        }
    }

    /// Takes the counts as they are into the most there have been.
    fn raise_most(&mut self) {
        let raise = |most: &mut HeldBlocks, now: HeldBlocks| {
            most.device = most.device.max(now.device);
            most.host = most.host.max(now.host);
        };
        let (now, used) = (self.memory_blocks(), self.memory_blocks_used());
        raise(&mut self.held.most, now);
        raise(&mut self.held.most_used, used);
        let in_all = &mut self.held.most_used_in_all;
        *in_all = (*in_all).max(used.device + used.host);
    }

    /// How many blocks of a memory type there are.
    fn there(&self, of: u32) -> u32 {
        self.emptied.as_ref().map_or(0, |emptied| emptied.there(of))
    }

    /// A memory type, not among those `full`, that fewer blocks are of than
    /// are to be held.
    fn missing(&self, full: &[u32]) -> Option<u32> {
        let missing = self.emptied.as_ref()?.missing();
        let mut of = missing.into_iter().map(|missing| missing.0);
        of.find(|of| !full.contains(of))
    }

    /// Makes a block to hold, where there is memory for one.
    fn make_block(&mut self, of: u32) -> bool {
        #[cfg(test)]
        if self.held.refuse > 0 {
            self.held.refuse -= 1;
            return false;
        }
        self.emptied
            .as_ref()
            .is_some_and(|emptied| emptied.make(of))
    }

    /// The memory type the allocator takes blocks of a kind from, found as it
    /// finds it: the first that will do. `None` where none does, and nothing
    /// of the kind can be placed either.
    fn type_of(&mut self, kind: Kind) -> Result<Option<u32>> {
        let known = match kind {
            Kind::Device => self.held.device_type,
            Kind::Host | Kind::Readback => self.held.host_type,
        };
        if known.is_some() {
            return Ok(known);
        }
        let local = vk::MemoryPropertyFlags::DEVICE_LOCAL;
        let host = vk::MemoryPropertyFlags::HOST_VISIBLE | vk::MemoryPropertyFlags::HOST_COHERENT;
        let (bits, either) = match kind {
            Kind::Device => (self.texture_memory_types()?, [local, local]),
            Kind::Host | Kind::Readback => (self.staging_memory_types()?, [host | local, host]),
        };
        // SAFETY: the physical device is the context's own.
        let memory = unsafe {
            self.raw_instance()
                .get_physical_device_memory_properties(self.raw_physical_device())
        };
        let found = either.into_iter().find_map(|flags| {
            (0..)
                .zip(memory.memory_types_as_slice())
                .find_map(|(of, kind)| {
                    let does = bits & (1 << of) != 0 && kind.property_flags.contains(flags);
                    does.then_some(of)
                })
        });
        match kind {
            Kind::Device => self.held.device_type = found,
            Kind::Host | Kind::Readback => self.held.host_type = found,
        }
        Ok(found)
    }

    /// The memory types a texture may be placed in, as the driver says for
    /// a small one of the kind this context makes.
    fn texture_memory_types(&self) -> Result<u32> {
        let device = self.raw_device();
        let info = vk::ImageCreateInfo::default()
            .image_type(vk::ImageType::TYPE_2D)
            .format(vk::Format::R8G8B8A8_UNORM)
            .extent(vk::Extent3D {
                width: 16,
                height: 16,
                depth: 1,
            })
            .mip_levels(1)
            .array_layers(1)
            .samples(vk::SampleCountFlags::TYPE_1)
            .tiling(vk::ImageTiling::OPTIMAL)
            .usage(
                vk::ImageUsageFlags::TRANSFER_SRC
                    | vk::ImageUsageFlags::TRANSFER_DST
                    | vk::ImageUsageFlags::SAMPLED
                    | vk::ImageUsageFlags::COLOR_ATTACHMENT,
            )
            .initial_layout(vk::ImageLayout::UNDEFINED);
        // SAFETY: the device is live, and the image is destroyed before
        // anything else is done with it.
        unsafe {
            let image = device
                .create_image(&info, None)
                .map_err(|e| backend_err("create_image", e))?;
            let bits = device.get_image_memory_requirements(image).memory_type_bits;
            device.destroy_image(image, None);
            Ok(bits)
        }
    }

    /// The same for an upload's staging buffer.
    fn staging_memory_types(&self) -> Result<u32> {
        let device = self.raw_device();
        let info = vk::BufferCreateInfo::default()
            .size(64 << 10)
            .usage(crate::render::STAGED_USAGE)
            .sharing_mode(vk::SharingMode::EXCLUSIVE);
        // SAFETY: as for the image above.
        unsafe {
            let buffer = device
                .create_buffer(&info, None)
                .map_err(|e| backend_err("create_buffer", e))?;
            let bits = device
                .get_buffer_memory_requirements(buffer)
                .memory_type_bits;
            device.destroy_buffer(buffer, None);
            Ok(bits)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{DevicePreference, Validated};
    use emblema_hal::{Extent2D, PixelFormat, TextureDescriptor};

    /// A buffer kept for later may be in the way of a block to hold. It is
    /// given back once, and a block that still can't be made is one fewer.
    #[test]
    fn blocks_to_hold_come_before_what_is_kept_for_later() {
        let Ok(mut ctx) = Validated::new(DevicePreference::Auto) else {
            return;
        };
        let mut texture = ctx
            .create_texture(&TextureDescriptor::offscreen(
                Extent2D::new(64, 64),
                PixelFormat::Rgba8Unorm,
            ))
            .expect("texture");
        ctx.clear_texture(&mut texture, [0.0; 4]).expect("clear");
        let of = ctx.type_of(Kind::Host).expect("a type").expect("a type");
        for (refuse, short) in [(1, 0), (2, 1)] {
            ctx.hold_memory_blocks(HeldBlocks::default()).expect("none");
            ctx.read_texture(&mut texture).expect("read");
            assert_ne!(ctx.kept_readback_bytes(), 0);
            ctx.held.refuse = refuse;
            // One more than there are of the type, the texture's perhaps.
            let host = ctx.there(of) + 1;
            let asked = HeldBlocks { device: 0, host };
            let held = ctx.hold_memory_blocks(asked).expect("held");
            assert_eq!((held.host, ctx.held.refuse), (host - short, 0));
            assert_eq!(ctx.kept_readback_bytes(), 0);
        }
        ctx.destroy_texture(texture);
    }

    /// Raised by one, one block is made, whatever was made and freed before
    /// and wherever the allocator has room; raised to what there is, none.
    #[test]
    fn one_more_to_hold_is_one_block_made() {
        let Ok(mut ctx) = Validated::new(DevicePreference::Auto) else {
            return;
        };
        let desc = TextureDescriptor::offscreen(Extent2D::new(1024, 1024), PixelFormat::Rgba8Unorm);
        let mut blocks = Vec::new();
        // Three blocks in use, and then the first of them free.
        for count in 1..=3 {
            let mut live = Vec::new();
            while ctx.memory_blocks_used().device < count {
                live.push(ctx.create_texture(&desc).expect("texture"));
            }
            blocks.push(live);
        }
        let last = blocks[2].pop().expect("the third block's");
        for texture in blocks.remove(0) {
            ctx.destroy_texture(texture);
        }
        let _ = ctx.release_idle_buffers();
        let used = ctx.memory_blocks_used().device;
        let mut reserved = ctx.memory_reserved();
        let block = ctx.image_block;
        for device in 1..=6 {
            let asked = HeldBlocks { device, host: 0 };
            assert_eq!(ctx.hold_memory_blocks(asked).expect("held"), asked);
            reserved += if device > used { block } else { 0 };
            assert_eq!(ctx.memory_reserved(), reserved, "{device}");
            assert_eq!(ctx.memory_blocks().device, device.max(used));
        }
        assert_eq!(ctx.memory_reserved_peak(), reserved);
        for texture in blocks.into_iter().flatten().chain([last]) {
            ctx.destroy_texture(texture);
        }
        assert_eq!(ctx.memory_reserved(), reserved, "all of them held");
    }

    /// A run that needs fewer blocks than it holds says so, and one that
    /// needs as many says as many: each has the whole of a block to use.
    #[test]
    fn the_blocks_used_are_told_from_those_held() {
        let desc = TextureDescriptor::offscreen(Extent2D::new(1024, 1024), PixelFormat::Rgba8Unorm);
        let run = |hold: HeldBlocks, blocks: u32| {
            let mut ctx = Validated::new(DevicePreference::Auto).ok()?;
            let held = ctx.hold_memory_blocks(hold).expect("held");
            assert_eq!(
                (held, ctx.memory_blocks_used()),
                (hold, HeldBlocks::default())
            );
            assert_eq!(ctx.memory_blocks_used_peak(), HeldBlocks::default());
            let mut live = Vec::new();
            while ctx.memory_blocks_used().device < blocks {
                live.push(ctx.create_texture(&desc).expect("texture"));
            }
            let count = live.len();
            for texture in live {
                ctx.destroy_texture(texture);
            }
            assert_eq!(ctx.memory_blocks_used(), HeldBlocks::default());
            assert!(ctx.memory_blocks_peak().device >= hold.device.max(blocks));
            Some((ctx.memory_blocks_used_peak(), count))
        };
        let Some((heavy, count)) = run(HeldBlocks::default(), 3) else {
            return;
        };
        assert_eq!(heavy, HeldBlocks { device: 3, host: 0 });
        assert_eq!(run(heavy, 3), Some((heavy, count)), "the same again");
        let light = HeldBlocks { device: 1, host: 0 };
        assert_eq!(run(heavy, 1).map(|run| run.0), Some(light), "fewer");
    }

    /// Out of memory, what is held with nothing in it goes, what is in use
    /// stays, and as many are kept again as they are made.
    #[test]
    fn held_blocks_with_nothing_in_them_make_room() {
        let Ok(mut ctx) = Validated::new(DevicePreference::Auto) else {
            return;
        };
        let asked = HeldBlocks { device: 2, host: 1 };
        assert_eq!(ctx.hold_memory_blocks(asked).expect("held"), asked);
        assert_eq!(ctx.memory_blocks(), asked);
        // On a device with one kind of memory, more of one kind may be used.
        let asked = HeldBlocks { device: 3, host: 0 };
        assert_eq!(ctx.hold_memory_blocks(asked).expect("held"), asked);
        let three = ctx.memory_reserved();
        let desc = TextureDescriptor::offscreen(Extent2D::new(1024, 1024), PixelFormat::Rgba8Unorm);
        let stays = ctx.create_texture(&desc).expect("texture");
        // Not for an idle caller, who asked for them to be held.
        let _ = ctx.release_idle_buffers();
        ctx.release_upload_buffers();
        ctx.release_pass_buffers();
        ctx.age_kept_by(std::time::Instant::now() + 2 * crate::emptied::EMPTIED_TIME);
        assert_eq!(ctx.memory_reserved(), three);
        assert!(!ctx.give_back_idle(), "for room that was not lacking");
        assert_eq!(ctx.memory_reserved(), three);
        ctx.release_empty_blocks();
        assert_eq!(ctx.memory_reserved(), three / 3);
        let one = HeldBlocks { device: 1, host: 0 };
        assert_eq!((ctx.held_memory_blocks(), ctx.memory_blocks()), (one, one));
        // Made again as they are needed, and then kept.
        let mut live = vec![stays];
        while ctx.memory_blocks_used().device < 3 {
            live.push(ctx.create_texture(&desc).expect("texture"));
        }
        for texture in live {
            ctx.destroy_texture(texture);
        }
        assert_eq!(ctx.held_memory_blocks(), asked);
        assert_eq!(ctx.memory_reserved(), three);
    }

    /// Where there is no memory for a block of one type, those of another are
    /// still made; with one type of memory there are none of either.
    #[test]
    fn a_type_that_is_full_does_not_keep_others_from_being_made() {
        let Ok(mut ctx) = Validated::new(DevicePreference::Auto) else {
            return;
        };
        ctx.held.refuse = 1;
        let asked = HeldBlocks { device: 1, host: 1 };
        let held = ctx.hold_memory_blocks(asked).expect("held");
        let both = [held.device, held.host];
        if ctx.held.device_type == ctx.held.host_type {
            assert_eq!(both, [0, 0]);
            // A block both could have is held for one of them.
            let desc = TextureDescriptor::offscreen(Extent2D::new(64, 64), PixelFormat::Rgba8Unorm);
            let texture = ctx.create_texture(&desc).expect("texture");
            let one = HeldBlocks { device: 1, host: 0 };
            assert_eq!((ctx.held_memory_blocks(), ctx.memory_blocks()), (one, one));
            // And two with textures in them leave none for the other kind.
            let desc = TextureDescriptor::offscreen(Extent2D::new(1024, 1024), desc.format);
            let mut live = vec![texture];
            while ctx.memory_blocks_used().device < 2 {
                live.push(ctx.create_texture(&desc).expect("texture"));
            }
            assert_eq!(ctx.hold_memory_blocks(asked).expect("held"), asked);
            assert_eq!(ctx.memory_blocks(), HeldBlocks { device: 2, host: 0 });
            for texture in live {
                ctx.destroy_texture(texture);
            }
        } else {
            assert!(both == [0, 1] || both == [1, 0], "{held:?}");
        }
    }

    /// Memory another process is to have finds the room held blocks take, as
    /// many of them as it needs.
    #[cfg(feature = "dma-buf")]
    #[test]
    fn held_blocks_make_room_for_shared_memory() {
        let Ok(mut ctx) = Validated::new(DevicePreference::Auto) else {
            return;
        };
        let three = HeldBlocks { device: 3, host: 0 };
        assert_eq!(ctx.hold_memory_blocks(three).expect("held"), three);
        let of = ctx.held.device_type.expect("found");
        let left = std::cell::Cell::new(2);
        let short = vk::Result::ERROR_OUT_OF_DEVICE_MEMORY;
        let attempt = |_: &ash::Device| match left.replace(left.get() - 1) {
            0 => Ok(()),
            _ => Err(short),
        };
        assert_eq!(ctx.again_with_room(of, 1, attempt), Ok(()));
        assert_eq!(ctx.held_memory_blocks().device, 1);
        assert_eq!(
            ctx.again_with_room(of, 1 << 60, |_| Err::<(), _>(short)),
            Err(short)
        );
        assert_eq!(ctx.held_memory_blocks().device, 1);
    }

    /// A caller may ask for the same again in every frame, and a frame that
    /// needs one more than is held still has the last one's.
    #[test]
    fn asking_to_hold_again_costs_no_block() {
        let Ok(mut ctx) = Validated::new(DevicePreference::Auto) else {
            return;
        };
        let desc = TextureDescriptor::offscreen(Extent2D::new(1024, 1024), PixelFormat::Rgba8Unorm);
        let one = HeldBlocks { device: 1, host: 0 };
        let mut stays = vec![ctx.create_texture(&desc).expect("texture")];
        while ctx.memory_blocks_used().device < 2 {
            stays.push(ctx.create_texture(&desc).expect("texture"));
        }
        ctx.destroy_texture(stays.pop().expect("the second block's"));
        let asked = ctx.blocks_asked();
        for _ in 0..4 {
            assert_eq!(ctx.hold_memory_blocks(one).expect("held"), one);
            let frame = ctx.create_texture(&desc).expect("texture");
            ctx.destroy_texture(frame);
        }
        assert_eq!(ctx.blocks_asked(), asked);
        for texture in stays {
            ctx.destroy_texture(texture);
        }
    }

    /// With one kind of memory, blocks that held textures and then uploads are
    /// not two lots of them to hold.
    #[test]
    fn blocks_used_by_both_kinds_in_turn_are_counted_once() {
        let Ok(mut ctx) = Validated::new(DevicePreference::Auto) else {
            return;
        };
        let host = ctx.host_block;
        for (location, size) in [
            (MemoryLocation::GpuOnly, ctx.image_block),
            (MemoryLocation::CpuToGpu, host),
        ] {
            let whole: Vec<_> = (0..3)
                .map(|_| {
                    ctx.allocate(&gpu_allocator::vulkan::AllocationCreateDesc {
                        name: "a whole block",
                        requirements: vk::MemoryRequirements {
                            size,
                            alignment: 1,
                            memory_type_bits: !0,
                        },
                        location,
                        linear: true,
                        allocation_scheme:
                            gpu_allocator::vulkan::AllocationScheme::GpuAllocatorManaged,
                    })
                    .expect("a block")
                })
                .collect();
            for allocation in whole {
                ctx.free(allocation, location).expect("freed");
            }
        }
        let used = ctx.memory_blocks_used_peak();
        let same = ctx.held.device_type == ctx.held.host_type;
        assert_eq!((used.device, used.host), (3, if same { 0 } else { 3 }));
    }

    impl VulkanContext {
        /// How often the driver was asked for memory through the allocator.
        fn blocks_asked(&self) -> u32 {
            self.emptied.as_ref().expect("live").asked()
        }
    }
}
