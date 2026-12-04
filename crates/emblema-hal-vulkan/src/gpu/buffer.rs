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
    /// What recordings and submissions not yet over read of it or write to
    /// it: everything that needs its memory to stay.
    pub(crate) uses: super::program::Ranges,
    /// What recordings and submissions not yet over write to it: the
    /// destination of a copy from a texture. Until one is over, those bytes
    /// are neither what the buffer held nor yet what it will hold.
    pub(crate) written: super::program::Ranges,
    /// The device that made it; see `crate::generation`.
    pub(crate) generation: crate::generation::Tag,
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
        self.alive()?;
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
            generation: self.generation.clone(),
            buffer,
            allocation: Some(allocation),
            size,
            storage,
            uses: super::program::Ranges::default(),
            written: super::program::Ranges::default(),
        })
    }

    /// Write `bytes` into a host-visible buffer at `offset`.
    ///
    /// The range is checked against the buffer first. The memory is
    /// coherent, so the device sees the bytes without a flush.
    ///
    /// Bytes that a recording or an unfinished submission reads are not
    /// written under it: the buffer is given new memory holding what it held
    /// and the write, and the old memory is released when its last reader is
    /// over. So a draw recorded before a write reads what the buffer held
    /// when it was recorded, as it would if the device had already run it.
    /// A write to bytes nothing unfinished reads is made in place, which is
    /// every write of an application that fills a buffer from front to back
    /// as it draws.
    pub fn gpu_write_buffer(
        &mut self,
        buffer: &mut Buffer,
        offset: u64,
        bytes: &[u8],
    ) -> Result<()> {
        self.alive()?;
        self.owns(buffer)?;
        buffer.check_range("a buffer write's end", offset, bytes.len() as u64)?;
        // In range of the buffer, which was allocated, so it fits a usize.
        let start = offset as usize;
        // A recording or a submission that is not over reads some of the
        // bytes this would change, and the write would land under it. The
        // buffer gets memory of its own, and the old is kept for whoever
        // was reading it. A write to bytes nothing unfinished reads is in
        // place, whatever else of the buffer is being read.
        let end = offset + bytes.len() as u64;
        // Bytes a copy from a texture has yet to fill are the device's to
        // write. Written now, they would be written again when the copy
        // runs, or, if the buffer were given new memory for it, the copy
        // would fill memory the buffer no longer has.
        if !bytes.is_empty() && buffer.written.overlaps(&self.gpu, offset, end) {
            return Err(Error::Unsupported(
                "writing bytes of a buffer that a copy not yet finished is to fill",
            ));
        }
        if !bytes.is_empty() && buffer.uses.overlaps(&self.gpu, offset, end) {
            // New memory would strand a copy that is to fill any other part
            // of the buffer, for the same reason.
            if !buffer.written.live(&self.gpu).is_empty() {
                return Err(Error::Unsupported(
                    "writing bytes of a buffer in use, while a copy not yet finished \
                     is to fill another part of it",
                ));
            }
            // Checked first, so that a refused write replaces nothing.
            buffer.mapped()?;
            let mut fresh = self.gpu_create_buffer(buffer.storage, buffer.size)?;
            let whole = start == 0 && bytes.len() as u64 == buffer.size;
            if !whole {
                // What the write does not cover is what the buffer held.
                let size = buffer.size as usize;
                fresh.mapped_mut()?[..size].copy_from_slice(&buffer.mapped()?[..size]);
            }
            let old = std::mem::replace(buffer, fresh);
            self.gpu_destroy_buffer(old);
        }
        // The allocation may be longer than the buffer, by its alignment.
        buffer.mapped_mut()?[start..start + bytes.len()].copy_from_slice(bytes);
        Ok(())
    }

    /// Read `length` bytes of a host-visible buffer from `offset`.
    ///
    /// Refused for bytes that a copy from a texture is to fill and has not
    /// yet: until its submission is retired they are not what the copy
    /// will put there, and nothing about them would say so.
    pub fn gpu_read_buffer(&self, buffer: &Buffer, offset: u64, length: u64) -> Result<Vec<u8>> {
        self.alive()?;
        self.owns(buffer)?;
        buffer.check_range("a buffer read's end", offset, length)?;
        if length > 0 && buffer.written.overlaps(&self.gpu, offset, offset + length) {
            return Err(Error::Unsupported(
                "reading bytes of a buffer that a copy not yet finished is to fill",
            ));
        }
        let start = offset as usize;
        Ok(buffer.mapped()?[start..start + length as usize].to_vec())
    }

    /// Release a buffer and its memory.
    ///
    /// At once where nothing unfinished uses it, and when the last recording
    /// or submission that does is over otherwise.
    pub fn gpu_destroy_buffer(&mut self, mut buffer: Buffer) {
        // Released by the device that made it, which after a recovery is a
        // retired one; see `crate::generation`.
        match self.maker(&buffer) {
            crate::device::Maker::This => self.release_retired(),
            crate::device::Maker::Retired(index) => {
                self.retired_mut(index).gpu_destroy_buffer(buffer);
                self.prune_retired();
                return;
            }
            // Another context's, which this one did not allocate and must not
            // free; dropped as it is.
            crate::device::Maker::Other => return,
        }
        // What the device has finished since is over, and no reason to keep
        // this.
        self.gpu_reap();
        let location = buffer.location();
        let Some(allocation) = buffer.allocation.take() else {
            return;
        };
        let dead = super::program::Dead::Buffer {
            buffer: buffer.buffer,
            allocation,
            location,
        };
        self.gpu_bury_or_release(buffer.uses.live(&self.gpu), dead);
    }
}
