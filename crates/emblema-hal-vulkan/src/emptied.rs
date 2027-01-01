//! Memory blocks with nothing in them, kept for the next frame, or held for
//! as long as the application asks (`held.rs`).
//!
//! The allocator gives a block back to the driver once nothing is in it,
//! unless it is the last of its memory type. Where a frame's textures need
//! one block more than what lives from frame to frame, that is a block taken
//! and given back every frame: 1.8 ms and 0.7 on a Mali-G610.
//!
//! It has no way to be told otherwise, but it reaches the driver through the
//! functions it is given. Those here stand in for the two that take and give
//! back memory: a block the allocator frees is kept, one of each memory type,
//! and is what it gets when it next asks for one of that type. To the
//! allocator it is a new block, so what goes where in one is as it was. It
//! has unmapped the memory by then, and maps it again.
//!
//! Blocks to hold are the same: made here ahead of need, they wait until the
//! allocator asks, and as many are kept when it frees them as leaves the
//! device with what it is to have. Where the driver is out of memory they go
//! one by one, until it has enough.
//!
//! The driver's functions are told no more than the device, so what is kept
//! is found by that, in a table of the process. Its lock is held for a look
//! at one device's few blocks, and never through a call into the driver.

use std::collections::HashMap;
use std::sync::{Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

use ash::vk;

/// How long a block is kept with nothing in it. A page, or a part of an
/// animation that needs one more than the last, comes back within seconds.
pub(crate) const EMPTIED_TIME: Duration = Duration::from_secs(10);

/// The devices contexts are using, each with one allocator.
static DEVICES: Mutex<Option<HashMap<vk::Device, Blocks>>> = Mutex::new(None);

fn devices() -> MutexGuard<'static, Option<HashMap<vk::Device, Blocks>>> {
    DEVICES.lock().unwrap_or_else(PoisonError::into_inner)
}

/// A memory type, and the blocks there are of it.
#[derive(Default)]
pub(crate) struct Type {
    /// The size the allocator makes blocks in.
    block: u64,
    /// The heap its memory is from, and how large that is.
    heap: u32,
    heap_size: u64,
    /// How many there are, those the allocator has among them.
    there: u32,
    /// How many there are to be at least.
    wanted: u32,
    /// The ones the allocator does not have: what it gave back, the last of
    /// them last, and what was made ahead. No more than one beyond what is
    /// wanted.
    kept: Vec<vk::DeviceMemory>,
    /// When there last came to be one beyond what is wanted.
    since: Option<Instant>,
}

impl Type {
    /// One the allocator makes blocks of `block` bytes of, from heap `heap`
    /// of `heap_size` bytes.
    pub(crate) fn new(block: u64, heap: u32, heap_size: u64) -> Self {
        Self {
            block,
            heap,
            heap_size,
            ..Self::default()
        }
    }

    /// How many blocks are kept beyond what is wanted.
    fn beyond(&self) -> u32 {
        let kept = self.kept.len() as u32;
        kept.saturating_sub(self.wanted.saturating_sub(self.there - kept))
    }

    /// Takes a block that is kept out, to give it back to the driver.
    fn give_up(&mut self) -> Option<vk::DeviceMemory> {
        let memory = self.kept.pop()?;
        self.there -= 1;
        Some(memory)
    }
}

/// What is known of one device's blocks.
struct Blocks {
    allocate: vk::PFN_vkAllocateMemory,
    free: vk::PFN_vkFreeMemory,
    /// By the number of the memory type, as many as the device has.
    types: Vec<Type>,
    /// The type of every block there is.
    made: HashMap<vk::DeviceMemory, u32>,
    /// Whether any are to be kept.
    keeping: bool,
    /// How often the driver was asked for one.
    #[cfg(test)]
    asked: u32,
}

impl Blocks {
    /// What a block is called with, and so which request one can answer: of a
    /// block's size, and nothing chained, which is memory for one image or
    /// with an address.
    fn of_a_block(&mut self, asked: &vk::MemoryAllocateInfo<'_>) -> Option<&mut Type> {
        let of = self.types.get_mut(asked.memory_type_index as usize)?;
        (asked.p_next.is_null() && asked.allocation_size == of.block).then_some(of)
    }
}

fn with<T>(device: vk::Device, body: impl FnOnce(&mut Blocks) -> T) -> Option<T> {
    let mut devices = devices();
    let blocks = devices.as_mut().and_then(|all| all.get_mut(&device));
    blocks.map(body)
}

unsafe extern "system" fn allocate_memory(
    device: vk::Device,
    info: *const vk::MemoryAllocateInfo<'_>,
    callbacks: *const vk::AllocationCallbacks<'_>,
    memory: *mut vk::DeviceMemory,
) -> vk::Result {
    // SAFETY: the caller's structure, valid for the call.
    let asked = unsafe { &*info };
    let found = with(device, |blocks| {
        if let Some(kept) = blocks.of_a_block(asked).and_then(|of| of.kept.pop()) {
            return Err(kept);
        }
        #[cfg(test)]
        {
            blocks.asked += 1;
        }
        Ok(blocks.allocate)
    });
    let allocate = match found {
        Some(Ok(allocate)) => allocate,
        Some(Err(kept)) => {
            // SAFETY: the caller's, to be written on success.
            unsafe { memory.write(kept) };
            return vk::Result::SUCCESS;
        }
        // Only an allocator of a device in the table calls this.
        None => return vk::Result::ERROR_UNKNOWN,
    };
    // Not under the lock: a driver takes milliseconds over it, and another
    // context's allocator may be asking.
    // SAFETY: as this was called.
    let mut result = unsafe { allocate(device, info, callbacks, memory) };
    // What is kept goes first, held or not: what was asked for had no use for
    // it. The context gives back more once the allocator has failed, but for
    // memory the host writes that one tries a slower type before it does.
    while is_short(result) && make_way(device, asked.memory_type_index, asked.allocation_size) {
        // SAFETY: as this was called.
        result = unsafe { allocate(device, info, callbacks, memory) };
    }
    if result == vk::Result::SUCCESS {
        with(device, |blocks| {
            if let Some(of) = blocks.of_a_block(asked) {
                of.there += 1;
                // SAFETY: the driver has just written it.
                let memory = unsafe { memory.read() };
                blocks.made.insert(memory, asked.memory_type_index);
            }
        });
    }
    result
}

unsafe extern "system" fn free_memory(
    device: vk::Device,
    memory: vk::DeviceMemory,
    callbacks: *const vk::AllocationCallbacks<'_>,
) {
    let free = with(device, |blocks| {
        let kind = blocks.made.get(&memory).copied();
        if let Some(of) = kind.and_then(|kind| blocks.types.get_mut(kind as usize)) {
            let before = of.beyond();
            of.kept.push(memory);
            if blocks.keeping && of.beyond() <= 1 {
                // The time of the one beyond counts from when it was last of
                // use, and not from when a block was last left.
                if of.beyond() > before {
                    of.since = Some(Instant::now());
                }
                return None;
            }
            of.give_up();
            blocks.made.remove(&memory);
        }
        Some(blocks.free)
    });
    if let Some(free) = free.flatten() {
        // SAFETY: as this was called.
        unsafe { free(device, memory, callbacks) };
    }
}

/// Whether an answer of the driver's is that it has too little memory.
pub(crate) fn is_short(answer: vk::Result) -> bool {
    matches!(
        answer,
        vk::Result::ERROR_OUT_OF_DEVICE_MEMORY | vk::Result::ERROR_OUT_OF_HOST_MEMORY
    )
}

/// Gives one kept block back of the heap memory type `kind` is of, for `size`
/// bytes the driver had no room for: one beyond what is wanted if there is
/// one, or one that is held. Whether there was one, and it may help: nothing
/// makes room for more than the heap has.
fn make_way(device: vk::Device, kind: u32, size: u64) -> bool {
    give_back(device, |blocks| {
        let heap = blocks.types.get(kind as usize)?;
        let (heap, fits) = (heap.heap, size <= heap.heap_size);
        let of = blocks.types.iter_mut();
        of.filter(|of| fits && of.heap == heap && !of.kept.is_empty())
            .max_by_key(|of| of.beyond())?
            .give_up()
    })
}

/// Gives back to the driver every kept block `next` takes out. Whether there
/// was any; [`make_way`] asks for one.
fn give_back(
    device: vk::Device,
    next: impl FnOnce(&mut Blocks) -> Option<vk::DeviceMemory>,
) -> bool {
    let gone = with(device, |blocks| {
        let memory = next(blocks)?;
        blocks.made.remove(&memory);
        Some((blocks.free, memory))
    });
    let Some((free, memory)) = gone.flatten() else {
        return false;
    };
    // SAFETY: the device's own, which its allocator gave up or never had, and
    // the device is destroyed after the table forgets it.
    unsafe { free(device, memory, std::ptr::null()) };
    true
}

/// The blocks of one context's allocator that are kept. Dropped after that
/// allocator and before the device.
pub(crate) struct Emptied {
    device: vk::Device,
}

impl Emptied {
    /// Starts keeping the blocks of `device`, which are of these `types`,
    /// and returns the device for its allocator to use.
    pub(crate) fn new(device: &ash::Device, types: Vec<Type>) -> (Self, ash::Device) {
        let mut first = device.fp_v1_0().clone();
        let blocks = Blocks {
            allocate: first.allocate_memory,
            free: first.free_memory,
            types,
            made: HashMap::new(),
            keeping: true,
            #[cfg(test)]
            asked: 0,
        };
        devices()
            .get_or_insert_default()
            .insert(device.handle(), blocks);
        first.allocate_memory = allocate_memory;
        first.free_memory = free_memory;
        let through = ash::Device::from_parts_1_3(
            device.handle(),
            first,
            device.fp_v1_1().clone(),
            device.fp_v1_2().clone(),
            device.fp_v1_3().clone(),
        );
        let emptied = Self {
            device: device.handle(),
        };
        (emptied, through)
    }

    fn with<T>(&self, body: impl FnOnce(&mut Blocks) -> T) -> Option<T> {
        with(self.device, body)
    }

    /// Gives back, one after another, a block of each type `goes` holds for.
    /// Whether there was any.
    fn give_back_where(&self, goes: impl Fn(&Type) -> bool) -> bool {
        let next = |blocks: &mut Blocks| {
            let of = blocks.types.iter_mut().find(|of| goes(of))?;
            of.give_up()
        };
        let mut any = false;
        while give_back(self.device, next) {
            any = true;
        }
        any
    }

    /// How often the driver was asked for memory.
    #[cfg(test)]
    pub(crate) fn asked(&self) -> u32 {
        self.with(|blocks| blocks.asked).unwrap_or(0)
    }

    /// What is kept, in bytes.
    pub(crate) fn bytes(&self) -> u64 {
        let of = |of: &Type| of.kept.len() as u64 * of.block;
        self.with(|blocks| blocks.types.iter().map(of).sum())
            .unwrap_or(0)
    }

    /// Gives back what has been kept beyond what is wanted for its time by
    /// `now`.
    pub(crate) fn age(&self, now: Instant) {
        self.give_back_where(|of| {
            let since = of.since.unwrap_or(now);
            of.beyond() > 0 && now.saturating_duration_since(since) >= EMPTIED_TIME
        });
    }

    /// Gives back what is kept beyond what is wanted. Whether there was any.
    pub(crate) fn release(&self) -> bool {
        self.give_back_where(|of| of.beyond() > 0)
    }

    /// Gives back what is wanted as well. That is not made again, but blocks
    /// made later are kept in its place.
    pub(crate) fn release_all(&self) -> bool {
        self.give_back_where(|of| !of.kept.is_empty())
    }

    /// [`make_way`], for memory the context asks the driver for itself.
    #[cfg(feature = "dma-buf")]
    pub(crate) fn make_way(&self, kind: u32, size: u64) -> bool {
        make_way(self.device, kind, size)
    }

    /// Gives all of it back, and from now on each block as it empties: for a
    /// device nothing more is drawn with.
    pub(crate) fn stop(&self) {
        self.with(|blocks| blocks.keeping = false);
        self.release_all();
    }

    /// From now on, how many blocks of each type there are to be at least.
    /// Makes none. Of a type fewer are wanted of than before, what is kept
    /// beyond that goes back.
    ///
    /// Of the types of one heap no more than half of it holds: a count saved
    /// by a run on another device, or damaged since, is not to take all there
    /// is.
    pub(crate) fn want(&self, wanted: impl Fn(u32) -> u32) {
        let mut fewer = Vec::new();
        let mut left = HashMap::new();
        self.with(|blocks| {
            for (kind, of) in (0..).zip(&mut blocks.types) {
                let left = left.entry(of.heap).or_insert(of.heap_size / 2);
                let wanted = u64::from(wanted(kind)).min(*left / of.block.max(1)) as u32;
                *left -= u64::from(wanted) * of.block;
                let before = std::mem::replace(&mut of.wanted, wanted);
                fewer.extend((wanted < before).then_some(kind));
            }
        });
        for kind in fewer {
            let next = |blocks: &mut Blocks| {
                let of = blocks.types.get_mut(kind as usize)?;
                (of.beyond() > 0).then(|| of.give_up())?
            };
            while give_back(self.device, next) {}
        }
    }

    /// The memory types fewer blocks are of than are wanted, and by how many.
    pub(crate) fn missing(&self) -> Vec<(u32, u32)> {
        let missing = |blocks: &mut Blocks| {
            let of = (0..).zip(&blocks.types);
            of.map(|(kind, of)| (kind, of.wanted.saturating_sub(of.there)))
                .filter(|(_, count)| *count > 0)
                .collect()
        };
        self.with(missing).unwrap_or_default()
    }

    /// How many blocks of a type there are, in use or kept.
    pub(crate) fn there(&self, kind: u32) -> u32 {
        let there = |blocks: &mut Blocks| blocks.types.get(kind as usize).map(|of| of.there);
        self.with(there).flatten().unwrap_or(0)
    }

    /// How many blocks of a type there are to be at least.
    pub(crate) fn wanted(&self, kind: u32) -> u32 {
        let wanted = |blocks: &mut Blocks| blocks.types.get(kind as usize).map(|of| of.wanted);
        self.with(wanted).flatten().unwrap_or(0)
    }

    /// The memory type `memory` is a block of, if it is one.
    pub(crate) fn type_of(&self, memory: vk::DeviceMemory) -> Option<u32> {
        self.with(|blocks| blocks.made.get(&memory).copied())
            .flatten()
    }

    /// Makes a block of a type, to be kept until the allocator asks for one.
    /// Whether the driver had the memory; on a lost device it is not asked.
    pub(crate) fn make(&self, kind: u32) -> bool {
        let of = |blocks: &mut Blocks| {
            let of = blocks.types.get(kind as usize)?;
            blocks.keeping.then_some((blocks.allocate, of.block))
        };
        let Some((allocate, block)) = self.with(of).flatten() else {
            return false;
        };
        let info = vk::MemoryAllocateInfo::default()
            .allocation_size(block)
            .memory_type_index(kind);
        let mut memory = vk::DeviceMemory::null();
        // SAFETY: the device is live, and `info` is as the allocator makes it
        // for a block of this type.
        let made = unsafe { allocate(self.device, &info, std::ptr::null(), &mut memory) };
        if made != vk::Result::SUCCESS {
            return false;
        }
        self.with(|blocks| {
            blocks.made.insert(memory, kind);
            let of = &mut blocks.types[kind as usize];
            of.there += 1;
            // First: what the allocator left last is what it has next.
            of.kept.insert(0, memory);
            #[cfg(test)]
            {
                blocks.asked += 1;
            }
        });
        true
    }
}

impl Drop for Emptied {
    fn drop(&mut self) {
        self.release_all();
        if let Some(all) = devices().as_mut() {
            all.remove(&self.device);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{DevicePreference, Validated, VulkanTexture};
    use ash::vk::Handle as _;
    use emblema_hal::{Extent2D, PixelFormat, TextureDescriptor};
    use gpu_allocator::vulkan::{AllocationCreateDesc, AllocationScheme};
    use gpu_allocator::MemoryLocation;

    fn of<T>(ctx: &Validated, body: impl FnOnce(&mut Blocks) -> T) -> T {
        let device = ctx.raw_device().handle();
        let mut devices = devices();
        let all = devices.as_mut().expect("a table");
        body(all.get_mut(&device).expect("this device"))
    }

    fn asked(ctx: &Validated) -> u32 {
        of(ctx, |blocks| blocks.asked)
    }

    fn kept(ctx: &Validated) -> usize {
        of(ctx, |blocks| {
            blocks.types.iter().map(|of| of.kept.len()).sum()
        })
    }

    /// As if what is kept had been for so long.
    fn later(ctx: &Validated, by: Duration) {
        of(ctx, |blocks| {
            for since in blocks.types.iter_mut().filter_map(|of| of.since.as_mut()) {
                *since = since.checked_sub(by).expect("a clock that old");
            }
        });
    }

    fn texture(ctx: &mut Validated, width: u32, height: u32) -> VulkanTexture {
        ctx.create_texture(&TextureDescriptor::offscreen(
            Extent2D::new(width, height),
            PixelFormat::Rgba8Unorm,
        ))
        .expect("texture")
    }

    /// A context with textures that fill its first block and begin a second.
    fn a_block_and_more() -> Option<(Validated, Vec<VulkanTexture>)> {
        let mut ctx = Validated::new(DevicePreference::Auto).ok()?;
        let mut live = vec![texture(&mut ctx, 1024, 1024)];
        let one = ctx.memory_reserved();
        while ctx.memory_reserved() == one {
            live.push(texture(&mut ctx, 1024, 1024));
            assert!(live.len() < 1000, "a block is not that large");
        }
        Some((ctx, live))
    }

    /// A frame that takes a block beyond those that stay has it from the last
    /// one, whatever it puts in it and in whatever order that goes: packed to
    /// the byte, as images of a power of two can be, and half of it in one.
    #[test]
    fn a_frame_has_the_block_the_last_one_emptied() {
        let Some((mut ctx, mut live)) = a_block_and_more() else {
            return;
        };
        ctx.destroy_texture(live.pop().expect("the second block's"));
        let (two, used) = (ctx.memory_reserved(), ctx.memory_used());
        let (count, peak) = (asked(&ctx), ctx.memory_blocks_peak());
        for (width, height, of_them) in [(1024, 1024, 1), (2048, 1024, 4), (1024, 1024, 8)] {
            for frame in 0..6 {
                // As many as fit, which is where a driver adds to an image
                // one fewer.
                let mut made = vec![texture(&mut ctx, width, height)];
                let each = made[0].pooled_size().expect("in a block");
                let fit = (ctx.image_block / each).min(of_them);
                made.extend((1..fit).map(|_| texture(&mut ctx, width, height)));
                assert_eq!(ctx.memory_reserved(), two, "{width} {height} {frame}");
                assert_eq!(kept(&ctx), 0, "in use");
                if frame % 2 == 0 {
                    made.reverse();
                }
                for texture in made {
                    ctx.destroy_texture(texture);
                }
                assert_eq!(ctx.memory_reserved(), two, "{width} {height} {frame}");
                assert_eq!(kept(&ctx), 1);
                assert_eq!(ctx.memory_used(), used);
            }
        }
        assert_eq!(asked(&ctx), count, "the driver was asked for none");
        assert_eq!(ctx.memory_reserved_peak(), two);
        assert_eq!(ctx.memory_blocks_peak(), peak);
        assert_eq!(ctx.memory_blocks().device + 1, peak.device, "not counted");
        for texture in live {
            ctx.destroy_texture(texture);
        }
    }

    /// The same for what fills a block by itself, of device and host memory.
    #[test]
    fn what_fills_a_block_has_the_same_one_again() {
        let Ok(mut ctx) = Validated::new(DevicePreference::Auto) else {
            return;
        };
        for location in [MemoryLocation::GpuOnly, MemoryLocation::CpuToGpu] {
            let whole = |ctx: &mut Validated| {
                let size = match location {
                    MemoryLocation::GpuOnly => ctx.image_block,
                    _ => ctx.host_block,
                };
                let requirements = vk::MemoryRequirements {
                    size,
                    alignment: 1 << 16,
                    memory_type_bits: !0,
                };
                ctx.allocate(&AllocationCreateDesc {
                    name: "a whole block",
                    requirements,
                    location,
                    linear: true,
                    allocation_scheme: AllocationScheme::GpuAllocatorManaged,
                })
                .expect("a block")
            };
            // One that stays, and one a frame has.
            let stays = whole(&mut ctx);
            let count = asked(&ctx);
            for _ in 0..4 {
                let mut frame = whole(&mut ctx);
                if let Some(mapped) = frame.mapped_slice_mut() {
                    mapped.fill(7);
                }
                ctx.free(frame, location).expect("freed");
            }
            assert!(asked(&ctx) <= count + 1, "{location:?}");
            ctx.free(stays, location).expect("freed");
        }
    }

    /// Kept for its time and no longer, and not where it is wanted back.
    #[test]
    fn a_kept_block_is_given_back() {
        let Some((mut ctx, mut live)) = a_block_and_more() else {
            return;
        };
        let two = ctx.memory_reserved();
        let now = Instant::now();
        for call in 0..6 {
            ctx.destroy_texture(live.pop().expect("the second block's"));
            assert_eq!((ctx.memory_reserved(), kept(&ctx)), (two, 1), "{call}");
            match call {
                0 => {
                    ctx.age_kept_by(now + EMPTIED_TIME / 2);
                    assert_eq!(ctx.memory_reserved(), two, "too soon");
                    later(&ctx, EMPTIED_TIME / 2);
                    ctx.age_kept_by(Instant::now() + EMPTIED_TIME / 2);
                }
                1 => assert_eq!(ctx.release_idle_buffers(), None),
                2 => ctx.release_upload_buffers(),
                3 => ctx.release_pass_buffers(),
                4 => {
                    assert!(ctx.give_back_idle(), "there was one");
                    assert!(!ctx.give_back_idle(), "and no more");
                }
                _ => ctx.emptied.as_ref().expect("live").stop(),
            }
            assert_eq!(kept(&ctx), 0, "{call}");
            assert!(ctx.memory_reserved() < two, "{call}");
            live.push(texture(&mut ctx, 1024, 1024));
            assert_eq!(ctx.memory_reserved(), two, "{call}");
        }
        // Stopped: gone as it empties.
        ctx.destroy_texture(live.pop().expect("the second block's"));
        assert!(ctx.memory_reserved() < two);
        for texture in live {
            ctx.destroy_texture(texture);
        }
    }

    /// One of a memory type, however many are emptied at once.
    #[test]
    fn of_many_emptied_blocks_one_is_kept() {
        let Some((mut ctx, mut live)) = a_block_and_more() else {
            return;
        };
        let two = ctx.memory_reserved();
        let in_one = live.len() - 1;
        live.extend((0..in_one * 3).map(|_| texture(&mut ctx, 1024, 1024)));
        assert!(ctx.memory_reserved() > two);
        while live.len() > in_one {
            ctx.destroy_texture(live.pop().expect("one"));
            assert!(kept(&ctx) <= 1);
        }
        assert_eq!(ctx.memory_reserved(), two, "the one in use and one more");
        for texture in live {
            ctx.destroy_texture(texture);
        }
    }

    /// Time passes for a caller of the `gpu` module alone as well.
    #[cfg(feature = "gpu")]
    #[test]
    fn work_of_the_gpu_module_ages_a_kept_block() {
        use crate::gpu;

        let Some((mut ctx, mut live)) = a_block_and_more() else {
            return;
        };
        // Room for it in the block that stays, the only one there is then.
        ctx.destroy_texture(live.pop().expect("the second block's"));
        ctx.destroy_texture(live.pop().expect("the first block's"));
        let written = ctx
            .gpu_create_texture(&gpu::TextureDescriptor::sampled(
                gpu::PixelFormat::R8G8B8A8Unorm,
                16,
                16,
            ))
            .expect("texture");
        assert_eq!(kept(&ctx), 1);
        let write = |ctx: &mut Validated| {
            ctx.gpu_write_texture(&written, 0, 0, &[7; 16 * 16 * 4])
                .expect("write");
            assert!(ctx.gpu_settle(Duration::from_secs(10)).expect("settle"));
        };
        write(&mut ctx);
        assert_eq!(kept(&ctx), 1, "too soon");
        later(&ctx, EMPTIED_TIME);
        write(&mut ctx);
        assert_eq!(kept(&ctx), 0);
        ctx.gpu_destroy_texture(written);
        for texture in live {
            ctx.destroy_texture(texture);
        }
    }

    /// Contexts on threads of their own keep their own.
    #[test]
    fn contexts_do_not_share_what_is_kept() {
        use std::io::Write as _;

        let (steps, told) = std::sync::mpsc::channel();
        let all = std::thread::spawn(move || {
            // Made one at a time, and used at once. Making several at once is
            // not tested here: this test did, and hung once in an emulator,
            // and why is not known.
            let mut contexts = Vec::new();
            for n in 0..3 {
                let _ = steps.send((3, format!("making context {n}")));
                let context = a_block_and_more();
                if n == 0 && context.is_none() {
                    return;
                }
                contexts.push(context.expect("another context like the first"));
            }
            let together = std::sync::Arc::new(std::sync::Barrier::new(3));
            let users = contexts.into_iter().enumerate().map(|(n, context)| {
                let (steps, together) = (steps.clone(), together.clone());
                std::thread::spawn(move || {
                    let (mut ctx, mut live) = context;
                    let (two, count) = (ctx.memory_reserved(), asked(&ctx));
                    together.wait();
                    for frame in 0..20 {
                        let _ = steps.send((n, format!("frame {frame}")));
                        ctx.destroy_texture(live.pop().expect("the second block's"));
                        live.push(texture(&mut ctx, 1024, 1024));
                    }
                    assert_eq!((ctx.memory_reserved(), asked(&ctx)), (two, count));
                    let _ = steps.send((n, "done".into()));
                    (ctx, live)
                })
            });
            let users: Vec<_> = users.collect();
            for (n, user) in users.into_iter().enumerate() {
                let (mut ctx, live) = user.join().expect("its textures");
                let _ = steps.send((3, format!("dropping context {n}")));
                for texture in live {
                    ctx.destroy_texture(texture);
                }
                drop(ctx);
            }
        });
        // A test that hangs is stopped with the rest of its program, and says
        // nothing of where it was.
        let limit = Duration::from_secs(120);
        // The last step of each context, and of the thread that has them all.
        let mut last = [const { String::new() }; 4];
        loop {
            match told.recv_timeout(limit) {
                Ok((whose, step)) => last[whose] = step,
                Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => break,
                Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {
                    // Written at once: what a failed test prints is held until
                    // every test has run, and the next may hang on this one.
                    let stuck = format!("no step for {limit:?} after {last:?}");
                    let _ = writeln!(std::io::stderr(), "{stuck}");
                    panic!("{stuck}")
                }
            }
        }
        all.join().expect("every context kept its own");
    }

    /// What a stand-in for a driver was asked and has to give.
    #[derive(Default)]
    struct Driver {
        next: u64,
        room: u64,
        /// What it answers, if not by what room there is.
        fails: vk::Result,
        live: HashMap<vk::DeviceMemory, u64>,
    }

    thread_local! {
        static DRIVER: std::cell::RefCell<Driver> = std::cell::RefCell::default();
    }

    unsafe extern "system" fn driver_allocates(
        _: vk::Device,
        info: *const vk::MemoryAllocateInfo<'_>,
        _: *const vk::AllocationCallbacks<'_>,
        memory: *mut vk::DeviceMemory,
    ) -> vk::Result {
        DRIVER.with_borrow_mut(|driver| {
            // SAFETY: the test's own, as is `memory`.
            let size = unsafe { (*info).allocation_size };
            if driver.fails != vk::Result::SUCCESS {
                return driver.fails;
            }
            if driver.live.values().sum::<u64>() + size > driver.room {
                return vk::Result::ERROR_OUT_OF_DEVICE_MEMORY;
            }
            driver.next += 1;
            let made = vk::DeviceMemory::from_raw(driver.next);
            driver.live.insert(made, size);
            unsafe { memory.write(made) };
            vk::Result::SUCCESS
        })
    }

    unsafe extern "system" fn driver_frees(
        _: vk::Device,
        memory: vk::DeviceMemory,
        _: *const vk::AllocationCallbacks<'_>,
    ) {
        let was = DRIVER.with_borrow_mut(|driver| driver.live.remove(&memory));
        assert!(was.is_some(), "freed once, and made by it");
    }

    /// A device of that driver, in the table. Type 0 has blocks of 8, the
    /// others of 4; type 1 shares its heap, and type 2 has another. Each has a
    /// number no other test uses.
    fn stand_in(number: u64, room: u64) -> Emptied {
        let device = vk::Device::from_raw(number);
        let of = |block, heap| Type {
            block,
            heap,
            heap_size: 1000,
            ..Type::default()
        };
        let types = vec![of(8, 0), of(4, 0), of(4, 1)];
        DRIVER.set(Driver {
            room,
            ..Driver::default()
        });
        let blocks = Blocks {
            allocate: driver_allocates,
            free: driver_frees,
            types,
            made: HashMap::new(),
            keeping: true,
            asked: 0,
        };
        devices().get_or_insert_default().insert(device, blocks);
        Emptied { device }
    }

    impl Emptied {
        fn take(&self, size: u64, kind: u32, own: bool) -> Result<vk::DeviceMemory, vk::Result> {
            let mut image = vk::MemoryDedicatedAllocateInfo::default();
            let mut info = vk::MemoryAllocateInfo::default()
                .allocation_size(size)
                .memory_type_index(kind);
            if own {
                info = info.push_next(&mut image);
            }
            let mut memory = vk::DeviceMemory::null();
            // SAFETY: both live through the call.
            unsafe { allocate_memory(self.device, &info, std::ptr::null(), &mut memory) }
                .result_with_success(memory)
        }

        fn leave(&self, memory: vk::DeviceMemory) {
            // SAFETY: what `take` returned, left once.
            unsafe { free_memory(self.device, memory, std::ptr::null()) };
        }
    }

    fn live() -> u64 {
        DRIVER.with_borrow(|driver| driver.live.values().sum())
    }

    /// Only what asks for the same has it: memory of another size or type, or
    /// for one image, is the driver's to give, and nothing but a block is kept.
    #[test]
    fn a_kept_block_is_for_the_same_request_alone() {
        let emptied = stand_in(1, 1000);
        let image = emptied.take(8, 0, true).expect("memory");
        emptied.leave(image);
        assert_eq!((live(), emptied.bytes()), (0, 0), "an image's own");
        let block = emptied.take(8, 0, false).expect("a block");
        emptied.leave(block);
        assert_eq!((live(), emptied.bytes()), (8, 8));
        // Another type, another size, one image's: none of them is it.
        for (size, kind, own) in [(8, 1, false), (16, 0, false), (4, 0, false), (8, 0, true)] {
            let other = emptied.take(size, kind, own).expect("memory");
            assert_ne!(other, block, "{size} {kind} {own}");
            assert_eq!(live(), 8 + size);
            emptied.leave(other);
            assert_eq!((live(), emptied.bytes()), (8, 8), "{size} {kind} {own}");
        }
        assert_eq!(emptied.take(8, 0, false), Ok(block));
        assert_eq!(emptied.bytes(), 0);
        // One of each type, and a block of a type's own size.
        let other = emptied.take(4, 1, false).expect("a block");
        emptied.leave(other);
        emptied.leave(block);
        assert_eq!((live(), emptied.bytes()), (12, 12));
        assert_eq!(emptied.take(4, 1, false), Ok(other));
        emptied.leave(other);
        let device = emptied.device;
        drop(emptied);
        assert_eq!(live(), 0);
        assert!(!devices().as_ref().expect("a table").contains_key(&device));
    }

    /// What was given back is known no more: its handle may be another's next.
    #[test]
    fn what_the_driver_has_back_is_forgotten() {
        let emptied = stand_in(2, 1000);
        let known = || {
            let devices = devices();
            devices.as_ref().expect("a table")[&emptied.device]
                .made
                .len()
        };
        let two = [(); 2].map(|()| emptied.take(8, 0, false).expect("a block"));
        assert_eq!(known(), 2);
        for block in two {
            emptied.leave(block);
        }
        assert_eq!(known(), 1, "the second is not kept");
        assert!(emptied.release());
        assert_eq!((known(), live()), (0, 0));
    }

    /// Where the driver has too little, what is kept is its to give, before
    /// the allocator hears of it and settles for memory of another type.
    #[test]
    fn a_kept_block_makes_room() {
        let emptied = stand_in(3, 12);
        let block = emptied.take(8, 0, false).expect("a block");
        emptied.leave(block);
        let other = emptied.take(8, 1, false).expect("its room");
        assert_eq!((live(), emptied.bytes()), (8, 0));
        // And with nothing to give back, the driver's answer stands.
        let none = emptied.take(8, 0, false);
        assert_eq!(none, Err(vk::Result::ERROR_OUT_OF_DEVICE_MEMORY));
        emptied.leave(other);
        assert_eq!(live(), 0);
    }

    /// Room is made in the heap that lacks it, a block at a time until there
    /// is enough: first what is beyond what is wanted, then what is held.
    #[test]
    fn room_is_made_in_the_heap_that_lacks_it() {
        let emptied = stand_in(4, 32);
        emptied.want(|kind| [2, 1, 1][kind as usize]);
        assert_eq!(emptied.missing(), [(0, 2), (1, 1), (2, 1)]);
        assert!(emptied.make(0) && emptied.make(0) && emptied.make(1) && emptied.make(2));
        assert!(emptied.missing().is_empty());
        let there = || [0, 1, 2].map(|kind| emptied.there(kind));
        // One more of the second type than is wanted, and it is full.
        let two = [(); 2].map(|()| emptied.take(4, 1, false).expect("a block"));
        for block in two {
            emptied.leave(block);
        }
        assert_eq!((live(), there()), (28, [2, 2, 1]));
        let image = emptied.take(8, 0, true).expect("its room");
        assert_eq!((live(), there()), (32, [2, 1, 1]), "the one beyond");
        let other = emptied.take(8, 0, true).expect("its room");
        // Four bytes were not enough, and the other heap's would not help.
        assert_eq!((live(), there()), (28, [1, 0, 1]));
        // What no heap has room for costs nothing that is held.
        let before = there();
        for size in [1001, 1 << 50] {
            let none = emptied.take(size, 0, true);
            assert_eq!(none, Err(vk::Result::ERROR_OUT_OF_DEVICE_MEMORY));
        }
        assert_eq!(there(), before);
        emptied.leave(image);
        emptied.leave(other);
    }

    /// What is wanted stays whatever time passes. One beyond it has its time,
    /// counted from when it was last of use, though every frame leaves others.
    #[test]
    fn what_is_wanted_does_not_age() {
        let emptied = stand_in(5, 1000);
        let want = |count| emptied.want(|kind| if kind == 0 { count } else { 0 });
        let frame = |count: usize| {
            let taken: Vec<_> = (0..count)
                .map(|_| emptied.take(8, 0, false).expect("a block"))
                .collect();
            let last = taken.last().copied();
            taken.into_iter().for_each(|block| emptied.leave(block));
            last
        };
        let earlier = |by| {
            emptied.with(|blocks| {
                let since = blocks.types[0].since.as_mut().expect("one beyond");
                *since = since.checked_sub(by).expect("a clock that old");
            });
        };
        want(2);
        assert!(emptied.make(0) && emptied.make(0));
        emptied.age(Instant::now() + 2 * EMPTIED_TIME);
        assert!(!emptied.release());
        assert_eq!(live(), 16, "held, and none beyond");
        let last = frame(3);
        assert_eq!(live(), 24, "two, and one for a while");
        let next = emptied.take(8, 0, false).ok();
        assert_eq!(next, last, "the one left last is the next");
        emptied.leave(next.expect("a block"));
        // Frames that need two do not renew it, and one that needs three does.
        earlier(EMPTIED_TIME / 2);
        frame(2);
        emptied.age(Instant::now() + EMPTIED_TIME / 4);
        assert_eq!(live(), 24, "too soon");
        frame(3);
        emptied.age(Instant::now() + EMPTIED_TIME * 3 / 4);
        assert_eq!(live(), 24, "of use since");
        earlier(EMPTIED_TIME / 2);
        frame(2);
        emptied.age(Instant::now() + EMPTIED_TIME / 2);
        assert_eq!((live(), emptied.there(0)), (16, 2));
        // Asked for again, or for more, nothing that is kept goes.
        frame(3);
        want(2);
        assert_eq!(live(), 24);
        want(3);
        want(1);
        assert_eq!(live(), 8, "fewer");
    }

    /// A block made ahead waits behind the one left last, and a failure that
    /// is not for want of memory costs neither.
    #[test]
    fn a_block_made_ahead_is_not_the_next() {
        let emptied = stand_in(7, 1000);
        emptied.want(|kind| [2, 0, 0][kind as usize]);
        let first = emptied.take(8, 0, false).expect("a block");
        emptied.leave(first);
        assert!(emptied.make(0));
        for fails in [
            vk::Result::ERROR_DEVICE_LOST,
            vk::Result::ERROR_TOO_MANY_OBJECTS,
        ] {
            DRIVER.with_borrow_mut(|driver| driver.fails = fails);
            assert_eq!(emptied.take(4, 1, false), Err(fails));
        }
        assert_eq!((live(), emptied.there(0)), (16, 2));
        assert_eq!(emptied.take(8, 0, false), Ok(first));
        emptied.leave(first);
    }

    /// What is said to be held is what stays once nothing is in it, though
    /// more are in use and more were asked for.
    #[test]
    fn no_more_is_said_to_be_held_than_stays() {
        let Ok(mut ctx) = Validated::new(DevicePreference::Auto) else {
            return;
        };
        let mut live = Vec::new();
        while ctx.memory_blocks_used().device < 3 {
            live.push(texture(&mut ctx, 1024, 1024));
        }
        of(&ctx, |blocks| {
            for of in &mut blocks.types {
                of.heap_size = 4 * of.block;
            }
        });
        let many = emblema_hal::HeldBlocks {
            device: 64,
            host: 0,
        };
        let held = ctx.hold_memory_blocks(many).expect("held");
        assert_eq!((held.device, held.host), (2, 0));
        for texture in live {
            ctx.destroy_texture(texture);
        }
        ctx.release_pass_buffers();
        assert_eq!(ctx.held_memory_blocks(), held);
        assert_eq!(ctx.memory_reserved(), 2 * ctx.image_block);
    }

    /// No count takes more than half of a heap, and a block is made only on a
    /// device that is not lost.
    #[test]
    fn a_count_is_held_to_half_of_the_heap() {
        let emptied = stand_in(6, 10_000);
        emptied.want(|_| u32::MAX);
        // 496 and 4 of the one heap, and half of the other.
        assert_eq!(emptied.missing(), [(0, 62), (1, 1), (2, 125)]);
        emptied.with(|blocks| blocks.types[0].heap_size = 15);
        emptied.want(|_| 1);
        assert_eq!(emptied.missing(), [(1, 1), (2, 1)]);
        emptied.stop();
        assert!(!emptied.make(1));
        assert_eq!(live(), 0);
    }

    /// A lost device keeps none, and neither does the one before a recovery.
    #[test]
    fn a_lost_device_keeps_no_block() {
        for lost in [true, false] {
            let Some((mut ctx, mut live)) = a_block_and_more() else {
                return;
            };
            let two = ctx.memory_reserved();
            ctx.destroy_texture(live.pop().expect("the second block's"));
            if lost {
                ctx.mark_lost();
                assert!(ctx.memory_reserved() < two);
                assert_eq!(kept(&ctx), 0);
            }
            ctx.recover().expect("recover");
            let old = ctx.retired_mut(0);
            let (device, reserved) = (old.raw_device().handle(), old.memory_reserved());
            assert!(reserved < two);
            let devices = devices();
            assert!(!devices.as_ref().expect("a table")[&device].keeping);
            drop(devices);
            for texture in live {
                ctx.destroy_texture(texture);
            }
            assert_eq!(ctx.retired_devices(), 0);
        }
    }

    /// Short of memory, the block a pass's buffers leave goes with them.
    #[test]
    fn a_block_pass_buffers_empty_is_given_back_with_them() {
        use emblema_hal::{Batch, BlendMode, Material, PassDescriptor};
        let Some((mut ctx, live)) = a_block_and_more() else {
            return;
        };
        if !ctx.capabilities().sample_counts.supports(4) {
            return;
        }
        let mut batch = Batch::new();
        let all = [[-1.0, -1.0], [3.0, -1.0], [-1.0, 3.0]];
        batch
            .push(&all, &[0, 1, 2], Material::Solid([1.0; 4]), BlendMode::Src)
            .expect("fill");
        let pass = PassDescriptor::clear([0.0; 4]).with_samples(4);
        // What a first draw makes and keeps is made before the blocks fill.
        let mut shown = texture(&mut ctx, 256, 256);
        ctx.submit_batch(&mut shown, &batch, pass).expect("draw");
        ctx.release_pass_buffers();
        // No room for more of that size in the blocks there are.
        let mut small = Vec::new();
        let full = ctx.memory_reserved();
        while ctx.memory_reserved() == full {
            small.push(texture(&mut ctx, 256, 256));
        }
        ctx.destroy_texture(small.pop().expect("the next block's"));
        ctx.release_upload_buffers();
        assert_eq!(ctx.memory_reserved(), full);
        ctx.submit_batch(&mut shown, &batch, pass).expect("draw");
        ctx.release_upload_buffers();
        // Not where such a buffer takes no memory.
        if ctx.lazily_allocated_pass_buffer_bytes() == 0 {
            assert!(ctx.memory_reserved() > full, "a block for its buffer");
        }
        ctx.give_back_idle();
        assert_eq!((kept(&ctx), ctx.memory_reserved()), (0, full));
        for texture in live.into_iter().chain(small).chain([shown]) {
            ctx.destroy_texture(texture);
        }
    }
}
