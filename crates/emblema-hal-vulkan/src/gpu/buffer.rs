//! Device buffers: vertices, indices and uniforms an application supplies.

use ash::vk;
use emblema_hal::{Error, Result};
use gpu_allocator::vulkan::{Allocation, AllocationCreateDesc, AllocationScheme};
use gpu_allocator::MemoryLocation;

use super::StorageMode;
use crate::resource::{backend_err, WithDetail};
use crate::VulkanContext;

/// A buffer on the device, as `flutter_gpu`'s `DeviceBuffer`.
///
/// Untyped, as that one is: the same buffer is bound as vertices, as
/// indices and as a uniform range, so it is made usable as all three and as
/// either end of a copy.
///
/// Released with [`VulkanContext::gpu_destroy_buffer`]. Dropping one without
/// that leaks its memory until the context goes; it cannot free itself,
/// since the allocator is the context's.
#[derive(Debug)]
pub struct Buffer {
    pub(crate) buffer: vk::Buffer,
    /// `None` only once destroyed.
    allocation: Option<Allocation>,
    size: u64,
    storage: StorageMode,
}

impl Buffer {
    /// Its length in bytes.
    pub fn size(&self) -> u64 {
        self.size
    }

    /// Where its memory lives.
    pub fn storage(&self) -> StorageMode {
        self.storage
    }

    /// The Vulkan handle, for a caller recording its own commands.
    pub fn raw(&self) -> vk::Buffer {
        self.buffer
    }

    /// Whether `[offset, offset + length)` lies inside the buffer, with no
    /// overflow on the way to finding out.
    pub fn contains(&self, offset: u64, length: u64) -> bool {
        offset
            .checked_add(length)
            .is_some_and(|end| end <= self.size)
    }

    fn location(&self) -> MemoryLocation {
        location(self.storage)
    }

    /// The range as an error when it is not inside the buffer.
    fn check_range(&self, what: &'static str, offset: u64, length: u64) -> Result<()> {
        if self.contains(offset, length) {
            Ok(())
        } else {
            Err(Error::LimitExceeded {
                what,
                requested: offset.saturating_add(length),
                limit: self.size,
            })
        }
    }

    /// The mapped bytes of a host-visible buffer.
    ///
    /// By what the buffer was made as, not by whether a mapping exists: on a
    /// device with one memory type the allocator maps a private buffer's
    /// memory too, and a write that works on one board and not the next is
    /// worse than one refused on both.
    fn mapped(&self) -> Result<&[u8]> {
        self.allocation
            .as_ref()
            .filter(|_| self.storage == StorageMode::HostVisible)
            .and_then(Allocation::mapped_slice)
            .ok_or(Error::Unsupported(
                "reading or writing a buffer that is not host visible",
            ))
    }

    fn mapped_mut(&mut self) -> Result<&mut [u8]> {
        let host_visible = self.storage == StorageMode::HostVisible;
        self.allocation
            .as_mut()
            .filter(|_| host_visible)
            .and_then(Allocation::mapped_slice_mut)
            .ok_or(Error::Unsupported(
                "reading or writing a buffer that is not host visible",
            ))
    }
}

/// A transient buffer has no meaning apart from a private one: only an
/// attachment can go unbacked.
fn location(storage: StorageMode) -> MemoryLocation {
    match storage {
        StorageMode::HostVisible => MemoryLocation::CpuToGpu,
        StorageMode::DevicePrivate | StorageMode::DeviceTransient => MemoryLocation::GpuOnly,
    }
}

impl VulkanContext {
    /// Make a buffer of `size` bytes.
    ///
    /// Its contents are undefined until written. A size of zero is refused:
    /// Vulkan has no such buffer, and an application that asks for one has
    /// computed something wrong.
    pub fn gpu_create_buffer(&mut self, storage: StorageMode, size: u64) -> Result<Buffer> {
        if size == 0 {
            return Err(Error::Unsupported("a zero-sized buffer"));
        }
        let device = self.raw_device().clone();
        let info = vk::BufferCreateInfo::default()
            .size(size)
            .usage(
                vk::BufferUsageFlags::VERTEX_BUFFER
                    | vk::BufferUsageFlags::INDEX_BUFFER
                    | vk::BufferUsageFlags::UNIFORM_BUFFER
                    | vk::BufferUsageFlags::TRANSFER_SRC
                    | vk::BufferUsageFlags::TRANSFER_DST,
            )
            .sharing_mode(vk::SharingMode::EXCLUSIVE);
        let buffer = unsafe { device.create_buffer(&info, None) }
            .map_err(|e| backend_err("create_buffer", e))?;
        let requirements = unsafe { device.get_buffer_memory_requirements(buffer) };
        let allocation = self
            .allocate(&AllocationCreateDesc {
                name: "gpu buffer",
                requirements,
                location: location(storage),
                linear: true,
                allocation_scheme: AllocationScheme::GpuAllocatorManaged,
            })
            .map_err(|e| {
                // SAFETY: made above and bound to nothing.
                unsafe { device.destroy_buffer(buffer, None) };
                Error::OutOfMemory {
                    what: "gpu buffer memory",
                }
                .with_detail(e)
            })?;
        if let Err(e) =
            unsafe { device.bind_buffer_memory(buffer, allocation.memory(), allocation.offset()) }
        {
            // SAFETY: nothing uses either yet.
            unsafe { device.destroy_buffer(buffer, None) };
            let _ = self.free(allocation, location(storage));
            return Err(backend_err("bind_buffer_memory", e));
        }
        Ok(Buffer {
            buffer,
            allocation: Some(allocation),
            size,
            storage,
        })
    }

    /// Write `bytes` into a host-visible buffer at `offset`.
    ///
    /// The range is checked against the buffer first. The memory is
    /// coherent, so the device sees the bytes without a flush; a buffer a
    /// submission is still reading must not be written, which the caller
    /// orders.
    pub fn gpu_write_buffer(
        &mut self,
        buffer: &mut Buffer,
        offset: u64,
        bytes: &[u8],
    ) -> Result<()> {
        buffer.check_range("a buffer write's end", offset, bytes.len() as u64)?;
        // In range of the buffer, which was allocated, so it fits a usize.
        let start = offset as usize;
        // The allocation may be longer than the buffer, by its alignment.
        buffer.mapped_mut()?[start..start + bytes.len()].copy_from_slice(bytes);
        Ok(())
    }

    /// Read `length` bytes of a host-visible buffer from `offset`.
    pub fn gpu_read_buffer(&self, buffer: &Buffer, offset: u64, length: u64) -> Result<Vec<u8>> {
        buffer.check_range("a buffer read's end", offset, length)?;
        let start = offset as usize;
        Ok(buffer.mapped()?[start..start + length as usize].to_vec())
    }

    /// Release a buffer and its memory.
    ///
    /// The caller has waited on every submission that used it.
    pub fn gpu_destroy_buffer(&mut self, mut buffer: Buffer) {
        let location = buffer.location();
        if let Some(allocation) = buffer.allocation.take() {
            let _ = self.free(allocation, location);
        }
        // SAFETY: the caller has given up the buffer, and nothing submitted
        // still reads it.
        unsafe { self.raw_device().destroy_buffer(buffer.buffer, None) };
    }
}
