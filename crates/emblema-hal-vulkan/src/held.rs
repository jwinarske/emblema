//! Memory blocks made ahead of need and kept while nothing is in them.
//!
//! The allocator makes a block when the first thing is placed in it and gives
//! it back when the last thing leaves, all but the last block of a memory
//! type. With small blocks that is a block made in whatever frame first needs
//! one, and a driver takes milliseconds over it: the longest draw as a
//! Flutter application loaded went from 3 to 7 ms to 19 to 21 ms on a
//! Raspberry Pi 5 with 16 MiB blocks, as fl-engine measured it (#554).
//!
//! The allocator has no way to be told to keep a block, so each held block
//! has a small allocation of this module's in it, a pin, which nothing is
//! ever bound to. A block with something in it is not given back.

use std::collections::HashMap;

use ash::vk;
use emblema_hal::{Error, HeldBlocks, Result};
use gpu_allocator::vulkan::{Allocation, AllocationCreateDesc, AllocationScheme};
use gpu_allocator::MemoryLocation;

use crate::device::VulkanContext;
use crate::resource::backend_err;

/// What a pin takes of its block: a 64th of the smallest block, and a
/// multiple of any granularity the allocator keeps between kinds of use.
/// Nothing is bound to it, so no alignment of a driver's applies.
const PIN: u64 = 64 << 10;

/// The most blocks of one kind that can be held: a bound on the work of a
/// call, not on memory. 64 blocks of the smallest size are 256 MiB and of
/// the largest 16 GiB, which a driver that overcommits may grant.
pub const MOST_HELD: u32 = 64;

/// The pins, by the kind of block each is in.
#[derive(Default)]
pub(crate) struct Held {
    device: Vec<Allocation>,
    host: Vec<Allocation>,
    /// What was last asked for, which a recovered context asks for again.
    asked: HeldBlocks,
    /// The blocks with something of the context's in them: the kind of the
    /// first thing placed in each since it was last empty, and how many
    /// things are in it now.
    occupied: HashMap<vk::DeviceMemory, (Kind, u32)>,
    /// The properties of the memory an upload's staging is placed in, once
    /// one has been: what a host block that can be held is made of.
    host_memory: Option<vk::MemoryPropertyFlags>,
    /// The most blocks of each kind there have been at once.
    most: HeldBlocks,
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
    /// Hold this many blocks of each kind: make the ones that are missing
    /// now, and keep them when nothing is in them, so that what a later
    /// frame places in a block finds one made. Returns what is held after.
    ///
    /// Call it once the context is made, with what
    /// [`Self::memory_blocks_peak`] said at the end of an earlier run.
    /// Asking for fewer than are held lets the rest go, each when it is next
    /// empty; asking for none holds nothing. The last block of a memory type
    /// is kept all the same, and for a while one more with nothing in it.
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
    /// - an upload within 64 KiB of a block's size or over it, and whatever
    ///   fills a block to within 64 KiB, since each held block has 64 KiB
    ///   nothing else can use;
    /// - a readback, on a device that places what the host reads in memory
    ///   of another type than what it writes (RADV does);
    /// - whatever is beyond the count.
    ///
    /// A held block is memory taken from the driver whether or not anything
    /// is in it: [`Self::memory_reserved`] counts it, and
    /// [`Self::memory_used`] does not count the 64 KiB that keeps it. Blocks
    /// beyond the count are made when they are needed and not kept for long
    /// once they empty. Each count is
    /// held to [`MOST_HELD`]. Where the driver has no memory for a block, the
    /// buffers kept for later draws are given back, as for any allocation;
    /// where that is not enough fewer are held, which is what is returned. It
    /// is an error only where the device is lost or cannot say where a texture
    /// or a buffer may be placed.
    ///
    /// On a context with textures live, a block they are in may be one of
    /// those held, and the call can take more memory while it runs than it
    /// ends with, which [`Self::memory_reserved_peak`] then shows.
    pub fn hold_memory_blocks(&mut self, blocks: HeldBlocks) -> Result<HeldBlocks> {
        if self.is_lost() {
            return Err(Error::DeviceLost);
        }
        self.held.asked = blocks;
        for (kind, wanted) in [(Kind::Device, blocks.device), (Kind::Host, blocks.host)] {
            let wanted = wanted.min(MOST_HELD) as usize;
            while self.pins(kind).len() > wanted {
                if let Some(pin) = self.pins(kind).pop() {
                    let _ = self.allocator_mut().free(pin);
                }
            }
            if self.pins(kind).len() < wanted {
                self.hold_more(kind, wanted)?;
            }
        }
        // A block no longer held is still one of the kind of what is in it,
        // which may be the other kind than it was held as.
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

    /// How many blocks of each kind are held; see
    /// [`Self::hold_memory_blocks`].
    pub fn held_memory_blocks(&self) -> HeldBlocks {
        HeldBlocks {
            device: self.held.device.len() as u32,
            host: self.held.host.len() as u32,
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
        let mut blocks = self.held_memory_blocks();
        for (memory, (kind, _)) in &self.held.occupied {
            if !self.is_pinned(*memory) {
                match kind {
                    Kind::Device => blocks.device += 1,
                    Kind::Host => blocks.host += 1,
                    Kind::Readback => {}
                }
            }
        }
        blocks
    }

    /// The most [`Self::memory_blocks`] has been of each kind since the
    /// context was made or last recovered: what to pass to
    /// [`Self::hold_memory_blocks`] on a later run. The two counts are each
    /// the most of its kind, which may not have been at the same moment.
    ///
    /// Held blocks are in it, so a run that holds what the last one said
    /// never says fewer. It can say one more: each held block has 64 KiB
    /// less room than one not held, so a load that filled its blocks to
    /// within that needs another, which this then counts and the run after
    /// holds. A run in which [`Self::memory_reserved_peak`] is what
    /// [`Self::memory_reserved`] was once the blocks were held made none.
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
        let entry = self.held.occupied.entry(memory).or_insert((kind, 0));
        // A block is one more to count when its first thing is placed, or
        // the first that makes it more than a readback's.
        let more = kind != Kind::Readback && (entry.1 == 0 || entry.0 == Kind::Readback);
        if entry.0 == Kind::Readback {
            entry.0 = kind;
        }
        entry.1 += 1;
        if more {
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
        let now = self.memory_blocks();
        let most = &mut self.held.most;
        most.device = most.device.max(now.device);
        most.host = most.host.max(now.host);
    }

    /// Lets every held block go, before the allocator does.
    pub(crate) fn release_held_blocks(&mut self) {
        let device = std::mem::take(&mut self.held.device);
        let host = std::mem::take(&mut self.held.host);
        self.held.asked = HeldBlocks::default();
        if self.allocator.is_none() {
            return;
        }
        for pin in device.into_iter().chain(host) {
            let _ = self.allocator_mut().free(pin);
        }
    }

    fn pins(&mut self, kind: Kind) -> &mut Vec<Allocation> {
        match kind {
            Kind::Device => &mut self.held.device,
            Kind::Host | Kind::Readback => &mut self.held.host,
        }
    }

    /// Whether a pin of either kind is already in the block `memory` is.
    fn is_pinned(&self, memory: vk::DeviceMemory) -> bool {
        let mut pins = self.held.device.iter().chain(&self.held.host);
        // SAFETY: the handle is only compared, never used.
        pins.any(|pin| unsafe { pin.memory() } == memory)
    }

    /// Pins blocks of `kind` until `wanted` are, or the driver has no more.
    ///
    /// A pin goes where the allocator puts it, which is a block with room
    /// before a new one. So each new block is made by first asking for all
    /// of a block but a pin's worth, which only an empty block has, and the
    /// pin then lands in what is left of that block or of another. Either
    /// way it is in a block, and one not yet pinned is one more held. The
    /// large allocations are given back when the pins are in.
    fn hold_more(&mut self, kind: Kind, wanted: usize) -> Result<()> {
        let (bits, location, linear, block) = match kind {
            Kind::Device => (
                self.texture_memory_types()?,
                MemoryLocation::GpuOnly,
                false,
                self.image_block,
            ),
            Kind::Host | Kind::Readback => (
                self.staging_memory_types()?,
                MemoryLocation::CpuToGpu,
                true,
                self.host_block,
            ),
        };
        let desc = |size: u64, name: &'static str| AllocationCreateDesc {
            name,
            requirements: vk::MemoryRequirements {
                size,
                alignment: PIN,
                memory_type_bits: bits,
            },
            location,
            linear,
            allocation_scheme: AllocationScheme::GpuAllocatorManaged,
        };
        let mut fillers = Vec::new();
        let mut gave_back = false;
        // Each turn pins a block or stops, but for a turn whose pin landed
        // in a block already pinned. On a context just made there are none.
        // Later, a pinned block with room and an empty place below it in the
        // allocator's list takes the pin while the filler makes a block, and
        // the turn is spent: the filler stays until the end, so the call
        // holds more than it ends with, and past the bound holds fewer than
        // asked.
        let turns = wanted + 2 * MOST_HELD as usize + 2;
        for _ in 0..turns {
            if self.pins(kind).len() >= wanted {
                break;
            }
            let Some(filler) = self.make_filler(&desc(block - PIN, "held block")) else {
                // Once, and what is kept for later draws may be the room.
                if std::mem::replace(&mut gave_back, true) || !self.give_back_idle() {
                    break;
                }
                continue;
            };
            fillers.push(filler);
            let Ok(pin) = self.allocator_mut().allocate(&desc(PIN, "held block pin")) else {
                break;
            };
            // SAFETY: the handle is only compared, never used.
            if self.is_pinned(unsafe { pin.memory() }) {
                let _ = self.allocator_mut().free(pin);
            } else {
                self.pins(kind).push(pin);
            }
        }
        // Before the fillers go: what was taken while the blocks were made is
        // the most reserved, as for any allocation.
        self.reserved_peak = self.reserved_peak.max(self.memory_reserved());
        self.raise_most();
        for filler in fillers {
            let _ = self.allocator_mut().free(filler);
        }
        Ok(())
    }

    /// What makes [`Self::hold_more`] a block, where there is memory for one.
    fn make_filler(&mut self, desc: &AllocationCreateDesc<'_>) -> Option<Allocation> {
        #[cfg(test)]
        if self.held.refuse > 0 {
            self.held.refuse -= 1;
            return None;
        }
        self.allocator_mut().allocate(desc).ok()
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
            .size(PIN)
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
        for (refuse, host) in [(1, 1), (2, 0)] {
            ctx.hold_memory_blocks(HeldBlocks::default()).expect("none");
            ctx.read_texture(&mut texture).expect("read");
            assert_ne!(ctx.kept_readback_bytes(), 0);
            ctx.held.refuse = refuse;
            let asked = HeldBlocks { device: 0, host: 1 };
            let held = ctx.hold_memory_blocks(asked).expect("held");
            assert_eq!((held.host, ctx.held.refuse), (host, 0));
            assert_eq!(ctx.kept_readback_bytes(), 0);
        }
        ctx.destroy_texture(texture);
    }
}
