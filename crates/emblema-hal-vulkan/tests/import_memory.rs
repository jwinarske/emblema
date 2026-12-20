//! Imported dma-bufs, judged by the memory behind them.
//!
//! `export.rs` imports this device's own exports and reads them back through
//! Vulkan, which can't show a driver whose imported image is not the buffer at
//! all. VeriSilicon's on a GC7000UL is one: it exports nothing, so those tests
//! skip there, and given a buffer from elsewhere it drew every pixel right by
//! its own readback and left the buffer all zero. So these take a buffer from
//! outside Vulkan, a dma-buf heap's, and look at it directly.

#![cfg(all(feature = "dma-buf", target_os = "linux"))]

mod common;

use emblema_hal::{
    Batch, BlendMode, DmaBufPlane, Error, Extent2D, ExternalImageDesc, Fourcc, Material, Modifier,
    PassDescriptor, PixelFormat,
};
use emblema_hal_vulkan::{ContextConfig, DevicePreference, VulkanContext};
use rustix::mm::{MapFlags, ProtFlags};
use std::os::fd::{AsFd, FromRawFd, OwnedFd};

const EXTENT: Extent2D = Extent2D {
    width: 256,
    height: 64,
};
const STRIDE: u32 = EXTENT.width * 4;
const BYTES: usize = (STRIDE * EXTENT.height) as usize;
/// Cells across and down, so a wrong stride or a tiled layout moves colors
/// rather than leaving one color everywhere.
const CELLS: (u32, u32) = (16, 8);

/// What a cell holds, as BGRA bytes: no two alike.
fn color(column: u32, row: u32) -> [u8; 4] {
    [(column * 16) as u8, (row * 32) as u8, 200, 255]
}

fn expected() -> Vec<u8> {
    (0..EXTENT.height)
        .flat_map(|y| (0..EXTENT.width).map(move |x| (x, y)))
        .flat_map(|(x, y)| color(x * CELLS.0 / EXTENT.width, y * CELLS.1 / EXTENT.height))
        .collect()
}

/// `struct dma_heap_allocation_data`.
#[repr(C)]
struct HeapRequest {
    len: u64,
    fd: u32,
    fd_flags: u32,
    heap_flags: u64,
}

/// A buffer from a dma-buf heap, physically contiguous where there is such a
/// heap, since that is what a display without an IOMMU scans out.
fn heap_buffer() -> Option<OwnedFd> {
    use rustix::ioctl::{ioctl, opcode, Updater};

    const ALLOCATE: rustix::ioctl::Opcode = opcode::read_write::<HeapRequest>(b'H', 0);
    for heap in ["linux,cma", "default_cma_region", "system"] {
        let Ok(heap) = std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .open(format!("/dev/dma_heap/{heap}"))
        else {
            continue;
        };
        let mut request = HeapRequest {
            len: BYTES as u64,
            fd: 0,
            fd_flags: (rustix::fs::OFlags::RDWR | rustix::fs::OFlags::CLOEXEC).bits(),
            heap_flags: 0,
        };
        // SAFETY: the opcode is `DMA_HEAP_IOCTL_ALLOC`, which reads and writes
        // the structure it is paired with here.
        if unsafe { ioctl(&heap, Updater::<ALLOCATE, _>::new(&mut request)) }.is_ok() {
            // SAFETY: the kernel returned a new descriptor, owned by nothing yet.
            return Some(unsafe { OwnedFd::from_raw_fd(request.fd as i32) });
        }
    }
    eprintln!("skipping: no dma-buf heap to allocate from");
    None
}

/// Run `f` over the buffer's bytes, between the calls that make the CPU's
/// view of them and the device's agree.
fn with_bytes<T>(buffer: &OwnedFd, f: impl FnOnce(&mut [u8]) -> T) -> T {
    use rustix::ioctl::{ioctl, opcode, Setter};

    const SYNC: rustix::ioctl::Opcode = opcode::write::<u64>(b'b', 0);
    const READ_WRITE: u64 = 3;
    const END: u64 = 4;
    let sync = |flags: u64| {
        // SAFETY: the opcode is `DMA_BUF_IOCTL_SYNC`, which reads the one u64.
        unsafe { ioctl(buffer, Setter::<SYNC, u64>::new(flags)) }.expect("DMA_BUF_IOCTL_SYNC")
    };
    // SAFETY: a new mapping of a buffer at least this long, unmapped below and
    // reached only through the slice in between.
    unsafe {
        let at = rustix::mm::mmap(
            std::ptr::null_mut(),
            BYTES,
            ProtFlags::READ | ProtFlags::WRITE,
            MapFlags::SHARED,
            buffer.as_fd(),
            0,
        )
        .expect("mapping the buffer");
        sync(READ_WRITE);
        let out = f(std::slice::from_raw_parts_mut(at.cast::<u8>(), BYTES));
        sync(READ_WRITE | END);
        rustix::mm::munmap(at, BYTES).expect("unmapping the buffer");
        out
    }
}

fn described(buffer: &OwnedFd) -> ExternalImageDesc {
    ExternalImageDesc {
        planes: vec![DmaBufPlane {
            fd: buffer.try_clone().expect("duplicating the descriptor"),
            offset: 0,
            stride: STRIDE,
        }],
        fourcc: Fourcc::ARGB8888,
        modifier: Modifier::LINEAR,
    }
}

fn context() -> Option<VulkanContext> {
    match VulkanContext::with_config(ContextConfig {
        device: DevicePreference::Auto,
        validation: true,
        ..Default::default()
    }) {
        Ok(ctx) if ctx.capabilities().dma_buf.import => Some(ctx),
        Ok(_) => {
            eprintln!("skipping: this device cannot import a dma-buf");
            None
        }
        Err(e) => {
            common::unmade(DevicePreference::Auto, e);
            None
        }
    }
}

fn assert_no_validation_errors(ctx: &VulkanContext) {
    let errors: Vec<_> = ctx
        .validation_messages()
        .into_iter()
        .filter(|m| m.severity == emblema_hal_vulkan::ValidationSeverity::Error)
        .collect();
    assert!(errors.is_empty(), "validation errors: {errors:?}");
}

/// Pixels further than a rounding step from what they should be.
fn wrong(pixels: &[u8]) -> usize {
    pixels
        .chunks_exact(4)
        .zip(expected().chunks_exact(4))
        .filter(|(got, want)| got.iter().zip(*want).any(|(a, b)| a.abs_diff(*b) > 1))
        .count()
}

/// Either the drawing is in the buffer or the import says it would not be.
#[test]
fn what_is_drawn_into_an_imported_buffer_is_in_its_memory() {
    let Some(mut ctx) = context() else { return };
    let Some(buffer) = heap_buffer() else { return };
    let mut batch = Batch::new();
    for row in 0..CELLS.1 {
        for column in 0..CELLS.0 {
            let x = |i: u32| i as f32 / CELLS.0 as f32 * 2.0 - 1.0;
            let y = |i: u32| 1.0 - i as f32 / CELLS.1 as f32 * 2.0;
            let (left, right, top, bottom) = (x(column), x(column + 1), y(row), y(row + 1));
            let [b, g, r, _] = color(column, row).map(|v| f32::from(v) / 255.0);
            batch
                .push(
                    &[[left, bottom], [right, bottom], [right, top], [left, top]],
                    &[0, 1, 2, 0, 2, 3],
                    Material::solid([r, g, b, 1.0]),
                    BlendMode::Src,
                )
                .expect("push");
        }
    }
    for samples in [1, 4] {
        if !ctx.capabilities().sample_counts.supports(samples) {
            continue;
        }
        with_bytes(&buffer, |bytes| bytes.fill(0));
        let mut imported =
            match ctx.import_texture(described(&buffer), EXTENT, PixelFormat::Bgra8Unorm) {
                Ok(texture) => texture,
                Err(Error::Unsupported(why)) => {
                    eprintln!("skipping: {why}");
                    return;
                }
                Err(e) => {
                    eprintln!("skipping: this device declines a heap's buffer ({e})");
                    return;
                }
            };
        ctx.submit_batch(
            &mut imported,
            &batch,
            PassDescriptor {
                samples,
                ..PassDescriptor::clear([0.0, 0.0, 0.0, 1.0])
            },
        )
        .expect("draw into the import");
        let missing = with_bytes(&buffer, |bytes| wrong(bytes));
        ctx.destroy_texture(imported);
        assert_eq!(
            missing,
            0,
            "{missing} of {} pixels are not in the buffer's memory, at {samples} samples",
            BYTES / 4
        );
    }
    assert_no_validation_errors(&ctx);
}

/// The other direction, which a driver can get right while it loses draws: a
/// frame written by something else, read through a sampled import.
#[test]
fn a_frame_written_into_a_buffer_is_read_through_its_import() {
    let Some(mut ctx) = context() else { return };
    let Some(buffer) = heap_buffer() else { return };
    with_bytes(&buffer, |bytes| bytes.copy_from_slice(&expected()));
    let mut imported =
        match ctx.import_sampled_texture(described(&buffer), EXTENT, PixelFormat::Bgra8Unorm) {
            Ok(texture) => texture,
            Err(Error::Unsupported(why)) => {
                eprintln!("skipping: {why}");
                return;
            }
            Err(e) => {
                eprintln!("skipping: this device declines a heap's buffer ({e})");
                return;
            }
        };
    let pixels = ctx.read_texture(&mut imported).expect("readback");
    ctx.destroy_texture(imported);
    let lost = wrong(&pixels);
    assert_eq!(lost, 0, "{lost} of {} pixels lost", BYTES / 4);
    assert_no_validation_errors(&ctx);
}
