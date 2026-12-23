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
}

/// One of the two kinds of block.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Kind {
    Device,
    Host,
}

impl VulkanContext {
    /// Hold this many blocks of each kind: make the ones that are missing
    /// now, and keep them when nothing is in them, so that what a later
    /// frame places in a block finds one made. Returns what is held after.
    ///
    /// Call it once the context is made, with the blocks an earlier run
    /// ended with. [`Self::memory_peak`] over the block size is more than
    /// that where images had memory of their own, which it counts too.
    /// Asking for fewer than are held lets the rest go, each when it is next
    /// empty; asking for none holds nothing, and the allocator still keeps
    /// the last block of a memory type, as it always has.
    ///
    /// A device block is one a texture is placed in and a host block one an
    /// upload's staging and a frame's buffers are. On a device with one kind
    /// of memory the two are blocks of the same memory, and the counts add.
    ///
    /// What still takes memory from the driver in a frame, held blocks or
    /// not:
    ///
    /// - an image larger than half a block, which is given memory of its
    ///   own: a 1920x1080 target with 16 MiB blocks is one;
    /// - an upload within 64 KiB of a block's size or over it, since each
    ///   held block has 64 KiB nothing else can use;
    /// - a readback, on a device that places what the host reads in memory
    ///   of another type than what it writes (RADV does);
    /// - whatever is beyond the count.
    ///
    /// A held block is memory taken from the driver whether or not anything
    /// is in it: [`Self::memory_reserved`] counts it, and
    /// [`Self::memory_used`] does not count the 64 KiB that keeps it. Blocks
    /// beyond the count are made and given back as before. Each count is
    /// held to [`MOST_HELD`]. Where the driver has no memory for a block,
    /// fewer are held, which is what is returned; it is an error only where
    /// the device is lost or cannot say where a texture or a buffer may be
    /// placed.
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

    /// Lets every held block go, before the allocator does.
    pub(crate) fn release_held_blocks(&mut self) {
        let held = std::mem::take(&mut self.held);
        if self.allocator.is_none() {
            return;
        }
        for pin in held.device.into_iter().chain(held.host) {
            let _ = self.allocator_mut().free(pin);
        }
    }

    fn pins(&mut self, kind: Kind) -> &mut Vec<Allocation> {
        match kind {
            Kind::Device => &mut self.held.device,
            Kind::Host => &mut self.held.host,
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
            Kind::Host => (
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
            let filler = self
                .allocator_mut()
                .allocate(&desc(block - PIN, "held block"));
            let Ok(filler) = filler else { break };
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
        for filler in fillers {
            let _ = self.allocator_mut().free(filler);
        }
        Ok(())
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
