//! Memory blocks with nothing in them, kept for the next frame.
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

/// What a block is made with, and so which request it can answer.
type Made = (u64, u32);

/// The devices contexts are using, each with one allocator.
static DEVICES: Mutex<Option<HashMap<vk::Device, Blocks>>> = Mutex::new(None);

fn devices() -> MutexGuard<'static, Option<HashMap<vk::Device, Blocks>>> {
    DEVICES.lock().unwrap_or_else(PoisonError::into_inner)
}

/// What is known of one device's blocks.
struct Blocks {
    allocate: vk::PFN_vkAllocateMemory,
    free: vk::PFN_vkFreeMemory,
    /// The size the allocator makes blocks in, by memory type.
    sizes: [u64; vk::MAX_MEMORY_TYPES],
    /// Every block it has or that is kept.
    made: HashMap<vk::DeviceMemory, Made>,
    /// The ones it gave back, no two of a memory type.
    kept: Vec<(vk::DeviceMemory, Made, Instant)>,
    /// Whether more are to be kept.
    keeping: bool,
    /// How often the driver was asked for one.
    #[cfg(test)]
    asked: u32,
}

unsafe extern "system" fn allocate_memory(
    device: vk::Device,
    info: *const vk::MemoryAllocateInfo<'_>,
    callbacks: *const vk::AllocationCallbacks<'_>,
    memory: *mut vk::DeviceMemory,
) -> vk::Result {
    // SAFETY: the caller's structure, valid for the call.
    let asked = unsafe { &*info };
    let made = (asked.allocation_size, asked.memory_type_index);
    let allocate = {
        let mut devices = devices();
        let Some(blocks) = devices.as_mut().and_then(|all| all.get_mut(&device)) else {
            // Only an allocator of a device in the table calls this.
            return vk::Result::ERROR_UNKNOWN;
        };
        // What is chained is memory for one image, or with an address.
        if asked.p_next.is_null() {
            if let Some(at) = blocks.kept.iter().position(|kept| kept.1 == made) {
                let (kept, ..) = blocks.kept.swap_remove(at);
                // SAFETY: the caller's, to be written on success.
                unsafe { memory.write(kept) };
                return vk::Result::SUCCESS;
            }
        }
        #[cfg(test)]
        {
            blocks.asked += 1;
        }
        blocks.allocate
    };
    // Not under the lock: a driver takes milliseconds over it, and another
    // context's allocator may be asking.
    // SAFETY: as this was called.
    let mut result = unsafe { allocate(device, info, callbacks, memory) };
    // What is kept goes first. The context does the same once the allocator
    // has failed, but for memory the host writes that one tries a slower type
    // before it does.
    if matches!(
        result,
        vk::Result::ERROR_OUT_OF_DEVICE_MEMORY | vk::Result::ERROR_OUT_OF_HOST_MEMORY
    ) && give_back(device, |_| true)
    {
        // SAFETY: as this was called.
        result = unsafe { allocate(device, info, callbacks, memory) };
    }
    if result == vk::Result::SUCCESS && asked.p_next.is_null() {
        if let Some(blocks) = devices().as_mut().and_then(|all| all.get_mut(&device)) {
            // Not memory for one thing larger than a block.
            if blocks.sizes.get(made.1 as usize) == Some(&made.0) {
                // SAFETY: the driver has just written it.
                blocks.made.insert(unsafe { memory.read() }, made);
            }
        }
    }
    result
}

unsafe extern "system" fn free_memory(
    device: vk::Device,
    memory: vk::DeviceMemory,
    callbacks: *const vk::AllocationCallbacks<'_>,
) {
    let free = {
        let mut devices = devices();
        let Some(blocks) = devices.as_mut().and_then(|all| all.get_mut(&device)) else {
            return;
        };
        if let Some(made) = blocks.made.get(&memory).copied() {
            if blocks.keeping && !blocks.kept.iter().any(|kept| kept.1 .1 == made.1) {
                blocks.kept.push((memory, made, Instant::now()));
                return;
            }
            blocks.made.remove(&memory);
        }
        blocks.free
    };
    // SAFETY: as this was called.
    unsafe { free(device, memory, callbacks) };
}

/// Gives back to the driver what is kept of `device` and `which` picks by
/// when it was. Whether there was any.
fn give_back(device: vk::Device, which: impl Fn(Instant) -> bool) -> bool {
    let (free, gone) = {
        let mut devices = devices();
        let Some(blocks) = devices.as_mut().and_then(|all| all.get_mut(&device)) else {
            return false;
        };
        let (gone, kept): (Vec<_>, Vec<_>) = blocks.kept.drain(..).partition(|kept| which(kept.2));
        blocks.kept = kept;
        for (memory, ..) in &gone {
            blocks.made.remove(memory);
        }
        (blocks.free, gone)
    };
    for (memory, ..) in &gone {
        // SAFETY: the device's own, which its allocator gave up, and the
        // device is destroyed after the table forgets it.
        unsafe { free(device, *memory, std::ptr::null()) };
    }
    !gone.is_empty()
}

/// The blocks of one context's allocator that are kept. Dropped after that
/// allocator and before the device.
pub(crate) struct Emptied {
    device: vk::Device,
}

impl Emptied {
    /// Starts keeping the blocks of `device`, which are of these `sizes` by
    /// memory type, and returns the device for its allocator to use.
    pub(crate) fn new(
        device: &ash::Device,
        sizes: [u64; vk::MAX_MEMORY_TYPES],
    ) -> (Self, ash::Device) {
        let mut first = device.fp_v1_0().clone();
        let blocks = Blocks {
            allocate: first.allocate_memory,
            free: first.free_memory,
            sizes,
            made: HashMap::new(),
            kept: Vec::new(),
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

    /// What is kept, in bytes.
    pub(crate) fn bytes(&self) -> u64 {
        let devices = devices();
        let blocks = devices.as_ref().and_then(|all| all.get(&self.device));
        blocks.map_or(0, |blocks| blocks.kept.iter().map(|kept| kept.1 .0).sum())
    }

    /// Gives back what has been kept for its time by `now`.
    pub(crate) fn age(&self, now: Instant) {
        give_back(self.device, |since| {
            now.saturating_duration_since(since) >= EMPTIED_TIME
        });
    }

    /// Gives all of it back. Whether there was any.
    pub(crate) fn release(&self) -> bool {
        give_back(self.device, |_| true)
    }

    /// Gives all of it back, and from now on each block as it empties: for a
    /// device nothing more is drawn with.
    pub(crate) fn stop(&self) {
        if let Some(blocks) = devices().as_mut().and_then(|all| all.get_mut(&self.device)) {
            blocks.keeping = false;
        }
        self.release();
    }
}

impl Drop for Emptied {
    fn drop(&mut self) {
        self.release();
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
        of(ctx, |blocks| blocks.kept.len())
    }

    /// As if what is kept had been for so long.
    fn later(ctx: &Validated, by: Duration) {
        of(ctx, |blocks| {
            for kept in &mut blocks.kept {
                kept.2 = kept.2.checked_sub(by).expect("a clock that old");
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
        std::thread::scope(|scope| {
            for _ in 0..3 {
                scope.spawn(|| {
                    let Some((mut ctx, mut live)) = a_block_and_more() else {
                        return;
                    };
                    let (two, count) = (ctx.memory_reserved(), asked(&ctx));
                    for _ in 0..20 {
                        ctx.destroy_texture(live.pop().expect("the second block's"));
                        live.push(texture(&mut ctx, 1024, 1024));
                    }
                    assert_eq!((ctx.memory_reserved(), asked(&ctx)), (two, count));
                    for texture in live {
                        ctx.destroy_texture(texture);
                    }
                });
            }
        });
    }

    /// What a stand-in for a driver was asked and has to give.
    #[derive(Default)]
    struct Driver {
        next: u64,
        room: u64,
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

    /// A device of that driver, in the table. Type 0 has blocks of 8, others
    /// of 4. Each has a number no other test uses.
    fn stand_in(number: u64, room: u64) -> Emptied {
        let device = vk::Device::from_raw(number);
        let mut sizes = [4; vk::MAX_MEMORY_TYPES];
        sizes[0] = 8;
        DRIVER.set(Driver {
            room,
            ..Driver::default()
        });
        let blocks = Blocks {
            allocate: driver_allocates,
            free: driver_frees,
            sizes,
            made: HashMap::new(),
            kept: Vec::new(),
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
